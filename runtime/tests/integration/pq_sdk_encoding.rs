//! The production SDK codec produces PQ transactions accepted by Executive.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use bittensor_core::{
    codec::{Value, extrinsic::TxParams},
    keys::{P384RollingKeypair, PqMigrationKeypair},
    runtime::Runtime as CoreRuntime,
};
use codec::{Decode, Encode};
use node_subtensor_runtime::{
    Address, BuildStorage, Executive, Runtime, RuntimeCall, RuntimeGenesisConfig, System,
    UncheckedExtrinsic, VERSION,
};
use pallet_pq_keys::derive_pq_seed_from_mnemonic;
use sp_core::{Pair, sr25519};
use sp_runtime::generic::Preamble;
use subtensor_runtime_common::{AccountId, Signature, TaoBalance};

const MNEMONIC: &str = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";

fn setup() -> (sp_io::TestExternalities, AccountId) {
    let pair = sr25519::Pair::from_string_with_seed(MNEMONIC, None)
        .expect("mnemonic")
        .0;
    let who = AccountId::from(pair.public());
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
        balances: pallet_balances::GenesisConfig {
            balances: vec![(who.clone(), TaoBalance::new(1_000_000_000_000))],
            dev_accounts: None,
        },
        ..Default::default()
    }
    .build_storage()
    .expect("genesis")
    .into();
    ext.execute_with(|| System::set_block_number(1));
    (ext, who)
}

fn core(who: &AccountId, call: &RuntimeCall) -> (CoreRuntime, TxParams, Vec<u8>) {
    let metadata = Runtime::metadata_at_version(15).expect("metadata");
    let core = CoreRuntime::parse(
        metadata.as_ref(),
        VERSION.spec_version,
        VERSION.transaction_version,
        42,
    )
    .expect("core metadata");
    let params = TxParams {
        era: Value::str("00"),
        nonce: 0,
        tip: 0,
        tip_asset_id: None,
        genesis_hash: System::block_hash(0).into(),
        era_block_hash: System::block_hash(0).into(),
        metadata_hash: None,
    };
    let payload = core
        .pq_signature_payload(who.as_ref(), &call.encode(), &params)
        .expect("payload");
    (core, params, payload)
}

// PROTECTED_REGRESSION: production SDK encoding preserves ML-DSA transaction authorization through Executive; changes require explicit human approval.
#[test]
fn sdk_pq_extrinsic_applies_through_executive() {
    let (mut ext, who) = setup();
    ext.execute_with(|| {
        let seed = derive_pq_seed_from_mnemonic(MNEMONIC, "").expect("PQ seed");
        let pair = PqMigrationKeypair::from_pq_seed(seed).expect("PQ keypair");
        pallet_pq_keys::PqKeyOf::<Runtime>::insert(
            &who,
            pallet_pq_keys::BoundPqKey {
                scheme: pallet_pq_keys::PqScheme::MlDsa65,
                public: pair.public_key().to_vec().try_into().unwrap(),
            },
        );
        let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![42] });
        let (core, params, payload) = core(&who, &call);
        let signature = pair
            .sign_for_address_with_randomness(*who.as_ref(), &payload, &[0; 32])
            .expect("PQ signature");
        assert_eq!(signature.sig.len(), 3309);
        let (encoded, _) = core
            .encode_pq_migration_extrinsic(&call.encode(), &signature, &params)
            .expect("SDK encoding");
        let xt = UncheckedExtrinsic::decode(&mut &encoded[..]).expect("runtime decoding");
        let UncheckedExtrinsic::Legacy(inner) = &xt;
        let Preamble::Signed(Address::Id(address), Signature::PqMlDsa65 { signer, .. }, _) =
            &inner.0.preamble
        else {
            panic!("SDK must use MultiAddress::Id and the single PQ signature variant")
        };
        assert_eq!(address, &who);
        assert_eq!(signer, &who);
        Executive::apply_extrinsic(xt)
            .expect("SDK transaction applies")
            .expect("SDK transaction dispatches");
    });
}

