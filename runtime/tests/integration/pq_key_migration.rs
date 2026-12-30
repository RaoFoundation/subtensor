//! End-to-end PQ account authentication through the production Executive path.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use codec::Encode;
use frame_system::offchain::{AppCrypto, SignMessage, Signer};
use node_subtensor_runtime::{
    Address, Balances, BuildStorage, Executive, PqKeys, Runtime, RuntimeCall, RuntimeGenesisConfig,
    RuntimeOrigin, SignedPayload, System, TxExtension, UncheckedExtrinsic, check_mortality,
    check_nonce, check_nonzero_sender, sudo_wrapper, transaction_payment_wrapper,
};
use pallet_pq_keys::{
    PQ_TRANSACTION_CONTEXT, PqScheme, RotatingAccountBinder, derive_pq_seed_from_mnemonic,
    ml_dsa_65_public_from_seed, sign_ml_dsa_65,
};
use sp_core::{Pair, sr25519};
use sp_keystore::{Keystore, KeystoreExt, testing::MemoryKeystore};
use sp_runtime::{
    MultiSigner,
    generic::Era,
    traits::TransactionExtension,
    transaction_validity::{InvalidTransaction, TransactionSource, TransactionValidityError},
};
use subtensor_runtime_common::{AccountId, Signature, TaoBalance};

const MNEMONIC: &str = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";
const INITIAL_BALANCE: TaoBalance = TaoBalance::new(1_000_000_000_000);
const TRANSFER: TaoBalance = TaoBalance::new(1_000_000_000);

fn mnemonic_pair() -> sr25519::Pair {
    sr25519::Pair::from_string_with_seed(MNEMONIC, None)
        .expect("committed test mnemonic")
        .0
}

fn account(pair: &sr25519::Pair) -> AccountId {
    AccountId::from(pair.public())
}

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
        balances: pallet_balances::GenesisConfig {
            balances: vec![
                (account(&mnemonic_pair()), INITIAL_BALANCE),
                (
                    account(&sr25519::Pair::from_seed(&[2; 32])),
                    INITIAL_BALANCE,
                ),
                (
                    account(&sr25519::Pair::from_seed(&[3; 32])),
                    INITIAL_BALANCE,
                ),
            ],
            dev_accounts: None,
        },
        ..Default::default()
    }
    .build_storage()
    .expect("runtime genesis")
    .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        let sudo = AccountId::new([10; 32]);
        pallet_sudo::Key::<Runtime>::put(&sudo);
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(
            &sudo,
            pallet_pq_keys::key_commitment(
                pallet_pq_keys::KeyAlg::MlDsa65,
                &ml_dsa_65_public_from_seed(&[12; 32]),
            ),
        );
    });
    ext
}

fn extension(nonce: u32) -> TxExtension {
    (
        (
            check_nonzero_sender::CheckNonZeroSender::new(),
            frame_system::CheckSpecVersion::new(),
            frame_system::CheckTxVersion::new(),
            frame_system::CheckGenesis::new(),
            check_mortality::CheckMortality::from(Era::Immortal),
            check_nonce::CheckNonce::from(nonce),
            frame_system::CheckWeight::new(),
        ),
        (
            transaction_payment_wrapper::ChargeTransactionPaymentWrapper::new(TaoBalance::new(0)),
            sudo_wrapper::SudoTransactionExtension::new(),
            pallet_shield::CheckShieldedTxValidity::new(),
            pallet_subtensor::SubtensorTransactionExtension::new(),
            pallet_drand::drand_priority::DrandPriority::new(),
            pallet_pq_keys::CheckPqBinding::new(),
        ),
        frame_metadata_hash_extension::CheckMetadataHash::new(false),
    )
}

fn ec_signed(pair: &sr25519::Pair, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
    let extension = extension(nonce);
    let signature = SignedPayload::new(call.clone(), extension.clone())
        .expect("valid signed payload")
        .using_encoded(|payload| pair.sign(payload));
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(account(pair)),
        Signature::Sr25519(signature),
        extension,
    )
}

