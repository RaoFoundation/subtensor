#![allow(clippy::expect_used)]

use crate::{self as pallet_pq_keys};
use frame_support::{derive_impl, traits::ConstU64};
use sp_core::sr25519;
use sp_runtime::{AccountId32, BuildStorage, traits::IdentityLookup};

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
    type BaseCallFilter = frame_support::traits::Everything;
    type Block = frame_system::mocking::MockBlock<Test>;
    type AccountId = AccountId32;
    type AccountData = pallet_balances::AccountData<u64>;
    type Lookup = IdentityLookup<Self::AccountId>;
    type RuntimeCall = RuntimeCall;
}

frame_support::parameter_types! {
    pub const MaxPublicKeyLen: u32 = 1952;
    pub const MaxProofLen: u32 = 262144;
    pub const MaxMigrationsPerBlock: u32 = 4;
}
#[derive_impl(pallet_balances::config_preludes::TestDefaultConfig)]
impl pallet_balances::Config for Test {
    type ExistentialDeposit = ConstU64<1>;
    type AccountStore = System;
}

#[derive_impl(pallet_timestamp::config_preludes::TestDefaultConfig)]
impl pallet_timestamp::Config for Test {}

pub struct FixedGasPrice;
impl pallet_evm::FeeCalculator for FixedGasPrice {
    fn min_gas_price() -> (sp_core::U256, frame_support::weights::Weight) {
        (sp_core::U256::from(1_000_000_000_u64), Default::default())
    }
}

pub struct IdentityConverter;
impl pallet_evm::BalanceConverter for IdentityConverter {
    fn into_evm_balance(value: pallet_evm::SubstrateBalance) -> Option<pallet_evm::EvmBalance> {
        value
            .into_u256()
            .checked_mul(1_000_000_000_u64.into())
            .map(pallet_evm::EvmBalance::new)
    }
    fn into_substrate_balance(
        value: pallet_evm::EvmBalance,
    ) -> Option<pallet_evm::SubstrateBalance> {
        value
            .into_u256()
            .checked_div(1_000_000_000_u64.into())?
            .try_into()
            .ok()
            .map(pallet_evm::SubstrateBalance::new)
    }
}

frame_support::parameter_types! {
    pub MockPrecompiles: () = ();
}
#[derive_impl(pallet_evm::config_preludes::TestDefaultConfig)]
impl pallet_evm::Config for Test {
    type AccountProvider = pallet_evm::NoncePreservingAccountProvider<Self>;
    type BlockHashMapping = pallet_evm::SubstrateBlockHashMapping<Self>;
    type BalanceConverter = IdentityConverter;
    type Currency = Balances;
    type FeeCalculator = FixedGasPrice;
    type Runner = pallet_evm::runner::stack::Runner<Self>;
    type Timestamp = Timestamp;
    type PrecompilesType = ();
    type PrecompilesValue = MockPrecompiles;
}

impl pallet_pq_keys::Config for Test {
    type EvmAddressMapping = pallet_evm::HashedAddressMapping<sp_runtime::traits::BlakeTwo256>;
    // Ordinary unit tests use this verifier under every feature combination.
    // Real-receipt benchmark tests use a production-verifier mock instead.
    type BindGuard = ();
    type RotatingAccountBinder = ();
    type MigrationAccountState = ();
    type MigrationProofVerifier = pallet_pq_keys::MockVerifier;
    type FreezeOrigin = frame_system::EnsureRoot<AccountId32>;
    type MaxPqPublicKeyLen = MaxPublicKeyLen;
    type MaxMigrationProofLen = MaxProofLen;
    type MaxMigrationsPerBlock = MaxMigrationsPerBlock;
    type MigrationLongevity = ConstU64<16>;
    type MigrationPriority = ConstU64<1000>;
    type FrozenEcAllowedCalls = frame_support::traits::Nothing;
    type WeightInfo = ();
}

pub fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .expect("test genesis")
        .into();
    sp_io::TestExternalities::execute_with(&mut ext, || {
        System::set_block_number(1);
        System::parent_hash();
    });
    ext
}

pub fn account(n: u8) -> AccountId32 {
    sr25519::Public::from_raw([n; 32]).into()
}