// PROTECTED_REGRESSION: production SDK encoding preserves P-384 rolling transaction authorization through Executive; changes require explicit human approval.
#[test]
fn sdk_p384_extrinsic_applies_through_executive() {
    let (mut ext, who) = setup();
    ext.execute_with(|| {
        let seed = [19; 32];
        let pair = P384RollingKeypair::from_seed(&seed, 0);
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(
            &who,
            pallet_pq_keys::KeyCommitment {
                alg: pallet_pq_keys::KeyAlg::P384Rolling,
                hash: pair.commitment().into(),
            },
        );
        let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![43] });
        let (core, params, payload) = core(&who, &call);
        let signature = pair.sign_next(&seed, &payload).expect("P-384 signature");
        let (encoded, _) = core
            .encode_p384_rolling_extrinsic(&call.encode(), *who.as_ref(), &signature, &params)
            .expect("SDK encoding");
        let xt = UncheckedExtrinsic::decode(&mut &encoded[..]).expect("runtime decoding");
        let UncheckedExtrinsic::Legacy(inner) = &xt;
        let Preamble::Signed(Address::Id(address), Signature::P384Rolling { .. }, _) =
            &inner.0.preamble
        else {
            panic!("SDK must use MultiAddress::Id and the rolling P-384 signature variant")
        };
        assert_eq!(address, &who);
        Executive::apply_extrinsic(xt)
            .expect("SDK transaction applies")
            .expect("SDK transaction dispatches");
    });
}

#[test]
fn sdk_ml_dsa_44_extrinsic_applies_through_executive() {
    use bittensor_core::keys::MlDsa44PqMigrationKeypair;

    let (mut ext, who) = setup();
    ext.execute_with(|| {
        let pair = MlDsa44PqMigrationKeypair::from_mini_secret(&[44; 32]);
        pallet_pq_keys::PqKeyOf::<Runtime>::insert(
            &who,
            pallet_pq_keys::BoundPqKey {
                scheme: pallet_pq_keys::PqScheme::MlDsa44,
                public: pair.public_key().to_vec().try_into().unwrap(),
            },
        );
        let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![44] });
        let (core, params, payload) = core(&who, &call);
        let signature = pair
            .sign_for_address(*who.as_ref(), &payload)
            .expect("ML-DSA-44 signature");
        assert_eq!(signature.sig.len(), 2420);
        let (encoded, _) = core
            .encode_ml_dsa_44_pq_migration_extrinsic(&call.encode(), &signature, &params)
            .expect("SDK ML-DSA-44 encoding");
        let xt = UncheckedExtrinsic::decode(&mut &encoded[..]).expect("runtime decoding");
        let UncheckedExtrinsic::Legacy(inner) = &xt;
        let Preamble::Signed(Address::Id(address), Signature::PqMlDsa44 { signer, .. }, _) =
            &inner.0.preamble
        else {
            panic!("SDK must use MultiAddress::Id and Signature::PqMlDsa44 (variant 8)")
        };
        assert_eq!(address, &who);
        assert_eq!(signer, &who);
        Executive::apply_extrinsic(xt)
            .expect("SDK ML-DSA-44 transaction applies")
            .expect("SDK ML-DSA-44 transaction dispatches");
    });
}

// PROTECTED_REGRESSION: funded accounts sharing an ML-DSA key have distinct transaction authorizations; changes require explicit human approval.
#[test]
fn shared_pq_key_signs_distinct_payloads_for_each_funded_account() {
    use frame_support::traits::Currency;
    use node_subtensor_runtime::Balances;
    let (mut ext, first) = setup();
    let second = AccountId::new([42; 32]);
    let recipient = AccountId::new([43; 32]);
    let amount = TaoBalance::new(1_000_000_000);
    ext.execute_with(|| {
        let _ = Balances::make_free_balance_be(&second, Balances::free_balance(&first));
        let key = PqMigrationKeypair::from_pq_seed([2; 32]).unwrap();
        let call = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: recipient.clone().into(),
            value: amount,
        });
        let [first_payload, second_payload] = [&first, &second].map(|who| {
            pallet_pq_keys::PqKeyOf::<Runtime>::insert(
                who,
                pallet_pq_keys::BoundPqKey {
                    scheme: pallet_pq_keys::PqScheme::MlDsa65,
                    public: key.public_key().to_vec().try_into().unwrap(),
                },
            );
            let (sdk, params, payload) = core(who, &call);
            let auth = key
                .sign_for_address_with_randomness(*who.as_ref(), &payload, &[7; 32])
                .unwrap();
            let (bytes, _) = sdk
                .encode_pq_migration_extrinsic(&call.encode(), &auth, &params)
                .unwrap();
            Executive::apply_extrinsic(UncheckedExtrinsic::decode(&mut &bytes[..]).unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(System::account_nonce(who), 1);
            payload
        });
        assert_ne!(first_payload, second_payload);
        assert_eq!(
            Balances::free_balance(&recipient),
            TaoBalance::new(2_000_000_000)
        );
    });
}
