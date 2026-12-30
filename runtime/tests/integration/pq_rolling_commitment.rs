//! Production Executive coverage for algorithm-tagged rolling and reveal signatures.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use codec::Encode;
use fp_self_contained::SelfContainedCall;
use frame_support::{dispatch::GetDispatchInfo, traits::Currency};
use node_subtensor_runtime::{
    Address, Balances, BuildStorage, Executive, PqKeys, Runtime, RuntimeCall, RuntimeGenesisConfig,
    RuntimeOrigin, SignedPayload, System, TxExtension, UncheckedExtrinsic, check_mortality,
    check_nonce, check_nonzero_sender, sudo_wrapper, transaction_payment_wrapper,
};
use pallet_pq_keys::{
    KeyAlg, PQ_TRANSACTION_CONTEXT, PqCommitmentOf, PqCommitmentOfH160, derive_p384_scalar,
    ethereum_message_hash, key_commitment, ml_dsa_65_public_from_seed, p384_public_from_scalar,
    sign_ml_dsa_65, sign_p384_rolling, sign_p384_rolling_transition,
};
macro_rules! assert_ok {
    ($expression:expr) => {
        $expression.expect("commitment binding succeeds")
    };
}

use pallet_evm::EnsureAddressOrigin;
use sp_core::{H160, H256, Pair, U256, ecdsa, ed25519, sr25519};
use sp_runtime::{
    DispatchError,
    generic::Era,
    traits::TransactionExtension,
    transaction_validity::{InvalidTransaction, TransactionSource, TransactionValidityError},
};
use subtensor_runtime_common::{AccountId, Signature, TaoBalance};

const INITIAL_BALANCE: TaoBalance = TaoBalance::new(1_000_000_000_000);
const TRANSFER: TaoBalance = TaoBalance::new(1_000_000_000);

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
        balances: pallet_balances::GenesisConfig {
            balances: vec![(AccountId::new([1; 32]), INITIAL_BALANCE)],
            dev_accounts: None,
        },
        ..Default::default()
    }
    .build_storage()
    .expect("runtime genesis")
    .into();
    ext.execute_with(|| System::set_block_number(1));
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

fn rolling_signed(
    account: &AccountId,
    seed: &[u8; 32],
    index: u32,
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let secret = derive_p384_scalar(seed, index).expect("P-384 scalar");
    let public = p384_public_from_scalar(&secret);
    let next_secret = derive_p384_scalar(seed, index.checked_add(1).expect("next index"))
        .expect("next P-384 scalar");
    let next_public = p384_public_from_scalar(&next_secret);
    let next = key_commitment(KeyAlg::P384Rolling, &next_public).hash;
    let extension = extension(nonce);
    // PQ authorization signs the full payload without SignedPayload's hash shortening.
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &account,
        &call,
        &extension,
        extension.implicit().expect("implicit"),
    )
        .encode();
    let sig = sign_p384_rolling(&secret, &payload, &next).expect("P-384 signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(account.clone()),
        Signature::P384Rolling {
            pubkey: public,
            sig,
            next,
        },
        extension,
    )
}

fn transfer(destination: &AccountId, value: TaoBalance) -> RuntimeCall {
    RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
        dest: destination.clone().into(),
        value,
    })
}

fn validate(
    xt: UncheckedExtrinsic,
) -> Result<sp_runtime::transaction_validity::ValidTransaction, TransactionValidityError> {
    Executive::validate_transaction(TransactionSource::External, xt, System::parent_hash())
}

