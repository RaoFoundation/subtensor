#![allow(clippy::expect_used)]

use crate::{self as pallet_pq_keys};
use frame_support::{derive_impl, traits::ConstU64};
use sp_core::sr25519;
use sp_runtime::{AccountId32, BuildStorage, traits::IdentityLookup};

frame_support::construct_runtime!(
    pub enum Test {
        System: frame_system,
        PqKeys: pallet_pq_keys,
    }
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
    type BaseCallFilter = frame_support::traits::Everything;
    type Block = frame_system::mocking::MockBlock<Test>;
    type AccountId = AccountId32;
    type Lookup = IdentityLookup<Self::AccountId>;
    type RuntimeCall = RuntimeCall;
}

frame_support::parameter_types! {
    pub const MaxPublicKeyLen: u32 = 1952;
    pub const MaxProofLen: u32 = 262144;
    pub const MaxMigrationsPerBlock: u32 = 4;
}
impl pallet_pq_keys::Config for Test {
    #[cfg(not(feature = "runtime-benchmarks"))]
    type MigrationProofVerifier = pallet_pq_keys::MockVerifier;
    #[cfg(feature = "runtime-benchmarks")]
    type MigrationProofVerifier = pallet_pq_keys::Risc0Verifier;
    type FreezeOrigin = frame_system::EnsureRoot<AccountId32>;
    type MaxPqPublicKeyLen = MaxPublicKeyLen;
    type MaxMigrationProofLen = MaxProofLen;
    type MaxMigrationsPerBlock = MaxMigrationsPerBlock;
    type MigrationLongevity = ConstU64<16>;
    type MigrationPriority = ConstU64<1000>;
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
