//! Production RISC Zero seed and EVM V1 rotating migrations through the Executive unsigned path.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use codec::{Decode, Encode};
use frame_support::traits::Currency;
use node_subtensor_runtime::{
    Address, Balances, Executive, PqKeys, Runtime, RuntimeCall, RuntimeGenesisConfig,
    RuntimeOrigin, System, TxExtension, UncheckedExtrinsic, check_mortality, check_nonce,
    check_nonzero_sender, sudo_wrapper, transaction_payment_wrapper,
};
use pallet_evm::FeeCalculator;
use pallet_pq_keys::{EvmMigrationProofJournal, MigrationProofJournal, SeedStatement};
use sp_core::{H160, U256, sr25519};
use sp_runtime::{BuildStorage, generic::Era, traits::TransactionExtension};
use subtensor_hashed::{Descriptor, Proof, Scheme, SignerAddress};
use subtensor_runtime_common::{AccountId, Signature, TaoBalance};

const MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis")
        .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        pallet_evm_chain_id::ChainId::<Runtime>::put(964);
        pallet_evm::DisableWhitelistCheck::<Runtime>::put(true);
        // Seed a PQ-bound Sudo account so `PqKeys::set_ec_frozen(true)` passes freeze readiness.
        let sudo = AccountId::new([0x53; 32]);
        let sudo_pub = pallet_pq_keys::ml_dsa_65_public_from_seed(&[0x53; 32]);
        pallet_sudo::Key::<Runtime>::put(sudo.clone());
        pallet_pq_keys::PqKeyOf::<Runtime>::insert(
            &sudo,
            pallet_pq_keys::BoundPqKey {
                scheme: pallet_pq_keys::PqScheme::MlDsa65,
                public: sudo_pub.to_vec().try_into().expect("bounded ML-DSA-65 pub"),
            },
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

fn rotating_sr25519_tx(
    account: &AccountId,
    master_seed: &[u8; 32],
    generation: u64,
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let kp = bittensor_core::keys::Keypair::from_migrated_seed(
        master_seed,
        *account.as_ref(),
        bittensor_core::keys::CRYPTO_HASHED,
        42,
    )
    .expect("migrated V1 keypair");
    let ext = extension(nonce);
    let payload = (&call, &ext, ext.implicit().expect("implicit")).encode();
    let proof_bytes = kp
        .at_generation(generation)
        .expect("generation")
        .sign_authorization(&payload)
        .expect("sign_authorization");
    let proof = Proof::decode(&mut &proof_bytes[..]).expect("proof");
    let addr = SignerAddress {
        version: 1,
        account: *account.as_ref(),
        scheme: Scheme::Sr25519,
        generation: proof.generation,
        public_key: proof.public_key,
        next_commitment: proof.next_commitment,
    };
    UncheckedExtrinsic::new_signed(
        call,
        Address::Raw(addr.encode()),
        Signature::Sr25519(sr25519::Signature::from_raw(proof.signature)),
        ext,
    )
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
    let receipt =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-ledger-succinct.borsh");
    let raw_desc =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-ledger-descriptor.bin");
    let journal =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-ledger-journal.bin");
    let descriptor = Descriptor::decode(&mut &raw_desc[..]).expect("fixture V1 descriptor");
    let address = AccountId::new(journal[..32].try_into().expect("fixture address"));
    let genesis = sp_core::H256::from_slice(&journal[66..]);
    let expected = MigrationProofJournal::for_seed_hashed_v1(
        address.clone().into(),
        SeedStatement::LedgerEd25519Bip32,
        &descriptor,
        genesis.into(),
    )
    .to_bytes();
    assert_eq!(&expected, journal);
    let bip39_seed = bittensor_core::keys::bip39_seed_from_mnemonic(MNEMONIC, "").unwrap();
    let path = bittensor_core::keys::ledger_path(0, 0).unwrap();
    let rotating_seed =
        bittensor_core::keys::derive_ledger_hashed_v1_seed(&bip39_seed, &path).unwrap();
    new_test_ext().execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0u32, genesis);
        let call = RuntimeCall::PqKeys(pallet_pq_keys::Call::migrate_with_seed_proof {
            address: address.clone(),
            statement: SeedStatement::LedgerEd25519Bip32,
            descriptor,
            proof: receipt.to_vec().try_into().expect("bounded receipt"),
        });
        // Rejected before EcFrozen is enabled.
        assert!(
            Executive::validate_transaction(
                sp_runtime::transaction_validity::TransactionSource::External,
                UncheckedExtrinsic::new_bare(call.clone()),
                System::parent_hash(),
            )
            .is_err(),
            "emergency seed migration must be rejected before EcFrozen"
        );
        frame_support::assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert!(
            Executive::validate_transaction(
                sp_runtime::transaction_validity::TransactionSource::External,
                UncheckedExtrinsic::new_bare(call.clone()),
                System::parent_hash(),
            )
            .is_err(),
            "stateless accounts must be rejected before unsigned proof verification"
        );
        let _ = Balances::make_free_balance_be(&address, TaoBalance::new(1_000_000_000_000));
        apply_unsigned(call);
        assert!(pallet_pq_keys::MigratedAccounts::<Runtime>::contains_key(
            &address
        ));
        assert_eq!(
            pallet_hashed_accounts::Accounts::<Runtime>::get(&address)
                .expect("migrated rotating record")
                .descriptor,
            descriptor
        );
        assert_eq!(pallet_pq_keys::MigrationsThisBlock::<Runtime>::get(), 1);
        assert_eq!(
            <<Runtime as pallet_pq_keys::Config>::MaxMigrationProofLen as frame_support::traits::Get<u32>>::get() as usize,
            256 * 1024
        );
        // Immediately execute a V1 rotating transfer while EcFrozen == true and HashedAccountsEnabled == false.
        assert!(!pallet_admin_utils::HashedAccountsEnabled::<Runtime>::get());
        let recipient = AccountId::new([0x77; 32]);
        let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: Address::Id(recipient.clone()),
            value: TaoBalance::new(1_000_000_000),
        });
        let xt = rotating_sr25519_tx(&address, &rotating_seed, 0, transfer, 0);
        Executive::apply_extrinsic(xt)
            .expect("migrated Ledger rotating transfer valid")
            .expect("migrated Ledger rotating transfer dispatches");
        assert_eq!(
            Balances::free_balance(&recipient),
            TaoBalance::new(1_000_000_000)
        );
    });
}