// PROTECTED_REGRESSION: unsigned migration commitments must revoke the migrated account's classical authorization through Executive, regardless of freeze state; changes require explicit human approval.
#[test]
fn migrated_commitment_rejects_classical_signatures_through_executive() {
    let receipt =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-p384-rolling-succinct.borsh");
    let journal =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-p384-rolling-journal.bin");
    let account = AccountId::new(journal[..32].try_into().expect("fixture address"));
    let genesis = H256::from_slice(&journal[66..]);
    let commitment = key_commitment(
        KeyAlg::P384Rolling,
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-p384-rolling-pq-public.bin"),
    );
    new_test_ext().execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0u32, genesis);
        Balances::make_free_balance_be(&account, INITIAL_BALANCE);
        let migration = UncheckedExtrinsic::new_bare(RuntimeCall::PqKeys(
            pallet_pq_keys::Call::migrate_with_commitment {
                address: account.clone(),
                commitment,
                proof: receipt.to_vec().try_into().expect("bounded receipt"),
            },
        ));
        assert_eq!(
            validate(migration.clone()),
            Err(InvalidTransaction::BadProof.into())
        );
        assert_eq!(
            Executive::apply_extrinsic(migration),
            Err(InvalidTransaction::BadProof.into())
        );
        assert_eq!(
            PqKeys::migrate_with_commitment(
                RuntimeOrigin::none(),
                account.clone(),
                commitment,
                receipt.to_vec().try_into().expect("bounded receipt"),
            ),
            Err(pallet_pq_keys::Error::<Runtime>::InvalidMigrationProof.into())
        );
        assert_eq!(PqCommitmentOf::<Runtime>::get(&account), None);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(account.clone()),
            commitment,
        ));
        assert_eq!(PqCommitmentOf::<Runtime>::get(&account), Some(commitment));
        let sudo = AccountId::new([10; 32]);
        pallet_sudo::Key::<Runtime>::put(&sudo);
        PqCommitmentOf::<Runtime>::insert(
            &sudo,
            key_commitment(KeyAlg::MlDsa65, &ml_dsa_65_public_from_seed(&[12; 32])),
        );
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert!(pallet_pq_keys::EcFrozen::<Runtime>::get());
        let pair = sr25519::Pair::from_seed(&[
            0xfa, 0xc7, 0x95, 0x9d, 0xbf, 0xe7, 0x2f, 0x05, 0x2e, 0x5a, 0x0c, 0x3c, 0x8d, 0x65,
            0x30, 0xf2, 0x02, 0xb0, 0x2f, 0xd8, 0xf9, 0xf5, 0xca, 0x35, 0x80, 0xec, 0x8d, 0xeb,
            0x77, 0x97, 0x47, 0x9e,
        ]);
        assert_eq!(AccountId::from(pair.public()), account);
        let call = transfer(&AccountId::new([9; 32]), TRANSFER);
        for nonce in 0..2 {
            let extension = extension(nonce);
            let signature = SignedPayload::new(call.clone(), extension.clone())
                .expect("signed payload")
                .using_encoded(|payload| pair.sign(payload));
            let classical = UncheckedExtrinsic::new_signed(
                call.clone(),
                Address::Id(account.clone()),
                Signature::Sr25519(signature),
                extension,
            );
            assert_eq!(
                validate(classical.clone()),
                Err(InvalidTransaction::Call.into())
            );
            assert_eq!(
                Executive::apply_extrinsic(classical),
                Err(InvalidTransaction::Call.into())
            );
        }
        assert_eq!(System::account_nonce(&account), 0);
        assert_eq!(Balances::free_balance(&account), INITIAL_BALANCE);
        assert_eq!(
            Balances::free_balance(AccountId::new([9; 32])),
            TaoBalance::new(0)
        );
        for frozen in [true, false] {
            assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), frozen));
            assert_eq!(pallet_pq_keys::EcFrozen::<Runtime>::get(), frozen);
            let ed_pair = ed25519::Pair::from_seed(&[42; 32]);
            let ed_account = AccountId::from(ed_pair.public());
            Balances::make_free_balance_be(&ed_account, INITIAL_BALANCE);
            PqCommitmentOf::<Runtime>::insert(&ed_account, commitment);
            let ed_extension = extension(0);
            let signature = SignedPayload::new(call.clone(), ed_extension.clone())
                .expect("signed payload")
                .using_encoded(|payload| ed_pair.sign(payload));
            let classical = UncheckedExtrinsic::new_signed(
                call.clone(),
                Address::Id(ed_account),
                Signature::Ed25519(signature),
                ed_extension,
            );
            let expected = if frozen {
                InvalidTransaction::Call
            } else {
                InvalidTransaction::BadSigner
            };
            assert_eq!(validate(classical.clone()), Err(expected.into()));
            assert_eq!(Executive::apply_extrinsic(classical), Err(expected.into()));
        }
        let unfrozen_extension = extension(0);
        let signature = SignedPayload::new(call.clone(), unfrozen_extension.clone())
            .expect("signed payload")
            .using_encoded(|payload| pair.sign(payload));
        let classical = UncheckedExtrinsic::new_signed(
            call,
            Address::Id(account),
            Signature::Sr25519(signature),
            unfrozen_extension,
        );
        assert_eq!(
            validate(classical),
            Err(InvalidTransaction::BadSigner.into())
        );
    });
}

