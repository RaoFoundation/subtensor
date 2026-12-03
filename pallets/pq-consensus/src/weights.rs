//! Weight interface for `pallet-pq-consensus`.
//!
//! Provisional conservative weights pending CI reference hardware benchmark generation
//! (`scripts/benchmark_all.sh pallet_pq_consensus`).

use core::marker::PhantomData;
use frame_support::{
    traits::Get,
    weights::{Weight, constants::RocksDbWeight},
};

pub trait WeightInfo {
    fn set_pq_aura_authorities(n: u32) -> Weight;
    fn schedule_pq_grandpa_change(n: u32) -> Weight;
    fn set_validator_controller() -> Weight;
    fn advance_grandpa_key_generation() -> Weight;
    fn rotate_controller_consensus_key() -> Weight;
    fn report_pq_grandpa_equivocation() -> Weight;
}

/// Conservative provisional weights bounded by measured Wasm ML-DSA-65 verification (~350 µs)
/// and explicit storage read/write counts until CI reference benchmarks are generated.
pub struct SubstrateWeight<T>(PhantomData<T>);

impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
    fn set_pq_aura_authorities(n: u32) -> Weight {
        let count = u64::from(n);
        Weight::from_parts(25_000_000, 16_384)
            .saturating_add(Weight::from_parts(15_000_000, 2_500).saturating_mul(count))
            .saturating_add(T::DbWeight::get().reads(2u64.saturating_add(count)))
            .saturating_add(T::DbWeight::get().writes(3u64.saturating_add(count)))
    }

    fn schedule_pq_grandpa_change(n: u32) -> Weight {
        let count = u64::from(n);
        Weight::from_parts(30_000_000, 16_384)
            .saturating_add(Weight::from_parts(20_000_000, 3_000).saturating_mul(count))
            .saturating_add(T::DbWeight::get().reads(3u64.saturating_add(count)))
            .saturating_add(T::DbWeight::get().writes(2u64.saturating_add(count)))
    }

    fn set_validator_controller() -> Weight {
        Weight::from_parts(20_000_000, 4_096)
            .saturating_add(T::DbWeight::get().reads(2))
            .saturating_add(T::DbWeight::get().writes(1))
    }

    fn advance_grandpa_key_generation() -> Weight {
        // Includes one Wasm ML-DSA-65 / Falcon Proof-of-Possession verification + Merkle root rebuild.
        Weight::from_parts(450_000_000, 32_768)
            .saturating_add(T::DbWeight::get().reads(104))
            .saturating_add(T::DbWeight::get().writes(4))
    }

    fn rotate_controller_consensus_key() -> Weight {
        Weight::from_parts(450_000_000, 32_768)
            .saturating_add(T::DbWeight::get().reads(105))
            .saturating_add(T::DbWeight::get().writes(6))
    }

    fn report_pq_grandpa_equivocation() -> Weight {
        // Verifies two ML-DSA-65 / Falcon GRANDPA votes in Wasm.
        Weight::from_parts(800_000_000, 16_384)
            .saturating_add(T::DbWeight::get().reads(3))
            .saturating_add(T::DbWeight::get().writes(1))
    }
}

impl WeightInfo for () {
    fn set_pq_aura_authorities(n: u32) -> Weight {
        let count = u64::from(n);
        Weight::from_parts(25_000_000, 16_384)
            .saturating_add(Weight::from_parts(15_000_000, 2_500).saturating_mul(count))
            .saturating_add(RocksDbWeight::get().reads(2u64.saturating_add(count)))
            .saturating_add(RocksDbWeight::get().writes(3u64.saturating_add(count)))
    }

    fn schedule_pq_grandpa_change(n: u32) -> Weight {
        let count = u64::from(n);
        Weight::from_parts(30_000_000, 16_384)
            .saturating_add(Weight::from_parts(20_000_000, 3_000).saturating_mul(count))
            .saturating_add(RocksDbWeight::get().reads(3u64.saturating_add(count)))
            .saturating_add(RocksDbWeight::get().writes(2u64.saturating_add(count)))
    }

    fn set_validator_controller() -> Weight {
        Weight::from_parts(20_000_000, 4_096)
            .saturating_add(RocksDbWeight::get().reads(2))
            .saturating_add(RocksDbWeight::get().writes(1))
    }

    fn advance_grandpa_key_generation() -> Weight {
        Weight::from_parts(450_000_000, 32_768)
            .saturating_add(RocksDbWeight::get().reads(104))
            .saturating_add(RocksDbWeight::get().writes(4))
    }

    fn rotate_controller_consensus_key() -> Weight {
        Weight::from_parts(450_000_000, 32_768)
            .saturating_add(RocksDbWeight::get().reads(105))
            .saturating_add(RocksDbWeight::get().writes(6))
    }

    fn report_pq_grandpa_equivocation() -> Weight {
        Weight::from_parts(800_000_000, 16_384)
            .saturating_add(RocksDbWeight::get().reads(3))
            .saturating_add(RocksDbWeight::get().writes(1))
    }
}
