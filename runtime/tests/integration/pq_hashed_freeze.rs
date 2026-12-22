//! Freeze decisions use the verified account authorization kind.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use codec::Encode;
use frame_support::traits::Currency;
use node_subtensor_runtime::{
    Address, Balances, BuildStorage, Executive, RuntimeCall, RuntimeGenesisConfig, System,
    UncheckedExtrinsic, check_mortality, check_nonce, check_nonzero_sender, sudo_wrapper,
    transaction_payment_wrapper,
};
use sp_core::{Pair, sr25519};
use sp_runtime::{generic::Era, traits::TransactionExtension};
use subtensor_hashed::{Descriptor, Scheme, SignerAddress, account_id, key_commitment};

fn pq_signed(call: RuntimeCall, address: Vec<u8>) -> UncheckedExtrinsic {
    UncheckedExtrinsic::new_signed(
        call,
        Address::Raw(address),
        Signature::Ed25519(sp_core::ed25519::Signature::from_raw(
            subtensor_hashed::mldsa::CARRIER_SIGNATURE,
        )),
        extra(0),
    )
}

fn register_hashed(descriptor: impl Into<pallet_hashed_accounts::RegistrationDescriptor>) {
    pallet_admin_utils::HashedAccountsEnabled::<node_subtensor_runtime::Runtime>::put(true);
    let pair = sr25519::Pair::from_seed(&[90; 32]);
    let sponsor = AccountId::from(pair.public());
    let _ = Balances::make_free_balance_be(&sponsor, TaoBalance::new(1_000_000_000_000));
    let call = RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register {
        descriptor: descriptor.into(),
    });
    let extension = extra(System::account_nonce(&sponsor));
    let signature = Signature::Sr25519(
        pair.sign(&(&call, &extension, extension.implicit().expect("implicit")).encode()),
    );
    let xt = UncheckedExtrinsic::new_signed(call, Address::Id(sponsor), signature, extension);
    Executive::apply_extrinsic(xt)
        .expect("sponsored registration")
        .expect("registration dispatches");
}

fn install_pq_sudo() {
    let sudo = AccountId::new([10; 32]);
    pallet_sudo::Key::<node_subtensor_runtime::Runtime>::put(&sudo);
    pallet_pq_keys::PqCommitmentOf::<node_subtensor_runtime::Runtime>::insert(
        &sudo,
        pallet_pq_keys::key_commitment(
            pallet_pq_keys::KeyAlg::MlDsa65,
            &pallet_pq_keys::ml_dsa_65_public_from_seed(&[12; 32]),
        ),
    );
}

fn remark_call() -> RuntimeCall {
    RuntimeCall::System(frame_system::Call::remark { remark: vec![1] })
}

// PROTECTED_REGRESSION: hashed ML-DSA authorization remains available during EC freeze; changes require explicit human approval.
#[test]
fn hashed_pq_authorizations_remain_valid_during_freeze() {
    let seed = (0u32..256)
        .map(|attempt| {
            let mut seed = [17; 32];
            seed[..4].copy_from_slice(&attempt.to_le_bytes());
            let public =
                subtensor_hashed::mldsa::public_key_from_seed(&seed).expect("ML-DSA public");
            let descriptor = subtensor_hashed::mldsa::Descriptor {
                version: 2,
                algorithm: subtensor_hashed::mldsa::FIXED_ALGORITHM,
                initial_commitment: subtensor_hashed::mldsa::commitment(&public),
            };
            (seed, public, descriptor)
        })
        .find(|(_, _, descriptor)| {
            subtensor_hashed::mldsa::rejects_legacy_public_keys(
                &subtensor_hashed::mldsa::account_id(descriptor),
            )
        })
        .expect("admissible ML-DSA account");
    let (seed, public, descriptor) = seed;
    let who = AccountId::new(subtensor_hashed::mldsa::account_id(&descriptor));
    let header = subtensor_hashed::mldsa::Header {
        account: *who.as_ref(),
        version: 2,
        algorithm: descriptor.algorithm,
        generation: 0,
        public_key: public,
        next_commitment: descriptor.initial_commitment,
    };
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("genesis")
        .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        pallet_admin_utils::HashedAccountsEnabled::<node_subtensor_runtime::Runtime>::put(true);
        let _ = Balances::make_free_balance_be(&who, TaoBalance::new(1_000_000_000_000));
        let call = remark_call();
        let extension = extra(0);
        let payload = (&call, &extension, extension.implicit().expect("implicit")).encode();
        let signed = header
            .sign(&seed, &payload, &[3; 32])
            .expect("ML-DSA signature");
        assert!(signed.verify(&payload));
        let xt = pq_signed(call, signed.encode());
        install_pq_sudo();
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            true
        ));
        Executive::apply_extrinsic(xt)
            .expect("hashed ML-DSA remains valid during freeze")
            .expect("hashed ML-DSA call dispatches");
    });
}