#[test]
fn executive_rotates_three_transfers_chains_pool_tags_and_rejects_old_keys() {
    new_test_ext().execute_with(|| {
        let who = AccountId::new([1; 32]);
        let destination = AccountId::new([9; 32]);
        let seed = [4; 32];
        let first_secret = derive_p384_scalar(&seed, 0).expect("scalar");
        let first_public = p384_public_from_scalar(&first_secret);
        let first_commitment = key_commitment(KeyAlg::P384Rolling, &first_public);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(who.clone()),
            first_commitment,
        ));
        let first = rolling_signed(&who, &seed, 0, transfer(&destination, TRANSFER), 0);
        let first_valid = validate(first.clone()).expect("first rolling signature validates");
        let next_public = p384_public_from_scalar(&derive_p384_scalar(&seed, 1).expect("scalar"));
        let next = key_commitment(KeyAlg::P384Rolling, &next_public).hash;
        let (raw_provides, _) = PqKeys::rolling_transaction_tags(&who, next);
        let provides = ("PqKeys:P384Rolling", &raw_provides).encode();
        assert!(
            !first_valid
                .requires
                .iter()
                .any(|tag| tag.starts_with(b"PqKeys:P384Rolling")),
            "first rolling transaction must not wait for its own commitment"
        );
        assert!(
            first_valid.provides.contains(&provides),
            "first validity: {first_valid:?}; expected rolling current tag 0x{}",
            hex::encode(&provides)
        );
        for index in 0..3 {
            let xt = if index == 0 {
                first.clone()
            } else {
                rolling_signed(&who, &seed, index, transfer(&destination, TRANSFER), index)
            };
            let before = PqCommitmentOf::<Runtime>::get(&who).expect("commitment");
            Executive::apply_extrinsic(xt)
                .expect("rolling extrinsic applies")
                .expect("transfer succeeds");
            let after = PqCommitmentOf::<Runtime>::get(&who).expect("next commitment");
            assert_ne!(before, after);
            println!(
                "rotation {index}: 0x{} -> 0x{}",
                hex::encode(before.hash),
                hex::encode(after.hash)
            );
            if index == 1 {
                let third = rolling_signed(&who, &seed, 2, transfer(&destination, TRANSFER), 2);
                let third_valid = validate(third).expect("third rolling signature validates");
                let (third_provides, _) = PqKeys::rolling_transaction_tags(
                    &who,
                    key_commitment(
                        KeyAlg::P384Rolling,
                        &p384_public_from_scalar(&derive_p384_scalar(&seed, 3).expect("scalar")),
                    )
                    .hash,
                );
                assert!(
                    third_valid
                        .provides
                        .contains(&("PqKeys:P384Rolling", &third_provides).encode())
                );
                assert!(
                    !third_valid
                        .requires
                        .iter()
                        .any(|tag| tag.starts_with(b"PqKeys:P384Rolling"))
                );
            }
        }
        assert_eq!(
            Balances::free_balance(&destination),
            TRANSFER * TaoBalance::new(3)
        );
        let previous = rolling_signed(&who, &seed, 0, transfer(&destination, TRANSFER), 3);
        assert_eq!(validate(previous), Err(InvalidTransaction::BadProof.into()));
        let last = rolling_signed(&who, &seed, 2, transfer(&destination, TRANSFER), 3);
        assert_eq!(validate(last), Err(InvalidTransaction::BadProof.into()));
    });
}