fn pq_signed(
    signer: AccountId,
    seed: &[u8; 32],
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let extension = extension(nonce);
    // This deliberately does not use SignedPayload's legacy blake2_256 shortening rule.
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &extension,
        extension.implicit().expect("implicit"),
    )
        .encode();
    let signature = sign_ml_dsa_65(seed, &payload, PQ_TRANSACTION_CONTEXT, &[nonce as u8; 32])
        .expect("real ML-DSA signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer.clone()),
        Signature::PqMlDsa65 {
            signer,
            sig: signature.to_vec().try_into().expect("bounded signature"),
        },
        extension,
    )
}

fn transfer(destination: &AccountId) -> RuntimeCall {
    RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
        dest: destination.clone().into(),
        value: TRANSFER,
    })
}

fn validate(
    xt: UncheckedExtrinsic,
) -> Result<sp_runtime::transaction_validity::ValidTransaction, TransactionValidityError> {
    Executive::validate_transaction(TransactionSource::External, xt, System::parent_hash())
}

fn assert_invalid(xt: UncheckedExtrinsic, error: InvalidTransaction) {
    assert_eq!(validate(xt.clone()), Err(error.into()));
    assert_eq!(Executive::apply_extrinsic(xt), Err(error.into()));
}

#[test]
fn pq_binding_transfers_and_reversible_freeze_work_through_executive() {
    new_test_ext().execute_with(|| {
        let pair = mnemonic_pair();
        let who = account(&pair);
        let pq_seed = derive_pq_seed_from_mnemonic(MNEMONIC, "").expect("derivation vector");
        let expected: [u8; 32] =
            hex::decode("4e479e6b37baf3ef10b1aa20a92969d1bbbd7a9f6de022fbbbc1af1a3ae2bdb4")
                .expect("committed seed hex")
                .try_into()
                .expect("32-byte committed seed");
        assert_eq!(pq_seed, expected);
        let public = ml_dsa_65_public_from_seed(&pq_seed);
        let destination = AccountId::new([9; 32]);

        // Bind with a genuine sr25519 transaction from the account derived from the same mnemonic.
        let bind_payload = (System::block_hash(0), &who, b"bittensor/pq-bind").encode();
        let possession = sign_ml_dsa_65(&pq_seed, &bind_payload, PQ_TRANSACTION_CONTEXT, &[7; 32])
            .expect("possession signature");
        let bind = ec_signed(
            &pair,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::bind_with_ec_signature {
                scheme: PqScheme::MlDsa65,
                pq_public: public.to_vec().try_into().expect("bounded public key"),
                pq_signature: possession.to_vec().try_into().expect("bounded signature"),
            }),
            0,
        );
        validate(bind.clone()).expect("EC binding validates");
        Executive::apply_extrinsic(bind)
            .expect("EC binding applies")
            .expect("EC binding dispatches");
        assert!(pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(&who));
        assert_eq!(System::account_nonce(&who), 1);

        // Classical authentication remains prohibited for this bound account, including unfreeze.
        assert_invalid(
            ec_signed(&pair, transfer(&destination), 1),
            InvalidTransaction::BadSigner,
        );

        // A signature from another ML-DSA key fails before the transaction can mutate state.
        assert_invalid(
            pq_signed(who.clone(), &[42; 32], transfer(&destination), 1),
            InvalidTransaction::BadProof,
        );

        // Changing the call after signing invalidates the exact transaction payload.
        let mut tampered = pq_signed(who.clone(), &pq_seed, transfer(&destination), 1);
        let UncheckedExtrinsic::Legacy(inner) = &mut tampered;
        inner.0.function = transfer(&AccountId::new([10; 32]));
        assert_invalid(tampered, InvalidTransaction::BadProof);

        let pq_transfer = pq_signed(who.clone(), &pq_seed, transfer(&destination), 1);
        validate(pq_transfer.clone()).expect("bound PQ transfer validates");
        let sender_before = Balances::free_balance(&who);
        Executive::apply_extrinsic(pq_transfer.clone())
            .expect("PQ transfer applies")
            .expect("PQ transfer dispatches");
        assert_eq!(Balances::free_balance(&destination), TRANSFER);
        assert_eq!(System::account_nonce(&who), 2);
        let sender_after = Balances::free_balance(&who);
        let fee = sender_before - sender_after - TRANSFER;
        assert!(fee > TaoBalance::new(0), "PQ transfer must charge a fee");

        assert_invalid(pq_transfer, InvalidTransaction::Stale);

        // Root can freeze and reverse the freeze. An unbound account is EC-allowed again.
        let unbound = sr25519::Pair::from_seed(&[2; 32]);
        let unbound_transfer = ec_signed(&unbound, transfer(&AccountId::new([11; 32])), 0);
        assert_ok_root_freeze(true);
        assert_invalid(unbound_transfer.clone(), InvalidTransaction::Call);
        assert_ok_root_freeze(false);
        validate(unbound_transfer.clone()).expect("unbound EC transfer validates after unfreeze");
        Executive::apply_extrinsic(unbound_transfer)
            .expect("unbound EC transfer applies after unfreeze")
            .expect("unbound EC transfer dispatches after unfreeze");
        assert_invalid(
            ec_signed(&pair, transfer(&destination), 2),
            InvalidTransaction::BadSigner,
        );

        // The signed fallback path is usable again after unfreeze for a different account.
        let fallback_pair = sr25519::Pair::from_seed(&[3; 32]);
        let fallback = account(&fallback_pair);
        let fallback_payload = (System::block_hash(0), &fallback, b"bittensor/pq-bind").encode();
        let signature = sign_ml_dsa_65(
            &pq_seed,
            &fallback_payload,
            PQ_TRANSACTION_CONTEXT,
            &[8; 32],
        )
        .expect("fallback possession signature");
        let bind = ec_signed(
            &fallback_pair,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::bind_with_ec_signature {
                scheme: PqScheme::MlDsa65,
                pq_public: public.to_vec().try_into().expect("bounded public key"),
                pq_signature: signature.to_vec().try_into().expect("bounded signature"),
            }),
            0,
        );
        Executive::apply_extrinsic(bind)
            .expect("fallback binding applies after unfreeze")
            .expect("fallback binding dispatches after unfreeze");
        assert!(pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(&fallback));
    });
}