// PROTECTED_REGRESSION: hashed Falcon authorization remains available during EC freeze; changes require explicit human approval.
#[test]
fn falcon_authorization_remains_valid_during_freeze() {
    use subtensor_hashed::falcon;
    let profile = falcon::FIXED_ALGORITHM_512;
    let public = (0u32..256)
        .map(|attempt| {
            let mut seed = [0; 32];
            seed[..4].copy_from_slice(&attempt.to_le_bytes());
            let public = falcon::public_key_from_seed(profile, &seed).expect("Falcon public");
            let descriptor = subtensor_hashed::mldsa::Descriptor {
                version: falcon::VERSION,
                algorithm: profile,
                initial_commitment: falcon::commitment(profile, &public).expect("commitment"),
            };
            (seed, public, descriptor)
        })
        .find(|(_, _, descriptor)| {
            subtensor_hashed::mldsa::rejects_legacy_public_keys(
                &subtensor_hashed::mldsa::account_id(descriptor),
            )
        })
        .expect("valid Falcon account");
    let (seed, public, descriptor) = public;
    let who = AccountId::new(subtensor_hashed::mldsa::account_id(&descriptor));
    let header = falcon::Header {
        account: *who.as_ref(),
        version: falcon::VERSION,
        algorithm: profile,
        generation: 0,
        public_key: public,
        next_commitment: descriptor.initial_commitment,
    };
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("genesis")
        .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        pallet_admin_utils::HashedAccountsEnabled::<node_subtensor_runtime::Runtime>::put(true);
        let _ = Balances::make_free_balance_be(&who, TaoBalance::new(1_000_000_000_000));
        let call = remark_call();
        let extension = extra(0);
        let payload = (&call, &extension, extension.implicit().expect("implicit")).encode();
        let signed = header
            .sign(&seed, &payload, &[3; 32])
            .expect("Falcon signature");
        install_pq_sudo();
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            true
        ));
        Executive::apply_extrinsic(pq_signed(call, signed.encode()))
            .expect("Falcon remains valid during freeze")
            .expect("Falcon call dispatches");
    });
}
use subtensor_runtime_common::{AccountId, Signature, TaoBalance};

fn extra(nonce: u32) -> node_subtensor_runtime::TxExtension {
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

fn legacy_hashed_transfer(who: &AccountId, signer: &sr25519::Pair) -> UncheckedExtrinsic {
    let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
    let address = SignerAddress {
        version: 1,
        account: *who.as_ref(),
        scheme: Scheme::Sr25519,
        generation: 0,
        public_key: signer.public().0,
        next_commitment: key_commitment(
            Scheme::Sr25519,
            &sr25519::Pair::from_seed(&[92; 32]).public().0,
        ),
    };
    let extension = extra(System::account_nonce(who));
    let message =
        node_subtensor_runtime::hashed_extrinsic::signing_hash(&address, &call, &extension)
            .expect("implicit");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Raw(address.encode()),
        Signature::Sr25519(signer.sign(&message)),
        extension,
    )
}

// PROTECTED_REGRESSION: registered V1 wallets retain self-service access during a freeze; changes require explicit human approval.
#[test]
fn freeze_accepts_registered_v1_commitments_and_rejects_replays_and_first_use() {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("genesis")
        .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        let descriptor = Descriptor {
            version: 1,
            scheme: Scheme::Sr25519,
            initial_commitment: key_commitment(
                Scheme::Sr25519,
                &sr25519::Pair::from_seed(&[91; 32]).public().0,
            ),
        };
        let who = AccountId::new(account_id(&descriptor));
        register_hashed(descriptor);
        let _ = Balances::make_free_balance_be(&who, TaoBalance::new(1_000_000_000_000));
        install_pq_sudo();
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            true
        ));
        pallet_admin_utils::HashedAccountsEnabled::<node_subtensor_runtime::Runtime>::put(false);
        let proof = legacy_hashed_transfer(&who, &sr25519::Pair::from_seed(&[91; 32]));
        Executive::apply_extrinsic(proof.clone())
            .expect("registered V1 authorization")
            .expect("remark dispatches");
        let record = pallet_hashed_accounts::Accounts::<node_subtensor_runtime::Runtime>::get(&who)
            .expect("record");
        assert_eq!(record.generation, 1);
        assert!(Executive::apply_extrinsic(proof).is_err());
        pallet_admin_utils::HashedAccountsEnabled::<node_subtensor_runtime::Runtime>::put(true);
        let (unknown, first_key) = (0u8..=255)
            .find_map(|seed| {
                let pair = sr25519::Pair::from_seed(&[seed; 32]);
                let descriptor = Descriptor {
                    version: 1,
                    scheme: Scheme::Sr25519,
                    initial_commitment: key_commitment(Scheme::Sr25519, &pair.public().0),
                };
                let account = account_id(&descriptor);
                (account != *AsRef::<[u8; 32]>::as_ref(&who)
                    && subtensor_hashed::mldsa::rejects_legacy_public_keys(&account))
                .then_some((AccountId::new(account), pair))
            })
            .expect("admissible first-spend account");
        let _ = Balances::make_free_balance_be(&unknown, TaoBalance::new(1_000_000_000_000));
        let first_spend = legacy_hashed_transfer(&unknown, &first_key);
        assert!(Executive::apply_extrinsic(first_spend.clone()).is_err());
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            false
        ));
        Executive::apply_extrinsic(first_spend)
            .expect("first spend accepted after thaw")
            .expect("remark dispatches");
    });
}