// PROTECTED_REGRESSION: a valid rolling rotation must persist after failed dispatch so the old key cannot be replayed; changes require explicit human approval.
#[test]
fn failed_dispatch_still_consumes_the_rolling_commitment() {
    new_test_ext().execute_with(|| {
        let who = AccountId::new([1; 32]);
        let destination = AccountId::new([9; 32]);
        let seed = [5; 32];
        let first_public = p384_public_from_scalar(&derive_p384_scalar(&seed, 0).expect("scalar"));
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(who.clone()),
            key_commitment(KeyAlg::P384Rolling, &first_public),
        ));
        let before = PqCommitmentOf::<Runtime>::get(&who).expect("initial commitment");
        let failed = rolling_signed(
            &who,
            &seed,
            0,
            transfer(&destination, INITIAL_BALANCE * TaoBalance::new(2)),
            0,
        );
        assert!(
            Executive::apply_extrinsic(failed)
                .expect("rolling extrinsic applies")
                .is_err()
        );
        let after = PqCommitmentOf::<Runtime>::get(&who).expect("rotated commitment");
        assert_ne!(before.hash, after.hash);
        assert_eq!(System::account_nonce(&who), 1);
        assert_eq!(Balances::free_balance(&destination), TaoBalance::new(0));
        let old = rolling_signed(&who, &seed, 0, transfer(&destination, TRANSFER), 1);
        assert_eq!(validate(old), Err(InvalidTransaction::BadProof.into()));
        let retry = rolling_signed(&who, &seed, 1, transfer(&destination, TRANSFER), 1);
        Executive::apply_extrinsic(retry)
            .expect("next rolling key applies")
            .expect("next rolling key retries transfer");
        assert_eq!(Balances::free_balance(&destination), TRANSFER);
    });
}

#[test]
fn failed_first_reveal_still_binds_the_key() {
    new_test_ext().execute_with(|| {
        let who = AccountId::new([1; 32]);
        let destination = AccountId::new([9; 32]);
        let public = ml_dsa_65_public_from_seed(&[6; 32]);
        let commitment = key_commitment(KeyAlg::MlDsa65, &public);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(who.clone()),
            commitment
        ));
        let call = transfer(&destination, INITIAL_BALANCE * TaoBalance::new(2));
        let reveal_extension = extension(0);
        let payload = (
            subtensor_hashed::MIGRATED_TX_DOMAIN,
            &who,
            &call,
            &reveal_extension,
            reveal_extension.implicit().expect("implicit"),
        )
            .encode();
        let sig = sign_ml_dsa_65(&[6; 32], &payload, PQ_TRANSACTION_CONTEXT, &[7; 32])
            .expect("signature");
        let reveal = UncheckedExtrinsic::new_signed(
            call,
            Address::Id(who.clone()),
            Signature::PqMlDsa65Reveal {
                signer: who.clone(),
                pubkey: public.to_vec().try_into().unwrap(),
                sig: sig.to_vec().try_into().unwrap(),
            },
            reveal_extension,
        );
        assert!(
            Executive::apply_extrinsic(reveal)
                .expect("reveal applies")
                .is_err(),
            "the first dispatch fails while the reveal persists"
        );
        assert_eq!(System::account_nonce(&who), 1);
        assert!(!PqCommitmentOf::<Runtime>::contains_key(&who));
        assert!(pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(&who));

        let retry_call = transfer(&destination, TRANSFER);
        let retry_extension = extension(1);
        let retry_payload = (
            subtensor_hashed::MIGRATED_TX_DOMAIN,
            &who,
            &retry_call,
            &retry_extension,
            retry_extension.implicit().expect("implicit"),
        )
            .encode();
        let retry_sig = sign_ml_dsa_65(&[6; 32], &retry_payload, PQ_TRANSACTION_CONTEXT, &[8; 32])
            .expect("retry signature");
        let retry = UncheckedExtrinsic::new_signed(
            retry_call,
            Address::Id(who.clone()),
            Signature::PqMlDsa65 {
                signer: who,
                sig: retry_sig.to_vec().try_into().unwrap(),
            },
            retry_extension,
        );
        Executive::apply_extrinsic(retry)
            .expect("ordinary signature retries")
            .expect("ordinary ML-DSA transfer succeeds after failed reveal dispatch");
        assert_eq!(System::account_nonce(AccountId::new([1; 32])), 2);
        assert_eq!(Balances::free_balance(&destination), TRANSFER);
    });
}

