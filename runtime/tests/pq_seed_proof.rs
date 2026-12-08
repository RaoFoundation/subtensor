//! Production RISC Zero seed and EVM migrations through the Executive unsigned path.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use node_subtensor_runtime::{
    Executive, PqKeys, Runtime, RuntimeCall, RuntimeGenesisConfig, RuntimeOrigin, System,
    UncheckedExtrinsic,
};
use pallet_pq_keys::{EvmMigrationProofJournal, MigrationProofJournal, PqScheme, SeedStatement};
use sp_runtime::BuildStorage;
use subtensor_runtime_common::AccountId;

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis")
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn apply_unsigned(call: RuntimeCall) {
    let xt = UncheckedExtrinsic::new_bare(call);
    let block_hash = System::parent_hash();
    Executive::validate_transaction(
        sp_runtime::transaction_validity::TransactionSource::External,
        xt.clone(),
        block_hash,
    )
    .expect("unsigned migration validates");
    Executive::apply_extrinsic(xt)
        .expect("unsigned migration applies")
        .expect("unsigned migration dispatches");
}

#[test]
fn ledger_receipt_migrates_through_executive() {
    let receipt = include_bytes!("../../pallets/pq-keys/src/fixtures/r0-ledger-succinct.borsh");
    let pq_public = include_bytes!("../../pallets/pq-keys/src/fixtures/r0-ledger-pq-public.bin");
    let journal = include_bytes!("../../pallets/pq-keys/src/fixtures/r0-ledger-journal.bin");
    let address = AccountId::new(journal[..32].try_into().expect("fixture address"));
    let genesis = sp_core::H256::from_slice(&journal[66..]);
    let expected = MigrationProofJournal::for_seed(
        address.clone().into(),
        SeedStatement::LedgerEd25519Bip32,
        PqScheme::MlDsa65,
        pq_public,
        genesis.into(),
    )
    .to_bytes();
    assert_eq!(&expected, journal);
    new_test_ext().execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0u32, genesis);
        let call = RuntimeCall::PqKeys(pallet_pq_keys::Call::migrate_with_seed_proof {
            address: address.clone(),
            statement: SeedStatement::LedgerEd25519Bip32,
            scheme: PqScheme::MlDsa65,
            pq_public: pq_public.to_vec().try_into().expect("bounded public key"),
            proof: receipt.to_vec().try_into().expect("bounded receipt"),
        });
        assert!(
            Executive::validate_transaction(
                sp_runtime::transaction_validity::TransactionSource::External,
                UncheckedExtrinsic::new_bare(call.clone()),
                System::parent_hash(),
            )
            .is_err(),
            "stateless accounts must be rejected before unsigned proof verification"
        );
        frame_system::Pallet::<Runtime>::inc_providers(&address);
        apply_unsigned(call);
        assert!(pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(address));
        assert_eq!(pallet_pq_keys::MigrationsThisBlock::<Runtime>::get(), 1);
        assert_eq!(
            <<Runtime as pallet_pq_keys::Config>::MaxMigrationProofLen as frame_support::traits::Get<u32>>::get() as usize,
            256 * 1024
        );
    });
}

#[test]
fn evm_receipt_migrates_through_executive() {
    let receipt = include_bytes!("../../pallets/pq-keys/src/fixtures/r0-evm-succinct.borsh");
    let pq_public = include_bytes!("../../pallets/pq-keys/src/fixtures/r0-evm-pq-public.bin");
    let journal = include_bytes!("../../pallets/pq-keys/src/fixtures/r0-evm-journal.bin");
    let address = sp_core::H160::from_slice(&journal[..20]);
    let genesis = sp_core::H256::from_slice(&journal[54..]);
    let expected =
        EvmMigrationProofJournal::new(address, PqScheme::MlDsa65, pq_public, genesis.into())
            .to_bytes();
    assert_eq!(&expected, journal);
    new_test_ext().execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0u32, genesis);
        let call = RuntimeCall::PqKeys(pallet_pq_keys::Call::migrate_h160_with_proof {
            address,
            scheme: PqScheme::MlDsa65,
            pq_public: pq_public.to_vec().try_into().expect("bounded public key"),
            proof: receipt.to_vec().try_into().expect("bounded receipt"),
        });
        assert!(!codec::Encode::encode(&call).is_empty());
        assert!(
            Executive::validate_transaction(
                sp_runtime::transaction_validity::TransactionSource::External,
                UncheckedExtrinsic::new_bare(call.clone()),
                System::parent_hash(),
            )
            .is_err(),
            "stateless H160 accounts must be rejected before unsigned proof verification"
        );
        let mapped =
            <node_subtensor_runtime::Runtime as pallet_pq_keys::Config>::h160_binding_account(
                address,
            )
            .expect("fixture H160 maps to its native balance account");
        frame_system::Pallet::<Runtime>::inc_providers(&mapped);
        apply_unsigned(call);
        assert!(pallet_pq_keys::PqKeyOfH160::<Runtime>::contains_key(
            address
        ));
        let mirrored = pallet_pq_keys::PqKeyOf::<Runtime>::get(mapped)
            .expect("H160 migration writes the native mirror");
        let h160_binding = pallet_pq_keys::PqKeyOfH160::<Runtime>::get(address)
            .expect("H160 migration writes its binding");
        assert_eq!(mirrored.scheme, h160_binding.scheme);
        assert_eq!(mirrored.public, h160_binding.public);
        assert_eq!(pallet_pq_keys::MigrationsThisBlock::<Runtime>::get(), 1);
        assert_eq!(
            PqKeys::migrate_h160_with_proof(
                RuntimeOrigin::none(),
                address,
                PqScheme::MlDsa65,
                pq_public.to_vec().try_into().expect("bounded public key"),
                receipt.to_vec().try_into().expect("bounded receipt"),
            ),
            Err(pallet_pq_keys::Error::<Runtime>::AlreadyBound.into())
        );
    });
}
