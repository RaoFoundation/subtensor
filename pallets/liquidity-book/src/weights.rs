//! Weights for `pallet_liquidity_book`.
//!
//! Not measured yet on the reference machine: each value is an allowance above what the
//! canonical pool's measured calls took, for the storage accesses that the comment of each
//! function counts, linear in the bins that a call touches. Measure with `benchmarking.rs`
//! on the reference machine before mainnet.

#![cfg_attr(rustfmt, rustfmt_skip)]
#![allow(unused_parens)]
#![allow(unused_imports)]
#![allow(missing_docs)]
#![allow(dead_code)]

use frame_support::{traits::Get, weights::{Weight, constants::RocksDbWeight}};
use core::marker::PhantomData;

/// Weight functions needed for `pallet_liquidity_book`.
pub trait WeightInfo {
	fn add_liquidity(n: u32) -> Weight;
	fn remove_liquidity(n: u32) -> Weight;
	fn swap_tusd_for_tao(n: u32) -> Weight;
	fn swap_tao_for_tusd(n: u32) -> Weight;
	fn set_enabled() -> Weight;
	fn set_fee_parameters() -> Weight;
	fn set_swap_caps() -> Weight;
}

/// Weights for `pallet_liquidity_book` using the Substrate node and recommended hardware.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
	/// Per bin: `Bins`, `BinIds`, `Positions` (r:3 w:3); the pool: `Enabled`, `ActiveId`, `Accumulator`, `ReserveTao`, `ReserveTusd` (r:5 w:4); TAO and tUSD balances (r:4 w:4)
	fn add_liquidity(n: u32) -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(Weight::from_parts(40_000_000, 2_000).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(9_u64))
			.saturating_add(T::DbWeight::get().reads((3_u64).saturating_mul(n.into())))
			.saturating_add(T::DbWeight::get().writes(8_u64))
			.saturating_add(T::DbWeight::get().writes((3_u64).saturating_mul(n.into())))
	}
	/// Per bin: `Positions`, `Bins`, `BinIds` (r:3 w:3); the pool: `Accumulator`, `ReserveTao`, `ReserveTusd`, `ActiveId` (r:4 w:4); TAO and tUSD balances (r:4 w:4)
	fn remove_liquidity(n: u32) -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(Weight::from_parts(40_000_000, 2_000).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(8_u64))
			.saturating_add(T::DbWeight::get().reads((3_u64).saturating_mul(n.into())))
			.saturating_add(T::DbWeight::get().writes(8_u64))
			.saturating_add(T::DbWeight::get().writes((3_u64).saturating_mul(n.into())))
	}
	/// Per bin crossed: `Bins` (r:1 w:1); the pool: `Enabled`, `OracleGuard`, `ReserveTao`, `ReserveTusd`, `Caps`, `Fees`, `Volatility`, `BinIds`, `ActiveId`, `RecentFlow`, `Accumulator` (r:11 w:6); TAO and tUSD balances (r:4 w:4)
	fn swap_tusd_for_tao(n: u32) -> Weight {
		Weight::from_parts(300_000_000, 16_000)
			.saturating_add(Weight::from_parts(30_000_000, 1_000).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(15_u64))
			.saturating_add(T::DbWeight::get().reads((1_u64).saturating_mul(n.into())))
			.saturating_add(T::DbWeight::get().writes(10_u64))
			.saturating_add(T::DbWeight::get().writes((1_u64).saturating_mul(n.into())))
	}
	/// As `swap_tusd_for_tao`
	fn swap_tao_for_tusd(n: u32) -> Weight {
		Weight::from_parts(300_000_000, 16_000)
			.saturating_add(Weight::from_parts(30_000_000, 1_000).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(15_u64))
			.saturating_add(T::DbWeight::get().reads((1_u64).saturating_mul(n.into())))
			.saturating_add(T::DbWeight::get().writes(10_u64))
			.saturating_add(T::DbWeight::get().writes((1_u64).saturating_mul(n.into())))
	}
	fn set_enabled() -> Weight {
		Weight::from_parts(6_000_000, 0)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	fn set_fee_parameters() -> Weight {
		Weight::from_parts(6_000_000, 0)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	fn set_swap_caps() -> Weight {
		Weight::from_parts(6_000_000, 0)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
}

// For backwards compatibility and tests.
impl WeightInfo for () {
	/// Per bin: `Bins`, `BinIds`, `Positions` (r:3 w:3); the pool: `Enabled`, `ActiveId`, `Accumulator`, `ReserveTao`, `ReserveTusd` (r:5 w:4); TAO and tUSD balances (r:4 w:4)
	fn add_liquidity(n: u32) -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(Weight::from_parts(40_000_000, 2_000).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(9_u64))
			.saturating_add(RocksDbWeight::get().reads((3_u64).saturating_mul(n.into())))
			.saturating_add(RocksDbWeight::get().writes(8_u64))
			.saturating_add(RocksDbWeight::get().writes((3_u64).saturating_mul(n.into())))
	}
	/// Per bin: `Positions`, `Bins`, `BinIds` (r:3 w:3); the pool: `Accumulator`, `ReserveTao`, `ReserveTusd`, `ActiveId` (r:4 w:4); TAO and tUSD balances (r:4 w:4)
	fn remove_liquidity(n: u32) -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(Weight::from_parts(40_000_000, 2_000).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(8_u64))
			.saturating_add(RocksDbWeight::get().reads((3_u64).saturating_mul(n.into())))
			.saturating_add(RocksDbWeight::get().writes(8_u64))
			.saturating_add(RocksDbWeight::get().writes((3_u64).saturating_mul(n.into())))
	}
	/// Per bin crossed: `Bins` (r:1 w:1); the pool: `Enabled`, `OracleGuard`, `ReserveTao`, `ReserveTusd`, `Caps`, `Fees`, `Volatility`, `BinIds`, `ActiveId`, `RecentFlow`, `Accumulator` (r:11 w:6); TAO and tUSD balances (r:4 w:4)
	fn swap_tusd_for_tao(n: u32) -> Weight {
		Weight::from_parts(300_000_000, 16_000)
			.saturating_add(Weight::from_parts(30_000_000, 1_000).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(15_u64))
			.saturating_add(RocksDbWeight::get().reads((1_u64).saturating_mul(n.into())))
			.saturating_add(RocksDbWeight::get().writes(10_u64))
			.saturating_add(RocksDbWeight::get().writes((1_u64).saturating_mul(n.into())))
	}
	/// As `swap_tusd_for_tao`
	fn swap_tao_for_tusd(n: u32) -> Weight {
		Weight::from_parts(300_000_000, 16_000)
			.saturating_add(Weight::from_parts(30_000_000, 1_000).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(15_u64))
			.saturating_add(RocksDbWeight::get().reads((1_u64).saturating_mul(n.into())))
			.saturating_add(RocksDbWeight::get().writes(10_u64))
			.saturating_add(RocksDbWeight::get().writes((1_u64).saturating_mul(n.into())))
	}
	fn set_enabled() -> Weight {
		Weight::from_parts(6_000_000, 0)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn set_fee_parameters() -> Weight {
		Weight::from_parts(6_000_000, 0)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn set_swap_caps() -> Weight {
		Weight::from_parts(6_000_000, 0)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
}