// PROTECTED_REGRESSION: a committed H160 must never retain classical authorization; changes require explicit human approval.
#[test]
fn committed_h160_rejects_classical_authorization_before_and_after_reveal() {
    new_test_ext().execute_with(|| {
        let pair = ecdsa::Pair::from_seed(&[21; 32]);
        let public = bip32::secp256k1::PublicKey::from_sec1_bytes(&pair.public().0)
            .expect("secp256k1 public");
        let point = bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint::to_encoded_point(
            &public, false,
        );
        let hash = sp_io::hashing::keccak_256(point.as_bytes().get(1..).expect("uncompressed key"));
        let h160 = H160::from_slice(hash.get(12..).expect("H160 suffix"));
        let backing = AccountId::new(sp_io::hashing::blake2_256(
            &[b"evm:".as_slice(), h160.as_bytes()].concat(),
        ));
        Balances::make_free_balance_be(&backing, INITIAL_BALANCE);
        let pq_public = ml_dsa_65_public_from_seed(&[22; 32]);
        let commitment = key_commitment(KeyAlg::MlDsa65, &pq_public);
        let genesis = System::block_hash(0);
        let message = PqKeys::commitment_bind_message(genesis.as_fixed_bytes(), &h160, commitment);
        let signature = pair.sign_prehashed(&ethereum_message_hash(&message));
        PqKeys::bind_h160_with_commitment(RuntimeOrigin::none(), h160, commitment, signature.0)
            .expect("commitment binding");
        assert_classical_h160_rejected(h160);

        let call = transfer(&AccountId::new([9; 32]), TRANSFER);
        let reveal_extension = extension(0);
        let payload = (
            subtensor_hashed::MIGRATED_TX_DOMAIN,
            &backing,
            &call,
            &reveal_extension,
            reveal_extension.implicit().expect("implicit"),
        )
            .encode();
        let sig = sign_ml_dsa_65(&[22; 32], &payload, PQ_TRANSACTION_CONTEXT, &[23; 32])
            .expect("ML-DSA reveal");
        let reveal = UncheckedExtrinsic::new_signed(
            call,
            Address::Id(backing.clone()),
            Signature::PqMlDsa65Reveal {
                signer: backing,
                pubkey: pq_public.to_vec().try_into().unwrap(),
                sig: sig.to_vec().try_into().unwrap(),
            },
            reveal_extension,
        );
        Executive::apply_extrinsic(reveal)
            .expect("reveal is authorized")
            .expect("transfer succeeds");
        assert!(pallet_pq_keys::PqKeyOfH160::<Runtime>::contains_key(h160));
        assert_classical_h160_rejected(h160);
    });
}

#[test]
fn rolling_pq_evm_call_validates_applies_and_rotates_both_mirrors() {
    use pallet_evm::AddressMapping;

    new_test_ext().execute_with(|| {
        let source = H160::repeat_byte(0x11);
        let target = H160::repeat_byte(0x22);
        let account = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(source);
        let seed = [24; 32];
        let first_public = p384_public_from_scalar(&derive_p384_scalar(&seed, 0).expect("scalar"));
        let first_commitment = key_commitment(KeyAlg::P384Rolling, &first_public);
        PqKeys::do_bind_h160_commitment(source, first_commitment)
            .expect("bind rolling H160 commitment");
        Balances::make_free_balance_be(&account, INITIAL_BALANCE);
        let call = RuntimeCall::PqKeys(pallet_pq_keys::Call::evm_call {
            source,
            target,
            input: Vec::new(),
            value: U256::zero(),
            gas_limit: 25_000,
            max_fee_per_gas: U256::from(10_000_000_000_u64),
            max_priority_fee_per_gas: None,
            access_list: Vec::new(),
        });
        let first = rolling_signed(&account, &seed, 0, call, 0);
        let validity = validate(first.clone()).expect("rolling PQ EVM call validates");
        let (raw_provides, _) = PqKeys::rolling_transaction_tags(
            &account,
            key_commitment(
                KeyAlg::P384Rolling,
                &p384_public_from_scalar(&derive_p384_scalar(&seed, 1).expect("scalar")),
            )
            .hash,
        );
        assert!(
            validity
                .provides
                .contains(&("PqKeys:P384Rolling", &raw_provides).encode())
        );
        Executive::apply_extrinsic(first)
            .expect("rolling PQ EVM call applies")
            .expect("EVM execution succeeds");
        let next = PqCommitmentOf::<Runtime>::get(&account).expect("next commitment");
        assert_ne!(next, first_commitment);
        assert_eq!(PqCommitmentOfH160::<Runtime>::get(source), Some(next));
        // Frontier increments the mapped account nonce in addition to the outer
        // signed extrinsic nonce. The SDK must resynchronize after every PQ EVM call.
        assert_eq!(System::account_nonce(&account), 2);
    });
}

