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
	fn add_liquidity(n: u32, ) -> Weight;
	fn remove_liquidity(n: u32, ) -> Weight;
	fn swap_tusd_for_tao(n: u32, ) -> Weight;
	fn swap_tao_for_tusd(n: u32, ) -> Weight;
	fn set_enabled() -> Weight;
	fn set_fee_parameters() -> Weight;
	fn set_swap_caps() -> Weight;
}

/// Weights for `pallet_liquidity_book` using the Substrate node and recommended hardware.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
	/// Storage: `LiquidityBook::Enabled` (r:1 w:0)
	/// Proof: `LiquidityBook::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ActiveId` (r:1 w:0)
	/// Proof: `LiquidityBook::ActiveId` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Accumulator` (r:1 w:1)
	/// Proof: `LiquidityBook::Accumulator` (`max_values`: Some(1), `max_size`: Some(60), added: 555, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::CapReserves` (r:1 w:1)
	/// Proof: `LiquidityBook::CapReserves` (`max_values`: Some(1), `max_size`: Some(20), added: 515, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Bins` (r:128 w:64)
	/// Proof: `LiquidityBook::Bins` (`max_values`: None, `max_size`: Some(44), added: 2519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Positions` (r:64 w:64)
	/// Proof: `LiquidityBook::Positions` (`max_values`: None, `max_size`: Some(76), added: 2551, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTao` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTao` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTusd` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTusd` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `System::Account` (r:2 w:2)
	/// Proof: `System::Account` (`max_values`: None, `max_size`: Some(104), added: 2579, mode: `MaxEncodedLen`)
	/// The range of component `n` is `[1, 64]`.
	fn add_liquidity(n: u32, ) -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `12052`
		//  Estimated: `323422 + n * (2551 ±0)`
		// Minimum execution time: 495_031_000 picoseconds.
		Weight::from_parts(504_227_760, 323422)
			// Standard Error: 40_006
			.saturating_add(Weight::from_parts(14_955_297, 0).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(137_u64))
			.saturating_add(T::DbWeight::get().reads((1_u64).saturating_mul(n.into())))
			.saturating_add(T::DbWeight::get().writes(6_u64))
			.saturating_add(T::DbWeight::get().writes((2_u64).saturating_mul(n.into())))
			.saturating_add(Weight::from_parts(0, 2551).saturating_mul(n.into()))
	}
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Accumulator` (r:1 w:1)
	/// Proof: `LiquidityBook::Accumulator` (`max_values`: Some(1), `max_size`: Some(60), added: 555, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ActiveId` (r:1 w:0)
	/// Proof: `LiquidityBook::ActiveId` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Positions` (r:64 w:64)
	/// Proof: `LiquidityBook::Positions` (`max_values`: None, `max_size`: Some(76), added: 2551, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Bins` (r:64 w:64)
	/// Proof: `LiquidityBook::Bins` (`max_values`: None, `max_size`: Some(44), added: 2519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTao` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTao` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTusd` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTusd` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `System::Account` (r:2 w:2)
	/// Proof: `System::Account` (`max_values`: None, `max_size`: Some(104), added: 2579, mode: `MaxEncodedLen`)
	/// The range of component `n` is `[1, 64]`.
	fn remove_liquidity(n: u32, ) -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `452 + n * (150 ±0)`
		//  Estimated: `6148 + n * (2551 ±0)`
		// Minimum execution time: 67_450_000 picoseconds.
		Weight::from_parts(51_499_554, 6148)
			// Standard Error: 26_019
			.saturating_add(Weight::from_parts(16_011_401, 0).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(7_u64))
			.saturating_add(T::DbWeight::get().reads((2_u64).saturating_mul(n.into())))
			.saturating_add(T::DbWeight::get().writes(5_u64))
			.saturating_add(T::DbWeight::get().writes((2_u64).saturating_mul(n.into())))
			.saturating_add(Weight::from_parts(0, 2551).saturating_mul(n.into()))
	}
	/// Storage: `LiquidityBook::Enabled` (r:1 w:0)
	/// Proof: `LiquidityBook::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::OracleGuard` (r:1 w:0)
	/// Proof: `LiquidityBook::OracleGuard` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ActiveId` (r:1 w:1)
	/// Proof: `LiquidityBook::ActiveId` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Bins` (r:129 w:63)
	/// Proof: `LiquidityBook::Bins` (`max_values`: None, `max_size`: Some(44), added: 2519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::CapReserves` (r:1 w:0)
	/// Proof: `LiquidityBook::CapReserves` (`max_values`: Some(1), `max_size`: Some(20), added: 515, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Caps` (r:1 w:0)
	/// Proof: `LiquidityBook::Caps` (`max_values`: Some(1), `max_size`: Some(12), added: 507, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Fees` (r:1 w:0)
	/// Proof: `LiquidityBook::Fees` (`max_values`: Some(1), `max_size`: Some(24), added: 519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Volatility` (r:1 w:1)
	/// Proof: `LiquidityBook::Volatility` (`max_values`: Some(1), `max_size`: Some(16), added: 511, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::RecentFlow` (r:1 w:1)
	/// Proof: `LiquidityBook::RecentFlow` (`max_values`: Some(1), `max_size`: Some(48), added: 543, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Accumulator` (r:1 w:1)
	/// Proof: `LiquidityBook::Accumulator` (`max_values`: Some(1), `max_size`: Some(60), added: 555, mode: `MaxEncodedLen`)
	/// Storage: `Tusd::Balances` (r:2 w:2)
	/// Proof: `Tusd::Balances` (`max_values`: None, `max_size`: Some(56), added: 2531, mode: `MaxEncodedLen`)
	/// Storage: `System::Account` (r:2 w:2)
	/// Proof: `System::Account` (`max_values`: None, `max_size`: Some(104), added: 2579, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTao` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTao` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTusd` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTusd` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// The range of component `n` is `[1, 64]`.
	fn swap_tusd_for_tao(n: u32, ) -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `11866`
		//  Estimated: `325941`
		// Minimum execution time: 532_025_000 picoseconds.
		Weight::from_parts(551_411_905, 325941)
			// Standard Error: 27_422
			.saturating_add(Weight::from_parts(4_012_045, 0).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(145_u64))
			.saturating_add(T::DbWeight::get().writes(9_u64))
			.saturating_add(T::DbWeight::get().writes((1_u64).saturating_mul(n.into())))
	}
	/// Storage: `LiquidityBook::Enabled` (r:1 w:0)
	/// Proof: `LiquidityBook::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::OracleGuard` (r:1 w:0)
	/// Proof: `LiquidityBook::OracleGuard` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ActiveId` (r:1 w:1)
	/// Proof: `LiquidityBook::ActiveId` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Bins` (r:129 w:31)
	/// Proof: `LiquidityBook::Bins` (`max_values`: None, `max_size`: Some(44), added: 2519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::CapReserves` (r:1 w:0)
	/// Proof: `LiquidityBook::CapReserves` (`max_values`: Some(1), `max_size`: Some(20), added: 515, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Caps` (r:1 w:0)
	/// Proof: `LiquidityBook::Caps` (`max_values`: Some(1), `max_size`: Some(12), added: 507, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Fees` (r:1 w:0)
	/// Proof: `LiquidityBook::Fees` (`max_values`: Some(1), `max_size`: Some(24), added: 519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Volatility` (r:1 w:1)
	/// Proof: `LiquidityBook::Volatility` (`max_values`: Some(1), `max_size`: Some(16), added: 511, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::RecentFlow` (r:1 w:1)
	/// Proof: `LiquidityBook::RecentFlow` (`max_values`: Some(1), `max_size`: Some(48), added: 543, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Accumulator` (r:1 w:1)
	/// Proof: `LiquidityBook::Accumulator` (`max_values`: Some(1), `max_size`: Some(60), added: 555, mode: `MaxEncodedLen`)
	/// Storage: `System::Account` (r:2 w:2)
	/// Proof: `System::Account` (`max_values`: None, `max_size`: Some(104), added: 2579, mode: `MaxEncodedLen`)
	/// Storage: `Tusd::Balances` (r:2 w:2)
	/// Proof: `Tusd::Balances` (`max_values`: None, `max_size`: Some(56), added: 2531, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTao` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTao` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTusd` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTusd` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// The range of component `n` is `[1, 64]`.
	fn swap_tao_for_tusd(n: u32, ) -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `11823`
		//  Estimated: `325941`
		// Minimum execution time: 535_130_000 picoseconds.
		Weight::from_parts(551_536_279, 325941)
			// Standard Error: 20_510
			.saturating_add(Weight::from_parts(2_112_564, 0).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(145_u64))
			.saturating_add(T::DbWeight::get().writes(11_u64))
	}
	/// Storage: `LiquidityBook::Enabled` (r:1 w:1)
	/// Proof: `LiquidityBook::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	fn set_enabled() -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `6`
		//  Estimated: `5583`
		// Minimum execution time: 5_358_000 picoseconds.
		Weight::from_parts(5_678_000, 5583)
			.saturating_add(T::DbWeight::get().reads(2_u64))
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
	/// Storage: `LiquidityBook::Enabled` (r:1 w:0)
	/// Proof: `LiquidityBook::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ActiveId` (r:1 w:0)
	/// Proof: `LiquidityBook::ActiveId` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Accumulator` (r:1 w:1)
	/// Proof: `LiquidityBook::Accumulator` (`max_values`: Some(1), `max_size`: Some(60), added: 555, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::CapReserves` (r:1 w:1)
	/// Proof: `LiquidityBook::CapReserves` (`max_values`: Some(1), `max_size`: Some(20), added: 515, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Bins` (r:128 w:64)
	/// Proof: `LiquidityBook::Bins` (`max_values`: None, `max_size`: Some(44), added: 2519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Positions` (r:64 w:64)
	/// Proof: `LiquidityBook::Positions` (`max_values`: None, `max_size`: Some(76), added: 2551, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTao` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTao` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTusd` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTusd` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `System::Account` (r:2 w:2)
	/// Proof: `System::Account` (`max_values`: None, `max_size`: Some(104), added: 2579, mode: `MaxEncodedLen`)
	/// The range of component `n` is `[1, 64]`.
	fn add_liquidity(n: u32, ) -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `12052`
		//  Estimated: `323422 + n * (2551 ±0)`
		// Minimum execution time: 495_031_000 picoseconds.
		Weight::from_parts(504_227_760, 323422)
			// Standard Error: 40_006
			.saturating_add(Weight::from_parts(14_955_297, 0).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(137_u64))
			.saturating_add(RocksDbWeight::get().reads((1_u64).saturating_mul(n.into())))
			.saturating_add(RocksDbWeight::get().writes(6_u64))
			.saturating_add(RocksDbWeight::get().writes((2_u64).saturating_mul(n.into())))
			.saturating_add(Weight::from_parts(0, 2551).saturating_mul(n.into()))
	}
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Accumulator` (r:1 w:1)
	/// Proof: `LiquidityBook::Accumulator` (`max_values`: Some(1), `max_size`: Some(60), added: 555, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ActiveId` (r:1 w:0)
	/// Proof: `LiquidityBook::ActiveId` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Positions` (r:64 w:64)
	/// Proof: `LiquidityBook::Positions` (`max_values`: None, `max_size`: Some(76), added: 2551, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Bins` (r:64 w:64)
	/// Proof: `LiquidityBook::Bins` (`max_values`: None, `max_size`: Some(44), added: 2519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTao` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTao` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTusd` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTusd` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `System::Account` (r:2 w:2)
	/// Proof: `System::Account` (`max_values`: None, `max_size`: Some(104), added: 2579, mode: `MaxEncodedLen`)
	/// The range of component `n` is `[1, 64]`.
	fn remove_liquidity(n: u32, ) -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `452 + n * (150 ±0)`
		//  Estimated: `6148 + n * (2551 ±0)`
		// Minimum execution time: 67_450_000 picoseconds.
		Weight::from_parts(51_499_554, 6148)
			// Standard Error: 26_019
			.saturating_add(Weight::from_parts(16_011_401, 0).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(7_u64))
			.saturating_add(RocksDbWeight::get().reads((2_u64).saturating_mul(n.into())))
			.saturating_add(RocksDbWeight::get().writes(5_u64))
			.saturating_add(RocksDbWeight::get().writes((2_u64).saturating_mul(n.into())))
			.saturating_add(Weight::from_parts(0, 2551).saturating_mul(n.into()))
	}
	/// Storage: `LiquidityBook::Enabled` (r:1 w:0)
	/// Proof: `LiquidityBook::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::OracleGuard` (r:1 w:0)
	/// Proof: `LiquidityBook::OracleGuard` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ActiveId` (r:1 w:1)
	/// Proof: `LiquidityBook::ActiveId` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Bins` (r:129 w:63)
	/// Proof: `LiquidityBook::Bins` (`max_values`: None, `max_size`: Some(44), added: 2519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::CapReserves` (r:1 w:0)
	/// Proof: `LiquidityBook::CapReserves` (`max_values`: Some(1), `max_size`: Some(20), added: 515, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Caps` (r:1 w:0)
	/// Proof: `LiquidityBook::Caps` (`max_values`: Some(1), `max_size`: Some(12), added: 507, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Fees` (r:1 w:0)
	/// Proof: `LiquidityBook::Fees` (`max_values`: Some(1), `max_size`: Some(24), added: 519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Volatility` (r:1 w:1)
	/// Proof: `LiquidityBook::Volatility` (`max_values`: Some(1), `max_size`: Some(16), added: 511, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::RecentFlow` (r:1 w:1)
	/// Proof: `LiquidityBook::RecentFlow` (`max_values`: Some(1), `max_size`: Some(48), added: 543, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Accumulator` (r:1 w:1)
	/// Proof: `LiquidityBook::Accumulator` (`max_values`: Some(1), `max_size`: Some(60), added: 555, mode: `MaxEncodedLen`)
	/// Storage: `Tusd::Balances` (r:2 w:2)
	/// Proof: `Tusd::Balances` (`max_values`: None, `max_size`: Some(56), added: 2531, mode: `MaxEncodedLen`)
	/// Storage: `System::Account` (r:2 w:2)
	/// Proof: `System::Account` (`max_values`: None, `max_size`: Some(104), added: 2579, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTao` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTao` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTusd` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTusd` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// The range of component `n` is `[1, 64]`.
	fn swap_tusd_for_tao(n: u32, ) -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `11866`
		//  Estimated: `325941`
		// Minimum execution time: 532_025_000 picoseconds.
		Weight::from_parts(551_411_905, 325941)
			// Standard Error: 27_422
			.saturating_add(Weight::from_parts(4_012_045, 0).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(145_u64))
			.saturating_add(RocksDbWeight::get().writes(9_u64))
			.saturating_add(RocksDbWeight::get().writes((1_u64).saturating_mul(n.into())))
	}
	/// Storage: `LiquidityBook::Enabled` (r:1 w:0)
	/// Proof: `LiquidityBook::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::OracleGuard` (r:1 w:0)
	/// Proof: `LiquidityBook::OracleGuard` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ActiveId` (r:1 w:1)
	/// Proof: `LiquidityBook::ActiveId` (`max_values`: Some(1), `max_size`: Some(4), added: 499, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Bins` (r:129 w:31)
	/// Proof: `LiquidityBook::Bins` (`max_values`: None, `max_size`: Some(44), added: 2519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::CapReserves` (r:1 w:0)
	/// Proof: `LiquidityBook::CapReserves` (`max_values`: Some(1), `max_size`: Some(20), added: 515, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Caps` (r:1 w:0)
	/// Proof: `LiquidityBook::Caps` (`max_values`: Some(1), `max_size`: Some(12), added: 507, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Fees` (r:1 w:0)
	/// Proof: `LiquidityBook::Fees` (`max_values`: Some(1), `max_size`: Some(24), added: 519, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Volatility` (r:1 w:1)
	/// Proof: `LiquidityBook::Volatility` (`max_values`: Some(1), `max_size`: Some(16), added: 511, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::RecentFlow` (r:1 w:1)
	/// Proof: `LiquidityBook::RecentFlow` (`max_values`: Some(1), `max_size`: Some(48), added: 543, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::Accumulator` (r:1 w:1)
	/// Proof: `LiquidityBook::Accumulator` (`max_values`: Some(1), `max_size`: Some(60), added: 555, mode: `MaxEncodedLen`)
	/// Storage: `System::Account` (r:2 w:2)
	/// Proof: `System::Account` (`max_values`: None, `max_size`: Some(104), added: 2579, mode: `MaxEncodedLen`)
	/// Storage: `Tusd::Balances` (r:2 w:2)
	/// Proof: `Tusd::Balances` (`max_values`: None, `max_size`: Some(56), added: 2531, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTao` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTao` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::ReserveTusd` (r:1 w:1)
	/// Proof: `LiquidityBook::ReserveTusd` (`max_values`: Some(1), `max_size`: Some(8), added: 503, mode: `MaxEncodedLen`)
	/// The range of component `n` is `[1, 64]`.
	fn swap_tao_for_tusd(n: u32, ) -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `11823`
		//  Estimated: `325941`
		// Minimum execution time: 535_130_000 picoseconds.
		Weight::from_parts(551_536_279, 325941)
			// Standard Error: 20_510
			.saturating_add(Weight::from_parts(2_112_564, 0).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(145_u64))
			.saturating_add(RocksDbWeight::get().writes(11_u64))
	}
	/// Storage: `LiquidityBook::Enabled` (r:1 w:1)
	/// Proof: `LiquidityBook::Enabled` (`max_values`: Some(1), `max_size`: Some(1), added: 496, mode: `MaxEncodedLen`)
	/// Storage: `LiquidityBook::BinIds` (r:1 w:0)
	/// Proof: `LiquidityBook::BinIds` (`max_values`: Some(1), `max_size`: Some(4098), added: 4593, mode: `MaxEncodedLen`)
	fn set_enabled() -> Weight {
		// Proof Size summary in bytes:
		//  Measured:  `6`
		//  Estimated: `5583`
		// Minimum execution time: 5_358_000 picoseconds.
		Weight::from_parts(5_678_000, 5583)
			.saturating_add(RocksDbWeight::get().reads(2_u64))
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
