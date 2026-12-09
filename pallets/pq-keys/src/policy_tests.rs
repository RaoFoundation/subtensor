#![allow(clippy::unwrap_used)]

use crate::{self as pallet_pq_keys, *};
use frame_support::{
    BoundedVec, assert_noop, assert_ok, derive_impl, ensure,
    traits::{ConstU32, ConstU64},
};
use sp_runtime::{
    AccountId32, BuildStorage, DispatchResult,
    traits::{IdentityLookup, ValidateUnsigned},
    transaction_validity::TransactionSource,
};

frame_support::construct_runtime!(
    pub enum Test {
        System: frame_system,
        Balances: pallet_balances,
        Timestamp: pallet_timestamp,
        EVM: pallet_evm,
        PqKeys: pallet_pq_keys,
    }
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
    type Block = frame_system::mocking::MockBlock<Test>;
    type AccountId = AccountId32;
    type AccountData = pallet_balances::AccountData<u64>;
    type Lookup = IdentityLookup<Self::AccountId>;
    type RuntimeCall = RuntimeCall;
}

#[derive_impl(pallet_balances::config_preludes::TestDefaultConfig)]
impl pallet_balances::Config for Test {
    type ExistentialDeposit = ConstU64<1>;
    type AccountStore = System;
}

#[derive_impl(pallet_timestamp::config_preludes::TestDefaultConfig)]
impl pallet_timestamp::Config for Test {}

#[derive_impl(pallet_evm::config_preludes::TestDefaultConfig)]
impl pallet_evm::Config for Test {
    type AccountProvider = pallet_evm::NoncePreservingAccountProvider<Self>;
    type BlockHashMapping = pallet_evm::SubstrateBlockHashMapping<Self>;
    type BalanceConverter = crate::mock::IdentityConverter;
    type Currency = Balances;
    type FeeCalculator = crate::mock::FixedGasPrice;
    type Runner = pallet_evm::runner::stack::Runner<Self>;
    type Timestamp = Timestamp;
    type PrecompilesType = ();
    type PrecompilesValue = crate::mock::MockPrecompiles;
}

frame_support::parameter_types! {
    pub const MaxMigrationsPerBlock: u32 = 1;
}

fn first_byte(account: &AccountId32) -> u8 {
    let bytes: &[u8; 32] = account.as_ref();
    bytes[0]
}

pub struct Guard;
impl BindGuard for Guard {
    fn ensure_can_bind(account: &AccountId32) -> DispatchResult {
        ensure!(first_byte(account) != 9, Error::<Test>::BindingNotAllowed);
        Ok(())
    }

    fn ensure_ec_bind(account: &AccountId32) -> DispatchResult {
        Self::ensure_can_bind(account)?;
        ensure!(first_byte(account) != 8, Error::<Test>::BindingNotAllowed);
        Ok(())
    }
}

pub struct AccountState;
impl MigrationAccountState for AccountState {
    fn has_state(account: &AccountId32) -> bool {
        first_byte(account) != 7
    }
}

pub struct CountingVerifier;
impl MigrationProofVerifier for CountingVerifier {
    fn valid_proof_shape(proof: &[u8]) -> bool {
        proof == b"valid"
    }

    fn verify(_: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        PROOF_CALLS.with(|calls| calls.set(calls.get().saturating_add(1)));
        proof == b"valid"
    }

    fn verify_statement(_: MigrationProofStatement, _: &[u8], proof: &[u8]) -> bool {
        PROOF_CALLS.with(|calls| calls.set(calls.get().saturating_add(1)));
        proof == b"valid"
    }
}

thread_local! {
    static PROOF_CALLS: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}

impl Config for Test {
    type EvmAddressMapping = pallet_evm::HashedAddressMapping<sp_runtime::traits::BlakeTwo256>;
    type BindGuard = Guard;
    type RotatingAccountBinder = ();
    type MigrationAccountState = AccountState;
    type MigrationProofVerifier = CountingVerifier;
    type FreezeOrigin = frame_system::EnsureRoot<AccountId32>;
    type MaxPqPublicKeyLen = ConstU32<{ ML_DSA_65_PUBLIC_KEY_LEN as u32 }>;
    type MaxMigrationProofLen = ConstU32<256>;
    type MaxMigrationsPerBlock = MaxMigrationsPerBlock;
    type MigrationLongevity = ConstU64<16>;
    type MigrationPriority = ConstU64<1000>;
    type FrozenEcAllowedCalls = frame_support::traits::Nothing;
    type WeightInfo = ();
}

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap()
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn account(byte: u8) -> AccountId32 {
    AccountId32::new([byte; 32])
}

fn public(seed: [u8; 32]) -> BoundedVec<u8, ConstU32<{ ML_DSA_65_PUBLIC_KEY_LEN as u32 }>> {
    ml_dsa_65_public_from_seed(&seed)
        .to_vec()
        .try_into()
        .unwrap()
}