fn assert_classical_h160_rejected(h160: H160) {
    assert_eq!(
        node_subtensor_runtime::evm_origin::ensure_legacy_ethereum_allowed(&h160),
        Err(InvalidTransaction::Custom(220).into())
    );
    let message = ethereum::LegacyTransactionMessage {
        nonce: U256::zero(),
        gas_price: U256::from(1_000_000_000_u64),
        gas_limit: U256::from(21_000),
        action: ethereum::TransactionAction::Call(H160::repeat_byte(2)),
        value: U256::zero(),
        input: Default::default(),
        chain_id: None,
    };
    let pair = ecdsa::Pair::from_seed(&[21; 32]);
    let signature = pair.sign_prehashed(message.hash().as_fixed_bytes());
    let transaction = ethereum::LegacyTransaction {
        nonce: message.nonce,
        gas_price: message.gas_price,
        gas_limit: message.gas_limit,
        action: message.action,
        value: message.value,
        input: message.input,
        signature: ethereum::legacy::TransactionSignature::new(
            u64::from(signature.0[64])
                .checked_add(27)
                .expect("legacy recovery id"),
            H256::from_slice(&signature.0[..32]),
            H256::from_slice(&signature.0[32..64]),
        )
        .expect("transaction signature"),
    };
    let call = RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
        transaction: ethereum::TransactionV3::Legacy(transaction),
    });
    assert_eq!(
        call.check_self_contained(),
        Some(Err(InvalidTransaction::Custom(220).into()))
    );
    let info = call.get_dispatch_info();
    let len = call.encoded_size();
    assert_eq!(
        call.validate_self_contained(&h160, &info, len),
        Some(Err(InvalidTransaction::Custom(220).into()))
    );
    let backing = AccountId::new(sp_io::hashing::blake2_256(
        &[b"evm:".as_slice(), h160.as_bytes()].concat(),
    ));
    let alias = AccountId::new(
        [
            h160.as_bytes(),
            &sp_io::hashing::blake2_256(h160.as_bytes())[..12],
        ]
        .concat()
        .try_into()
        .expect("H160 alias account"),
    );
    assert_eq!(
        node_subtensor_runtime::evm_origin::prepare_hashed_alias(&alias),
        Err(DispatchError::Other("HashedEvmPqBound"))
    );
    assert!(
        node_subtensor_runtime::evm_origin::EnsureAddressTruncatedNonZero::try_address_origin(
            &h160,
            RuntimeOrigin::signed(backing)
        )
        .is_err()
    );
}

#[test]
fn validity_rejected_rolling_and_reveal_do_not_mutate_commitments() {
    new_test_ext().execute_with(|| {
        let who = AccountId::new([1; 32]);
        let destination = AccountId::new([9; 32]);
        let seed = [31; 32];
        let first_public = p384_public_from_scalar(&derive_p384_scalar(&seed, 0).expect("scalar"));
        let first_commitment = key_commitment(KeyAlg::P384Rolling, &first_public);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(who.clone()),
            first_commitment,
        ));
        // Future nonce (5 instead of 0) causes TransactionValidityError::Invalid(Future).
        let future_roll = rolling_signed(&who, &seed, 0, transfer(&destination, TRANSFER), 5);
        assert_eq!(
            Executive::apply_extrinsic(future_roll),
            Err(InvalidTransaction::Future.into())
        );
        // #51: commitment must be rolled back completely on validity rejection.
        assert_eq!(PqCommitmentOf::<Runtime>::get(&who), Some(first_commitment));

        // Same check for PqMlDsa65Reveal with future nonce.
        let ml_who = AccountId::new([2; 32]);
        Balances::make_free_balance_be(&ml_who, INITIAL_BALANCE);
        let ml_public = ml_dsa_65_public_from_seed(&[32; 32]);
        let ml_commitment = key_commitment(KeyAlg::MlDsa65, &ml_public);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(ml_who.clone()),
            ml_commitment,
        ));
        let call = transfer(&destination, TRANSFER);
        let ext = extension(5);
        let payload = (
            subtensor_hashed::MIGRATED_TX_DOMAIN,
            &ml_who,
            &call,
            &ext,
            ext.implicit().expect("implicit"),
        )
            .encode();
        let sig = sign_ml_dsa_65(&[32; 32], &payload, PQ_TRANSACTION_CONTEXT, &[33; 32])
            .expect("ML-DSA signature");
        let future_reveal = UncheckedExtrinsic::new_signed(
            call,
            Address::Id(ml_who.clone()),
            Signature::PqMlDsa65Reveal {
                signer: ml_who.clone(),
                pubkey: ml_public.to_vec().try_into().unwrap(),
                sig: sig.to_vec().try_into().unwrap(),
            },
            ext,
        );
        assert_eq!(
            Executive::apply_extrinsic(future_reveal),
            Err(InvalidTransaction::Future.into())
        );
        assert_eq!(PqCommitmentOf::<Runtime>::get(&ml_who), Some(ml_commitment));
        assert!(!pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(&ml_who));
    });
}