#[test]
fn evm_receipt_migrates_through_executive() {
    let receipt =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-evm-succinct.borsh");
    let raw_desc =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-evm-descriptor.bin");
    let journal =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-evm-journal.bin");
    let descriptor = Descriptor::decode(&mut &raw_desc[..]).expect("fixture V1 descriptor");
    let address = H160::from_slice(&journal[..20]);
    let genesis = sp_core::H256::from_slice(&journal[54..]);
    let expected =
        EvmMigrationProofJournal::for_hashed_v1(address, &descriptor, genesis.into()).to_bytes();
    assert_eq!(&expected, journal);
    let bip39_seed = bittensor_core::keys::bip39_seed_from_mnemonic(MNEMONIC, "").unwrap();
    let path = bittensor_core::keys::default_evm_path(0).unwrap();
    let rotating_seed =
        bittensor_core::keys::derive_evm_hashed_v1_seed(&bip39_seed, &path).unwrap();
    new_test_ext().execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0u32, genesis);
        let call = RuntimeCall::PqKeys(pallet_pq_keys::Call::migrate_h160_with_proof {
            address,
            descriptor,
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
            "emergency EVM migration must be rejected before EcFrozen"
        );
        frame_support::assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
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
        let _ = Balances::make_free_balance_be(&mapped, TaoBalance::new(10_000_000_000_000_000));
        apply_unsigned(call);
        assert_eq!(
            pallet_pq_keys::MigratedH160::<Runtime>::get(address),
            Some(mapped.clone())
        );
        assert!(pallet_pq_keys::MigratedAccounts::<Runtime>::contains_key(
            &mapped
        ));
        assert_eq!(
            pallet_hashed_accounts::Accounts::<Runtime>::get(&mapped)
                .expect("migrated H160 rotating record")
                .descriptor,
            descriptor
        );
        assert_eq!(pallet_pq_keys::MigrationsThisBlock::<Runtime>::get(), 1);
        assert_eq!(
            PqKeys::migrate_h160_with_proof(
                RuntimeOrigin::none(),
                address,
                descriptor,
                receipt.to_vec().try_into().expect("bounded receipt"),
            ),
            Err(pallet_pq_keys::Error::<Runtime>::AlreadyBound.into())
        );
        // Immediately drive PqKeys::evm_call with the migrated V1 rotating wallet during freeze.
        assert!(!pallet_admin_utils::HashedAccountsEnabled::<Runtime>::get());
        let target = H160::repeat_byte(0x42);
        let target_account =
            <Runtime as pallet_pq_keys::Config>::h160_binding_account(target).unwrap();
        let evm_call = RuntimeCall::PqKeys(pallet_pq_keys::Call::evm_call {
            source: address,
            target,
            input: vec![],
            value: U256::from(1_000_000_000_000_000_000_u64),
            gas_limit: 100_000,
            max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
            max_priority_fee_per_gas: None,
            access_list: vec![],
        });
        let xt = rotating_sr25519_tx(&mapped, &rotating_seed, 0, evm_call, 0);
        Executive::apply_extrinsic(xt)
            .expect("migrated EVM rotating evm_call valid")
            .expect("migrated EVM rotating evm_call dispatches");
        assert_eq!(
            Balances::free_balance(&target_account),
            TaoBalance::new(1_000_000_000)
        );
    });
}