fn descriptor(byte: u8) -> subtensor_hashed::Descriptor {
    subtensor_hashed::Descriptor {
        version: subtensor_hashed::VERSION,
        scheme: subtensor_hashed::Scheme::Sr25519,
        initial_commitment: [byte; 32],
    }
}

fn migration(byte: u8) -> Call<Test> {
    Call::migrate_with_proof {
        address: account(byte),
        descriptor: descriptor(byte),
        proof: b"valid".to_vec().try_into().unwrap(),
    }
}

// PROTECTED_REGRESSION: proof migrations require account state without importing EC-only preconditions; changes require explicit human approval.
#[test]
fn proof_migrations_bypass_classical_binding_preconditions_only() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        assert_noop!(
            PqKeys::migrate_with_proof(
                RuntimeOrigin::none(),
                account(7),
                descriptor(7),
                b"valid".to_vec().try_into().unwrap(),
            ),
            Error::<Test>::AccountStateRequired
        );
        assert_ok!(PqKeys::migrate_with_proof(
            RuntimeOrigin::none(),
            account(8),
            descriptor(8),
            b"valid".to_vec().try_into().unwrap(),
        ));
        System::set_block_number(2);
        assert_noop!(
            PqKeys::migrate_with_proof(
                RuntimeOrigin::none(),
                account(9),
                descriptor(9),
                b"valid".to_vec().try_into().unwrap(),
            ),
            Error::<Test>::BindingNotAllowed
        );
    });
}

// PROTECTED_REGRESSION: inexpensive pre-dispatch retains full proof verification in pool validation and dispatch; changes require explicit human approval.
#[test]
fn pre_dispatch_repeats_only_inexpensive_checks() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        let call = migration(1);
        assert_ok!(PqKeys::validate_unsigned(
            TransactionSource::External,
            &call
        ));
        assert_eq!(PROOF_CALLS.with(|calls| calls.get()), 1);
        assert_ok!(PqKeys::pre_dispatch(&call));
        assert_eq!(PROOF_CALLS.with(|calls| calls.get()), 1);
        assert_ok!(PqKeys::migrate_with_proof(
            RuntimeOrigin::none(),
            account(1),
            descriptor(1),
            b"valid".to_vec().try_into().unwrap(),
        ));
        assert_eq!(PROOF_CALLS.with(|calls| calls.get()), 2);
        let mut malformed = migration(2);
        let Call::migrate_with_proof { proof, .. } = &mut malformed else {
            unreachable!()
        };
        *proof = vec![2; 16].try_into().unwrap();
        assert!(PqKeys::pre_dispatch(&malformed).is_err());
        assert_eq!(PROOF_CALLS.with(|calls| calls.get()), 2);
    });
}

// PROTECTED_REGRESSION: permanent key bindings are reusable only for the exact requested key; changes require explicit human approval.
#[test]
fn only_identical_bindings_are_idempotent() {
    new_test_ext().execute_with(|| {
        let first = account(1);
        let commitment = key_commitment(KeyAlg::P384Rolling, &[4; 49]);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(first.clone()),
            commitment,
        ));
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(first.clone()),
            commitment,
        ));
        assert_noop!(
            PqKeys::bind_with_commitment(
                RuntimeOrigin::signed(first.clone()),
                key_commitment(KeyAlg::P384Rolling, &[5; 49]),
            ),
            Error::<Test>::AlreadyBound
        );

        let second = account(2);
        let public = public([2; 32]);
        let signature = BoundedVec::try_from(vec![0; ML_DSA_65_SIGNATURE_LEN as usize]).unwrap();
        PqKeyOf::<Test>::insert(
            &second,
            BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: public.clone(),
            },
        );
        assert_ok!(PqKeys::bind_with_ec_signature(
            RuntimeOrigin::signed(second.clone()),
            PqScheme::MlDsa65,
            public,
            signature.clone(),
        ));
        assert_noop!(
            PqKeys::bind_with_ec_signature(
                RuntimeOrigin::signed(second),
                PqScheme::MlDsa65,
                self::public([3; 32]),
                signature,
            ),
            Error::<Test>::AlreadyBound
        );
    });
}

#[test]
fn stale_migration_count_does_not_apply_to_a_later_block() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        MigrationsThisBlock::<Test>::put(u32::MAX);
        MigrationsBlockNumber::<Test>::kill();
        assert_ok!(PqKeys::validate_unsigned(
            TransactionSource::External,
            &migration(1)
        ));
        assert_ok!(PqKeys::migrate_with_proof(
            RuntimeOrigin::none(),
            account(1),
            descriptor(1),
            b"valid".to_vec().try_into().unwrap(),
        ));
        assert_eq!(MigrationsThisBlock::<Test>::get(), 1);
        assert_eq!(MigrationsBlockNumber::<Test>::get(), 1);
        assert!(PqKeys::validate_unsigned(TransactionSource::External, &migration(2)).is_err());
    });
}