#[test]
fn p384_rolling_transition_upgrades_to_ml_dsa_and_reveals_through_executive() {
    new_test_ext().execute_with(|| {
        let who = AccountId::new([1; 32]);
        let destination = AccountId::new([9; 32]);
        let seed = [35; 32];
        let secret = derive_p384_scalar(&seed, 0).expect("scalar");
        let public = p384_public_from_scalar(&secret);
        let initial = key_commitment(KeyAlg::P384Rolling, &public);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(who.clone()),
            initial,
        ));

        let ml_seed = [36; 32];
        let ml_public = ml_dsa_65_public_from_seed(&ml_seed);
        let ml_commitment = key_commitment(KeyAlg::MlDsa65, &ml_public);
        let call = transfer(&destination, TRANSFER);
        let ext = extension(0);
        let payload = (
            subtensor_hashed::MIGRATED_TX_DOMAIN,
            &who,
            &call,
            &ext,
            ext.implicit().expect("implicit"),
        )
            .encode();
        let sig = sign_p384_rolling_transition(
            &secret,
            &payload,
            ml_commitment.alg as u8,
            &ml_commitment.hash,
        )
        .expect("P-384 transition signature");
        let transition_xt = UncheckedExtrinsic::new_signed(
            call,
            Address::Id(who.clone()),
            Signature::P384RollingTransition {
                pubkey: public,
                sig,
                next_alg: ml_commitment.alg as u8,
                next_hash: ml_commitment.hash,
            },
            ext,
        );
        Executive::apply_extrinsic(transition_xt)
            .expect("transition extrinsic applies")
            .expect("transition transfer succeeds");
        assert_eq!(PqCommitmentOf::<Runtime>::get(&who), Some(ml_commitment));

        // Now reveal the transitioned ML-DSA-65 key on nonce 1.
        let reveal_call = transfer(&destination, TRANSFER);
        let reveal_ext = extension(1);
        let reveal_payload = (
            subtensor_hashed::MIGRATED_TX_DOMAIN,
            &who,
            &reveal_call,
            &reveal_ext,
            reveal_ext.implicit().expect("implicit"),
        )
            .encode();
        let reveal_sig =
            sign_ml_dsa_65(&ml_seed, &reveal_payload, PQ_TRANSACTION_CONTEXT, &[37; 32])
                .expect("ML-DSA reveal");
        let reveal_xt = UncheckedExtrinsic::new_signed(
            reveal_call,
            Address::Id(who.clone()),
            Signature::PqMlDsa65Reveal {
                signer: who.clone(),
                pubkey: ml_public.to_vec().try_into().unwrap(),
                sig: reveal_sig.to_vec().try_into().unwrap(),
            },
            reveal_ext,
        );
        Executive::apply_extrinsic(reveal_xt)
            .expect("reveal applies")
            .expect("reveal transfer succeeds");
        assert!(!PqCommitmentOf::<Runtime>::contains_key(&who));
        assert!(pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(&who));
        assert_eq!(
            Balances::free_balance(&destination),
            TRANSFER * TaoBalance::new(2)
        );
    });
}

