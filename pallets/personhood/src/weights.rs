//! Weights for `pallet_personhood`.
//!
//! Until reference hardware benchmarks regenerate this file, each call aliases
//! the CI-measured `pallet_crowdloan::weights::SubstrateWeight::withdraw`
//! envelope (4 reads, 4 writes, 61.22 us), which conservatively covers the
//! 3-read / 3-write hold-and-map path (`Attestations`, `System::Account`,
//! `Balances::Holds`).

#![cfg_attr(rustfmt, rustfmt_skip)]
#![allow(unused_parens)]
#![allow(unused_imports)]
#![allow(missing_docs)]

use core::marker::PhantomData;
use frame_support::{
    traits::Get,
    weights::{Weight, constants::RocksDbWeight},
};

/// Weight functions needed for `pallet_personhood`.
pub trait WeightInfo {
    fn attest() -> Weight;
    fn revoke() -> Weight;
    fn unlink() -> Weight;
}

/// Weights for `pallet_personhood` using Substrate's `DbWeight`.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
    /// Aliases CI-measured `pallet_crowdloan::withdraw` (4R/4W) until reference benchmarks run.
    fn attest() -> Weight {
        Weight::from_parts(61_220_000, 6148)
            .saturating_add(T::DbWeight::get().reads(4_u64))
            .saturating_add(T::DbWeight::get().writes(4_u64))
    }

    /// Aliases CI-measured `pallet_crowdloan::withdraw` (4R/4W) until reference benchmarks run.
    fn revoke() -> Weight {
        Weight::from_parts(61_220_000, 6148)
            .saturating_add(T::DbWeight::get().reads(4_u64))
            .saturating_add(T::DbWeight::get().writes(4_u64))
    }

    /// Aliases CI-measured `pallet_crowdloan::withdraw` (4R/4W) until reference benchmarks run.
    fn unlink() -> Weight {
        Weight::from_parts(61_220_000, 6148)
            .saturating_add(T::DbWeight::get().reads(4_u64))
            .saturating_add(T::DbWeight::get().writes(4_u64))
    }
}

impl WeightInfo for () {
    fn attest() -> Weight {
        Weight::from_parts(61_220_000, 6148)
            .saturating_add(RocksDbWeight::get().reads(4_u64))
            .saturating_add(RocksDbWeight::get().writes(4_u64))
    }

    fn revoke() -> Weight {
        Weight::from_parts(61_220_000, 6148)
            .saturating_add(RocksDbWeight::get().reads(4_u64))
            .saturating_add(RocksDbWeight::get().writes(4_u64))
    }

    fn unlink() -> Weight {
        Weight::from_parts(61_220_000, 6148)
            .saturating_add(RocksDbWeight::get().reads(4_u64))
            .saturating_add(RocksDbWeight::get().writes(4_u64))
    }
}