fn assert_ok_root_freeze(frozen: bool) {
    frame_support::assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), frozen));
    System::assert_last_event(node_subtensor_runtime::RuntimeEvent::PqKeys(
        pallet_pq_keys::Event::EcFreezeChanged { frozen },
    ));
}

#[test]
fn production_risc0_verifier_accepts_real_migration_through_runtime() {
    use codec::Decode;
    use subtensor_hashed::{Descriptor, Proof, Scheme, SignerAddress};

    let receipt = include_bytes!(
        "../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-mini-secret-succinct.borsh"
    );
    let raw_desc = include_bytes!(
        "../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-mini-secret-descriptor.bin"
    );
    let journal = include_bytes!(
        "../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-mini-secret-journal.bin"
    );
    let descriptor = Descriptor::decode(&mut &raw_desc[..]).expect("fixture V1 descriptor");
    let address = AccountId::new(journal[..32].try_into().expect("fixture address"));
    let genesis = sp_core::H256::from_slice(&journal[66..]);
    let mini: [u8; 32] =
        hex::decode("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e")
            .expect("committed mini secret")
            .try_into()
            .expect("32-byte mini secret");
    let rotating_seed = bittensor_core::keys::derive_hashed_v1_migration_seed(&mini);
    let rotating_kp = bittensor_core::keys::Keypair::from_migrated_seed(
        &rotating_seed,
        *address.as_ref(),
        bittensor_core::keys::CRYPTO_HASHED,
        42,
    )
    .expect("migrated V1 keypair");
    assert_eq!(
        rotating_kp.authorization_descriptor().expect("descriptor"),
        raw_desc
    );
    new_test_ext().execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0u32, genesis);
        let expected = pallet_pq_keys::MigrationProofJournal::for_hashed_v1(
            address.clone().into(),
            &descriptor,
            genesis.into(),
        );
        assert_eq!(&expected.to_bytes(), journal);
        // Must reject before Sudo enables EcFrozen.
        assert_eq!(
            PqKeys::migrate_with_proof(
                RuntimeOrigin::none(),
                address.clone(),
                descriptor,
                receipt.to_vec().try_into().expect("bounded receipt"),
            ),
            Err(pallet_pq_keys::Error::<Runtime>::MigrationNotActive.into())
        );
        assert_ok_root_freeze(true);
        // HashedAccountsEnabled stays false; proof-based migration fails closed under DisabledVerifier.
        assert!(!pallet_admin_utils::HashedAccountsEnabled::<Runtime>::get());
        let migration_xt = UncheckedExtrinsic::new_bare(RuntimeCall::PqKeys(
            pallet_pq_keys::Call::migrate_with_proof {
                address: address.clone(),
                descriptor,
                proof: receipt.to_vec().try_into().expect("bounded receipt"),
            },
        ));
        assert_eq!(
            validate(migration_xt.clone()),
            Err(InvalidTransaction::BadProof.into())
        );
        assert_eq!(
            Executive::apply_extrinsic(migration_xt),
            Err(InvalidTransaction::BadProof.into())
        );
        assert_eq!(
            PqKeys::migrate_with_proof(
                RuntimeOrigin::none(),
                address.clone(),
                descriptor,
                receipt.to_vec().try_into().expect("bounded receipt"),
            ),
            Err(pallet_pq_keys::Error::<Runtime>::InvalidMigrationProof.into())
        );
        assert!(!pallet_pq_keys::MigratedAccounts::<Runtime>::contains_key(
            &address
        ));
        assert_eq!(pallet_pq_keys::MigrationsThisBlock::<Runtime>::get(), 0);

        // Already-migrated V1 accounts still authorize transfers during freeze.
        frame_support::assert_ok!(
            <Runtime as pallet_pq_keys::Config>::RotatingAccountBinder::bind_rotating_in_place(
                &address, descriptor
            )
        );
        pallet_pq_keys::MigratedAccounts::<Runtime>::insert(&address, ());
        assert!(pallet_pq_keys::MigratedAccounts::<Runtime>::contains_key(
            &address
        ));
        assert_eq!(
            pallet_hashed_accounts::Accounts::<Runtime>::get(&address)
                .expect("migrated rotating record")
                .descriptor,
            descriptor
        );

        // Execute a real V1 rotating transfer signed via bittensor-core while frozen.
        let destination = AccountId::new([0xaa; 32]);
        let call = transfer(&destination);
        let ext = extension(0);
        let payload = (&call, &ext, ext.implicit().expect("implicit")).encode();
        let proof_bytes = rotating_kp
            .at_generation(0)
            .expect("gen 0")
            .sign_authorization(&payload)
            .expect("sign_authorization");
        let proof = Proof::decode(&mut &proof_bytes[..]).expect("proof");
        let signer_addr = SignerAddress {
            version: 1,
            account: *address.as_ref(),
            scheme: Scheme::Sr25519,
            generation: proof.generation,
            public_key: proof.public_key,
            next_commitment: proof.next_commitment,
        };
        let xt = UncheckedExtrinsic::new_signed(
            call,
            Address::Raw(signer_addr.encode()),
            Signature::Sr25519(sr25519::Signature::from_raw(proof.signature)),
            ext,
        );
        validate(xt.clone()).expect("migrated V1 transfer validates during freeze");
        Executive::apply_extrinsic(xt)
            .expect("migrated V1 transfer applies")
            .expect("migrated V1 transfer dispatches");
        assert_eq!(Balances::free_balance(&destination), TRANSFER);
        assert_eq!(
            pallet_hashed_accounts::Accounts::<Runtime>::get(&address)
                .expect("rotated record")
                .generation,
            1
        );
    });
}

