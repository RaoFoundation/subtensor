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
    weights::{constants::RocksDbWeight, RuntimeDbWeight, Weight},
};

pub trait WeightInfo {
    fn set_validator_controller() -> Weight;
    fn advance_grandpa_key_generation() -> Weight;
    fn rotate_controller_consensus_key() -> Weight;
    fn report_pq_grandpa_equivocation() -> Weight;
}

// Worst-case `on_finalize` GRANDPA handoff budget for up to 32 authorities:
// reads PendingGrandpaEnactment + Grandpa::Authorities + 32 GrandpaRecords / HashedAccounts (66 reads),
// writes 2 GrandpaRecords + UnifiedGrandpaActive + GrandpaPkMerkleRoot + 32 historical entries,
// and clears up to 32 expired historical + 32 expired equivocation entries (100 writes/deletes).
fn grandpa_handoff_weight(db_weight: RuntimeDbWeight) -> Weight {
    Weight::from_parts(250_000_000, 16_384).saturating_add(db_weight.reads_writes(66, 100))
}

/// Conservative provisional weights for runtime execution.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
    fn set_validator_controller() -> Weight {
        Weight::from_parts(25_000_000, 2_048)
            .saturating_add(T::DbWeight::get().reads(4))
            .saturating_add(T::DbWeight::get().writes(1))
    }

    fn advance_grandpa_key_generation() -> Weight {
        Weight::from_parts(850_000_000, 12_288)
            .saturating_add(T::DbWeight::get().reads(8))
            .saturating_add(T::DbWeight::get().writes(4))
            .saturating_add(grandpa_handoff_weight(T::DbWeight::get()))
    }

    fn rotate_controller_consensus_key() -> Weight {
        Weight::from_parts(480_000_000, 8_192)
            .saturating_add(T::DbWeight::get().reads(7))
            .saturating_add(T::DbWeight::get().writes(6))
            .saturating_add(grandpa_handoff_weight(T::DbWeight::get()))
    }

    fn report_pq_grandpa_equivocation() -> Weight {
        Weight::from_parts(800_000_000, 12_288)
            .saturating_add(T::DbWeight::get().reads(8))
            .saturating_add(T::DbWeight::get().writes(5))
            .saturating_add(grandpa_handoff_weight(T::DbWeight::get()))
    }
}

impl WeightInfo for () {
    fn set_validator_controller() -> Weight {
        Weight::from_parts(25_000_000, 2_048)
            .saturating_add(RocksDbWeight::get().reads(4))
            .saturating_add(RocksDbWeight::get().writes(1))
    }

    fn advance_grandpa_key_generation() -> Weight {
        Weight::from_parts(850_000_000, 12_288)
            .saturating_add(RocksDbWeight::get().reads(8))
            .saturating_add(RocksDbWeight::get().writes(4))
            .saturating_add(grandpa_handoff_weight(RocksDbWeight::get()))
    }

    fn rotate_controller_consensus_key() -> Weight {
        Weight::from_parts(480_000_000, 8_192)
            .saturating_add(RocksDbWeight::get().reads(7))
            .saturating_add(RocksDbWeight::get().writes(6))
            .saturating_add(grandpa_handoff_weight(RocksDbWeight::get()))
    }

    fn report_pq_grandpa_equivocation() -> Weight {
        Weight::from_parts(800_000_000, 12_288)
            .saturating_add(RocksDbWeight::get().reads(8))
            .saturating_add(RocksDbWeight::get().writes(5))
            .saturating_add(grandpa_handoff_weight(RocksDbWeight::get()))
    }
}