#[test]
fn p384_rolling_outer_and_inner_mev_shield_apply_sequentially_in_one_block() {
    new_test_ext().execute_with(|| {
        let who = AccountId::new([1; 32]);
        let destination = AccountId::new([9; 32]);
        let seed = [41; 32];
        let initial_public =
            p384_public_from_scalar(&derive_p384_scalar(&seed, 0).expect("scalar 0"));
        let initial_commitment = key_commitment(KeyAlg::P384Rolling, &initial_public);
        let after_outer_public =
            p384_public_from_scalar(&derive_p384_scalar(&seed, 1).expect("scalar 1"));
        let after_outer_commitment = key_commitment(KeyAlg::P384Rolling, &after_outer_public);
        let after_inner_public =
            p384_public_from_scalar(&derive_p384_scalar(&seed, 2).expect("scalar 2"));
        let after_inner_commitment = key_commitment(KeyAlg::P384Rolling, &after_inner_public);

        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(who.clone()),
            initial_commitment,
        ));

        // Inner shielded transaction signed at rolling index 1 (nonce 1) before submission.
        let inner_call = transfer(&destination, TRANSFER);
        let inner_xt = rolling_signed(&who, &seed, 1, inner_call, 1);

        // Seed NextKey and construct a syntactically valid MEV Shield ciphertext carrier.
        let next_key_raw = vec![0x5au8; 1184];
        let key_hash = sp_io::hashing::twox_128(&next_key_raw);
        pallet_shield::NextKey::<Runtime>::put(
            frame_support::BoundedVec::try_from(next_key_raw).expect("bounded next key"),
        );
        let mut carrier = Vec::new();
        carrier.extend_from_slice(&key_hash);
        carrier.extend_from_slice(&1088u16.to_le_bytes());
        carrier.extend_from_slice(&[0x11u8; 1088]);
        carrier.extend_from_slice(&[0x22u8; 24]);
        carrier.extend_from_slice(&inner_xt.encode());

        // Outer carrier transaction signed at rolling index 0 (nonce 0) with mortal era.
        let outer_call = RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted {
            ciphertext: frame_support::BoundedVec::try_from(carrier).expect("bounded"),
        });
        let secret0 = derive_p384_scalar(&seed, 0).expect("scalar 0");
        let outer_ext: TxExtension = (
            (
                check_nonzero_sender::CheckNonZeroSender::new(),
                frame_system::CheckSpecVersion::new(),
                frame_system::CheckTxVersion::new(),
                frame_system::CheckGenesis::new(),
                check_mortality::CheckMortality::from(Era::mortal(4, 0)),
                check_nonce::CheckNonce::from(0),
                frame_system::CheckWeight::new(),
            ),
            (
                transaction_payment_wrapper::ChargeTransactionPaymentWrapper::new(TaoBalance::new(
                    0,
                )),
                sudo_wrapper::SudoTransactionExtension::new(),
                pallet_shield::CheckShieldedTxValidity::new(),
                pallet_subtensor::SubtensorTransactionExtension::new(),
                pallet_drand::drand_priority::DrandPriority::new(),
                pallet_pq_keys::CheckPqBinding::new(),
            ),
            frame_metadata_hash_extension::CheckMetadataHash::new(false),
        );
        let outer_payload = (
            subtensor_hashed::MIGRATED_TX_DOMAIN,
            &who,
            &outer_call,
            &outer_ext,
            outer_ext.implicit().expect("implicit"),
        )
            .encode();
        let outer_sig = sign_p384_rolling(&secret0, &outer_payload, &after_outer_commitment.hash)
            .expect("outer P-384 sig");
        let outer_xt = UncheckedExtrinsic::new_signed(
            outer_call,
            Address::Id(who.clone()),
            Signature::P384Rolling {
                pubkey: initial_public,
                sig: outer_sig,
                next: after_outer_commitment.hash,
            },
            outer_ext,
        );

        // Outer validates against index 0 and advances commitment 0 -> 1.
        Executive::validate_transaction(
            TransactionSource::External,
            outer_xt.clone(),
            System::block_hash(0),
        )
        .expect("outer P-384 rolling carrier validates");
        Executive::apply_extrinsic(outer_xt)
            .expect("outer P-384 rolling carrier applies")
            .expect("submit_encrypted dispatches");
        assert_eq!(
            PqCommitmentOf::<Runtime>::get(&who),
            Some(after_outer_commitment)
        );
        assert_eq!(System::account_nonce(&who), 1);

        // Decrypted inner applies immediately in the same/next block at index 1 -> 2.
        Executive::apply_extrinsic(inner_xt)
            .expect("inner P-384 rolling tx applies after outer carrier")
            .expect("inner transfer succeeds");
        assert_eq!(
            PqCommitmentOf::<Runtime>::get(&who),
            Some(after_inner_commitment)
        );
        assert_eq!(System::account_nonce(&who), 2);
        assert_eq!(Balances::free_balance(&destination), TRANSFER);
    });
}