#[test]
fn drand_adapter_preserves_sr25519_offchain_signing() {
    type DrandSigner = Signer<Runtime, pallet_drand::crypto::RuntimeAuthId>;

    let mut ext = sp_io::TestExternalities::default();
    let keystore = MemoryKeystore::new();
    ext.register_extension(KeystoreExt::new(keystore.clone()));
    ext.execute_with(|| {
        let public = keystore
            .sr25519_generate_new(pallet_drand::KEY_TYPE, Some("//DrandTest"))
            .expect("drand sr25519 key");
        let message = b"local drand signing compatibility test";
        let (_, signature) = DrandSigner::any_account()
            .sign_message(message)
            .expect("runtime drand signer");
        let Signature::Sr25519(raw) = signature else {
            panic!("drand signature must remain sr25519");
        };
        let generic_public = sp_core::sr25519::Public::from(public);
        let multi_public = MultiSigner::from(generic_public);
        assert!(pallet_drand::crypto::RuntimeAuthId::verify(
            message,
            multi_public.clone(),
            Signature::Sr25519(raw),
        ));
        assert!(pallet_drand::crypto::TestAuthId::verify(
            message,
            multi_public.clone(),
            sp_runtime::MultiSignature::Sr25519(raw),
        ));
        assert_eq!(DrandSigner::keystore_accounts().count(), 1);
        assert!(!pallet_drand::crypto::RuntimeAuthId::verify(
            b"different message",
            MultiSigner::from(generic_public),
            Signature::Sr25519(raw),
        ));
    });
}

