//! Weight definitions for `pallet-pq-consensus`.
//!
//! Provisional conservative weights pending reference CI hardware benchmarking.

#![cfg_attr(rustfmt, rustfmt_skip)]
#![allow(unused_parens)]
#![allow(unused_imports)]
#![allow(missing_docs)]

use core::marker::PhantomData;
use frame_support::{
    traits::Get,
    weights::{constants::RocksDbWeight, Weight},
};

pub trait WeightInfo {
    fn register_consensus_key() -> Weight;
    fn set_validator_controller() -> Weight;
    fn advance_grandpa_key_generation() -> Weight;
    fn rotate_controller_consensus_key() -> Weight;
    fn report_pq_grandpa_equivocation() -> Weight;
}

/// Conservative provisional weights for runtime execution.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
    fn register_consensus_key() -> Weight {
        Weight::from_parts(90_000_000, 4_096)
            .saturating_add(T::DbWeight::get().reads(4))
            .saturating_add(T::DbWeight::get().writes(2))
    }

    fn set_validator_controller() -> Weight {
        Weight::from_parts(25_000_000, 2_048)
            .saturating_add(T::DbWeight::get().reads(4))
            .saturating_add(T::DbWeight::get().writes(1))
    }

    fn advance_grandpa_key_generation() -> Weight {
        Weight::from_parts(450_000_000, 8_192)
            .saturating_add(T::DbWeight::get().reads(6))
            .saturating_add(T::DbWeight::get().writes(4))
    }

    fn rotate_controller_consensus_key() -> Weight {
        Weight::from_parts(480_000_000, 8_192)
            .saturating_add(T::DbWeight::get().reads(7))
            .saturating_add(T::DbWeight::get().writes(6))
    }

    fn report_pq_grandpa_equivocation() -> Weight {
        Weight::from_parts(800_000_000, 12_288)
            .saturating_add(T::DbWeight::get().reads(6))
            .saturating_add(T::DbWeight::get().writes(5))
    }
}

impl WeightInfo for () {
    fn register_consensus_key() -> Weight {
        Weight::from_parts(90_000_000, 4_096)
            .saturating_add(RocksDbWeight::get().reads(4))
            .saturating_add(RocksDbWeight::get().writes(2))
    }

    fn set_validator_controller() -> Weight {
        Weight::from_parts(25_000_000, 2_048)
            .saturating_add(RocksDbWeight::get().reads(4))
            .saturating_add(RocksDbWeight::get().writes(1))
    }

    fn advance_grandpa_key_generation() -> Weight {
        Weight::from_parts(450_000_000, 8_192)
            .saturating_add(RocksDbWeight::get().reads(6))
            .saturating_add(RocksDbWeight::get().writes(4))
    }

    fn rotate_controller_consensus_key() -> Weight {
        Weight::from_parts(480_000_000, 8_192)
            .saturating_add(RocksDbWeight::get().reads(7))
            .saturating_add(RocksDbWeight::get().writes(6))
    }

    fn report_pq_grandpa_equivocation() -> Weight {
        Weight::from_parts(800_000_000, 12_288)
            .saturating_add(RocksDbWeight::get().reads(6))
            .saturating_add(RocksDbWeight::get().writes(5))
    }
}
