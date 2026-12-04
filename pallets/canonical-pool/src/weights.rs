//! Weights for `pallet_canonical_pool`.
//!
//! The `run-benchmarks` workflow measured `benchmarking.rs` on the reference machine: run
//! 47049306653 of 3 December 2026, on an `AMD EPYC 7763`, with 50 steps, 20 repeats and
//! compiled wasm. The workflow replaces each value that counts other storage accesses than
//! the measurement, or that is further from the measurement than the workflow's tolerance,
//! and it keeps the others:
//!
//! - `set_enabled`, `set_fee` and `set_swap_caps` have the measured value. They carry the
//!   comment `Minimum execution time`.
//! - `add_liquidity`, `remove_liquidity`, `swap_tusd_for_tao` and `swap_tao_for_tusd` have
//!   the allowance that was here before the run. Each counts the storage accesses that the
//!   run counted, and its execution time and its proof size are above what the run
//!   measured.
//!
//! Measure again after a change to a call.

#![cfg_attr(rustfmt, rustfmt_skip)]
#![allow(unused_parens)]
#![allow(unused_imports)]
#![allow(missing_docs)]
#![allow(dead_code)]

use frame_support::{traits::Get, weights::{Weight, constants::RocksDbWeight}};
use core::marker::PhantomData;

/// Weight functions needed for `pallet_canonical_pool`.
pub trait WeightInfo {
	fn add_liquidity() -> Weight;
	fn remove_liquidity() -> Weight;
	fn swap_tusd_for_tao() -> Weight;
	fn swap_tao_for_tusd() -> Weight;
	fn set_enabled() -> Weight;
	fn set_fee() -> Weight;
	fn set_swap_caps() -> Weight;
}

/// Weights for `pallet_canonical_pool` using the Substrate node and recommended hardware.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
	/// Storage: `CanonicalPool::{Enabled, ReserveTao, ReserveTusd, TotalShares, Accumulator, Shares}` (r:6 w:5)
	/// Storage: `System::Account` (r:2 w:2)
	/// Storage: `Tusd::Balances` (r:2 w:2)
	fn add_liquidity() -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(T::DbWeight::get().reads(10_u64))
			.saturating_add(T::DbWeight::get().writes(9_u64))
	}
	/// Storage: `CanonicalPool::{Shares, TotalShares, ReserveTao, ReserveTusd, Accumulator}` (r:5 w:5)
	/// Storage: `System::Account` (r:2 w:2)
	/// Storage: `Tusd::Balances` (r:2 w:2)
	fn remove_liquidity() -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(T::DbWeight::get().reads(9_u64))
			.saturating_add(T::DbWeight::get().writes(9_u64))
	}
	/// Storage: `CanonicalPool::{Enabled, TotalShares, ReserveTao, ReserveTusd, Caps, Fee, RecentFlow, Accumulator}` (r:8 w:4)
	/// Storage: `System::Account` (r:2 w:2)
	/// Storage: `Tusd::Balances` (r:2 w:2)
	fn swap_tusd_for_tao() -> Weight {
		Weight::from_parts(300_000_000, 12_000)
			.saturating_add(T::DbWeight::get().reads(12_u64))
			.saturating_add(T::DbWeight::get().writes(8_u64))
	}
	/// Storage: `CanonicalPool::{Enabled, TotalShares, ReserveTao, ReserveTusd, Caps, Fee, RecentFlow, Accumulator}` (r:8 w:4)
	/// Storage: `System::Account` (r:2 w:2)
	/// Storage: `Tusd::Balances` (r:2 w:2)
	fn swap_tao_for_tusd() -> Weight {
		Weight::from_parts(300_000_000, 12_000)
			.saturating_add(T::DbWeight::get().reads(12_u64))
			.saturating_add(T::DbWeight::get().writes(8_u64))
	}
	/// Storage: `CanonicalPool::Enabled` (r:0 w:1)
	/// Proof: `CanonicalPool::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	fn set_enabled() -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `0`
		//  Estimated: `0`
		// Minimum execution time: 5_410_000 picoseconds.
		Weight::from_parts(5_590_000, 0)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `CanonicalPool::Fee` (r:0 w:1)
	/// Proof: `CanonicalPool::Fee` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	fn set_fee() -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `0`
		//  Estimated: `0`
		// Minimum execution time: 5_290_000 picoseconds.
		Weight::from_parts(5_521_000, 0)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `CanonicalPool::Caps` (r:0 w:1)
	/// Proof: `CanonicalPool::Caps` (`max_values`: Some(1), `max_size`: Some(12), added: 507, mode: `MaxEncodedLen`)
	fn set_swap_caps() -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `0`
		//  Estimated: `0`
		// Minimum execution time: 5_531_000 picoseconds.
		Weight::from_parts(5_781_000, 0)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
}

// For backwards compatibility and tests.
impl WeightInfo for () {
	fn add_liquidity() -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(RocksDbWeight::get().reads(10_u64))
			.saturating_add(RocksDbWeight::get().writes(9_u64))
	}
	fn remove_liquidity() -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(RocksDbWeight::get().reads(9_u64))
			.saturating_add(RocksDbWeight::get().writes(9_u64))
	}
	fn swap_tusd_for_tao() -> Weight {
		Weight::from_parts(300_000_000, 12_000)
			.saturating_add(RocksDbWeight::get().reads(12_u64))
			.saturating_add(RocksDbWeight::get().writes(8_u64))
	}
	fn swap_tao_for_tusd() -> Weight {
		Weight::from_parts(300_000_000, 12_000)
			.saturating_add(RocksDbWeight::get().reads(12_u64))
			.saturating_add(RocksDbWeight::get().writes(8_u64))
	}
	/// Storage: `CanonicalPool::Enabled` (r:0 w:1)
	/// Proof: `CanonicalPool::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	fn set_enabled() -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `0`
		//  Estimated: `0`
		// Minimum execution time: 5_410_000 picoseconds.
		Weight::from_parts(5_590_000, 0)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	/// Storage: `CanonicalPool::Fee` (r:0 w:1)
	/// Proof: `CanonicalPool::Fee` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	fn set_fee() -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `0`
		//  Estimated: `0`
		// Minimum execution time: 5_290_000 picoseconds.
		Weight::from_parts(5_521_000, 0)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	/// Storage: `CanonicalPool::Caps` (r:0 w:1)
	/// Proof: `CanonicalPool::Caps` (`max_values`: Some(1), `max_size`: Some(12), added: 507, mode: `MaxEncodedLen`)
	fn set_swap_caps() -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `0`
		//  Estimated: `0`
		// Minimum execution time: 5_531_000 picoseconds.
		Weight::from_parts(5_781_000, 0)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
}