#[test]
fn clear_invalid_bindings_migration_restores_target_account_in_runtime() {
    use frame_support::traits::{Currency, OnRuntimeUpgrade};
    use sp_core::crypto::Ss58Codec;

    let account = AccountId::from_ss58check("5GYLM5xLj3rDmMLCYeagfbZG8Pa7V3jaxFGcPyzYc6YR7iYC")
        .expect("valid target ss58");
    let target_commitment = pallet_pq_keys::KeyCommitment {
        alg: pallet_pq_keys::KeyAlg::MlDsa65,
        hash: sp_core::H256::from_slice(
            &hex::decode("6d02bcd2e91844ba383cf7cead4b44d3d5764f2648b1f4a72354711b1cbbfb72")
                .expect("valid hex"),
        ),
    };
    let mut ext = new_test_ext();
    ext.execute_with(|| {
        let _ = Balances::deposit_creating(&account, INITIAL_BALANCE);
        frame_system::Pallet::<Runtime>::inc_sufficients(&account);
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(&account, target_commitment);
        assert!(PqKeys::is_bound(&account));
        assert!(!PqKeys::is_ec_allowed(&account));
        assert_eq!(frame_system::Pallet::<Runtime>::sufficients(&account), 1);

        let w = pallet_pq_keys::migrations::clear_invalid_bindings::Migration::<Runtime>::on_runtime_upgrade();
        assert!(w.ref_time() > 0);
        assert!(!PqKeys::is_bound(&account));
        assert!(PqKeys::is_ec_allowed(&account));
        assert!(!pallet_pq_keys::PqCommitmentOf::<Runtime>::contains_key(
            &account
        ));
        assert_eq!(frame_system::Pallet::<Runtime>::sufficients(&account), 0);
        assert_eq!(frame_system::Pallet::<Runtime>::providers(&account), 1);
        assert_eq!(Balances::free_balance(&account), INITIAL_BALANCE);

        // Second run is a one-read no-op.
        let w2 = pallet_pq_keys::migrations::clear_invalid_bindings::Migration::<Runtime>::on_runtime_upgrade();
        let db: frame_support::weights::RuntimeDbWeight =
            <Runtime as frame_system::Config>::DbWeight::get();
        assert_eq!(w2, db.reads(1));
    });
}
