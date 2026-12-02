//! Weights for `pallet_rails`.
//!
//! NOT MEASURED. Every value below is a placeholder: the storage accesses of the call at the
//! runtime's database weight, plus a flat execution allowance. The `run-benchmarks` workflow
//! measures `benchmarking.rs` on the reference machine. It replaces each value that counts
//! other storage accesses than the measurement, or that is further from the measurement
//! than the workflow's tolerance, and it keeps the others. That must happen before a
//! production network enables the pallet. Remove this note with the commit that brings the
//! result of that run.
//!
//! `execute` and `bridge_out` have one benchmark for each route that can be the heaviest
//! (see `benchmarking.rs`), and the weight of each call is the highest of its routes. The
//! placeholders of the routes that stake, unstake or spend count the accesses of the
//! staking pallet too. `open_market` adds `RailsStaking::open_index_weight()`, which the
//! runtime builds from the weights of the subtensor pallet.

#![cfg_attr(rustfmt, rustfmt_skip)]
#![allow(unused_parens)]
#![allow(unused_imports)]
#![allow(missing_docs)]
#![allow(dead_code)]

use frame_support::{traits::Get, weights::{Weight, constants::RocksDbWeight}};
use core::marker::PhantomData;

/// Weight functions needed for `pallet_rails`.
pub trait WeightInfo {
	fn execute() -> Weight;
	fn execute_stable_for_alpha() -> Weight;
	fn execute_stable_for_credits() -> Weight;
	fn execute_alpha_for_alpha() -> Weight;
	fn execute_alpha_for_stable() -> Weight;
	fn execute_alpha_for_credits() -> Weight;
	fn execute_alpha_for_alpha_refunded() -> Weight;
	fn ack_outbound() -> Weight;
	fn bridge_out() -> Weight;
	fn bridge_out_for_alpha() -> Weight;
	fn set_gateway() -> Weight;
	fn set_guardian() -> Weight;
	fn set_paused() -> Weight;
	fn register_token() -> Weight;
	fn set_tao_cap() -> Weight;
	fn open_market() -> Weight;
	fn list_market() -> Weight;
	fn set_market_cap() -> Weight;
	fn skip_order() -> Weight;
	fn set_message_reserve() -> Weight;
	fn fund_messages() -> Weight;
	fn defer_outbound() -> Weight;
	fn set_max_order_slots() -> Weight;
	fn grant_slots() -> Weight;
	fn set_bridge_limits() -> Weight;
	fn set_bridge_netuid_limit() -> Weight;
	fn send_bridge_limits() -> Weight;
	fn bridge_lock_gamma() -> Weight;
	fn open_basket() -> Weight;
	fn set_basket_weights() -> Weight;
	fn set_basket_cap() -> Weight;
	fn list_basket() -> Weight;
	fn rebalance_basket() -> Weight;
	fn harvest_basket() -> Weight;
	fn execute_stable_for_basket() -> Weight;
	fn execute_basket_for_stable() -> Weight;
}

/// Weights for `pallet_rails` using the Substrate node and recommended hardware.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
	/// The check of the bridge's account, a tUSD mint, a pool swap, a reserve transfer, a
	/// queued message and a receipt.
	fn execute() -> Weight {
		Weight::from_parts(500_000_000, 30_000)
			.saturating_add(T::DbWeight::get().reads(43_u64))
			.saturating_add(T::DbWeight::get().writes(28_u64))
	}
	/// A mint, a swap, a stake, the vault's shares, a queued message and a receipt.
	fn execute_stable_for_alpha() -> Weight {
		Weight::from_parts(1_500_000_000, 60_000)
			.saturating_add(T::DbWeight::get().reads(84_u64))
			.saturating_add(T::DbWeight::get().writes(50_u64))
	}
	/// A mint, a swap, a spend at a service and a receipt.
	fn execute_stable_for_credits() -> Weight {
		Weight::from_parts(1_500_000_000, 60_000)
			.saturating_add(T::DbWeight::get().reads(89_u64))
			.saturating_add(T::DbWeight::get().writes(52_u64))
	}
	/// An unstake, a stake, the shares of two vaults, a queued message and a receipt.
	fn execute_alpha_for_alpha() -> Weight {
		Weight::from_parts(2_000_000_000, 60_000)
			.saturating_add(T::DbWeight::get().reads(114_u64))
			.saturating_add(T::DbWeight::get().writes(62_u64))
	}
	/// An unstake, a swap, a tUSD burn, a queued message and a receipt.
	fn execute_alpha_for_stable() -> Weight {
		Weight::from_parts(2_000_000_000, 60_000)
			.saturating_add(T::DbWeight::get().reads(88_u64))
			.saturating_add(T::DbWeight::get().writes(48_u64))
	}
	/// An unstake, a spend at a service and a receipt.
	fn execute_alpha_for_credits() -> Weight {
		Weight::from_parts(2_000_000_000, 60_000)
			.saturating_add(T::DbWeight::get().reads(109_u64))
			.saturating_add(T::DbWeight::get().writes(54_u64))
	}
	/// What `execute_alpha_for_alpha` reads, discarded, and a queued refund and a receipt.
	fn execute_alpha_for_alpha_refunded() -> Weight {
		Weight::from_parts(2_000_000_000, 60_000)
			.saturating_add(T::DbWeight::get().reads(114_u64))
			.saturating_add(T::DbWeight::get().writes(10_u64))
	}
	/// Storage: `Rails::{Gateway, Paused, NextOutbound, NextMessage, Deferred, OrderLimit,
	/// NextOrder, MessageReserve, MessageCeiling, Outbox, HeadSince}`, `System::Account` x2
	/// (r:12 w:5)
	fn ack_outbound() -> Weight {
		Weight::from_parts(150_000_000, 8_000)
			.saturating_add(T::DbWeight::get().reads(12_u64))
			.saturating_add(T::DbWeight::get().writes(5_u64))
	}
	/// A payment into the bridge's account, a pool swap, a tUSD burn and a queued message.
	fn bridge_out() -> Weight {
		Weight::from_parts(500_000_000, 30_000)
			.saturating_add(T::DbWeight::get().reads(40_u64))
			.saturating_add(T::DbWeight::get().writes(27_u64))
	}
	/// A payment into the bridge's account, a swap, a stake, the vault's shares and a
	/// queued message.
	fn bridge_out_for_alpha() -> Weight {
		Weight::from_parts(1_500_000_000, 60_000)
			.saturating_add(T::DbWeight::get().reads(81_u64))
			.saturating_add(T::DbWeight::get().writes(49_u64))
	}
	/// Storage: `System::Account` (r:1 w:0), `Rails::Gateway` (r:0 w:1)
	fn set_gateway() -> Weight {
		Weight::from_parts(30_000_000, 4_000)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `Rails::Guardian` (r:0 w:1)
	fn set_guardian() -> Weight {
		Weight::from_parts(30_000_000, 2_000)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `Rails::{Guardian, Paused}` (r:1 w:1)
	fn set_paused() -> Weight {
		Weight::from_parts(30_000_000, 2_000)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `Tusd::Bridges` (r:1 w:0), `Rails::Tokens` (r:0 w:1)
	fn register_token() -> Weight {
		Weight::from_parts(40_000_000, 4_000)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `Rails::TaoCap` (r:0 w:1)
	fn set_tao_cap() -> Weight {
		Weight::from_parts(30_000_000, 2_000)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `Rails::Markets` (r:1 w:1)
	fn open_market() -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `Rails::{Markets, Tokens, NextMessage, NextOutbound, Deferred, OrderLimit,
	/// NextOrder, MessageReserve, Outbox, HeadSince}`, `Tusd::Bridges`, `System::Account`
	/// (r:12 w:5)
	fn list_market() -> Weight {
		Weight::from_parts(80_000_000, 8_000)
			.saturating_add(T::DbWeight::get().reads(12_u64))
			.saturating_add(T::DbWeight::get().writes(5_u64))
	}
	/// Storage: `Rails::Markets` (r:1 w:1)
	fn set_market_cap() -> Weight {
		Weight::from_parts(30_000_000, 4_000)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// Storage: `Rails::{NextOrder, Receipts}` (r:1 w:3)
	fn skip_order() -> Weight {
		Weight::from_parts(40_000_000, 4_000)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(3_u64))
	}
	/// Storage: `Tusd::Bridges`, `Rails::{NextMessage, NextOutbound, Deferred, OrderLimit,
	/// NextOrder, MessageReserve, MessageCeiling}`, `System::Account` (r:7 w:2)
	fn set_message_reserve() -> Weight {
		Weight::from_parts(80_000_000, 6_000)
			.saturating_add(T::DbWeight::get().reads(7_u64))
			.saturating_add(T::DbWeight::get().writes(2_u64))
	}
	/// Storage: `Tusd::Bridges`, `System::Account` x2 (r:3 w:2)
	fn fund_messages() -> Weight {
		Weight::from_parts(120_000_000, 8_000)
			.saturating_add(T::DbWeight::get().reads(3_u64))
			.saturating_add(T::DbWeight::get().writes(2_u64))
	}
	/// Storage: `Rails::{Gateway, Paused, HeadSince, NextOutbound, NextMessage, Deferred}`
	/// (r:6 w:3)
	fn defer_outbound() -> Weight {
		Weight::from_parts(40_000_000, 6_000)
			.saturating_add(T::DbWeight::get().reads(6_u64))
			.saturating_add(T::DbWeight::get().writes(3_u64))
	}
	/// Storage: `Tusd::Bridges` (r:1 w:0), `Rails::MaxOrderSlots` (r:0 w:1)
	fn set_max_order_slots() -> Weight {
		Weight::from_parts(30_000_000, 4_000)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// A payment into the bridge's account and a queued message. Storage:
	/// `Rails::{Paused, MessageReserve, MessageCeiling, NextMessage, NextOutbound, Deferred,
	/// OrderLimit, NextOrder, MaxOrderSlots, Outbox, HeadSince}`, `Tusd::Bridges`,
	/// `System::Account` x2 (r:12 w:6)
	fn grant_slots() -> Weight {
		Weight::from_parts(200_000_000, 10_000)
			.saturating_add(T::DbWeight::get().reads(12_u64))
			.saturating_add(T::DbWeight::get().writes(6_u64))
	}
	/// The limits and their version, and a queued message for each of the chain's portals,
	/// eight at the most. Storage: `Rails::{BridgeLimits, LimitsVersion, ChainPortals}`,
	/// and for each portal `Rails::{MessageReserve, NextMessage, NextOutbound, Deferred,
	/// OrderLimit, NextOrder, Outbox, HeadSince}`, `System::Account` (r:74 w:34)
	fn set_bridge_limits() -> Weight {
		Weight::from_parts(400_000_000, 40_000)
			.saturating_add(T::DbWeight::get().reads(74_u64))
			.saturating_add(T::DbWeight::get().writes(34_u64))
	}
	/// As `set_bridge_limits`, with `Rails::NetuidLimits` for `Rails::BridgeLimits`
	/// (r:74 w:34)
	fn set_bridge_netuid_limit() -> Weight {
		Weight::from_parts(400_000_000, 40_000)
			.saturating_add(T::DbWeight::get().reads(74_u64))
			.saturating_add(T::DbWeight::get().writes(34_u64))
	}
	/// A payment into the bridge's account and a queued message. Storage:
	/// `Tusd::Bridges`, `Rails::{MessageReserve, MessageCeiling, LimitsVersion,
	/// BridgeLimits, NetuidLimits, NextMessage, NextOutbound, Deferred, OrderLimit,
	/// NextOrder, Outbox, HeadSince}`, `System::Account` x2 (r:13 w:6)
	fn send_bridge_limits() -> Weight {
		Weight::from_parts(200_000_000, 10_000)
			.saturating_add(T::DbWeight::get().reads(13_u64))
			.saturating_add(T::DbWeight::get().writes(6_u64))
	}
	/// Reserved: the call fails before it reads storage.
	fn bridge_lock_gamma() -> Weight {
		Weight::from_parts(30_000_000, 0)
	}
	/// Whether each of eight validators is on root, and the basket.
	fn open_basket() -> Weight {
		Weight::from_parts(80_000_000, 12_000)
			.saturating_add(T::DbWeight::get().reads(10_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// As `open_basket`, and the weights that wait.
	fn set_basket_weights() -> Weight {
		Weight::from_parts(80_000_000, 12_000)
			.saturating_add(T::DbWeight::get().reads(10_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	fn set_basket_cap() -> Weight {
		Weight::from_parts(30_000_000, 4_000)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
	/// The basket, the registry and a queued message.
	fn list_basket() -> Weight {
		Weight::from_parts(150_000_000, 20_000)
			.saturating_add(T::DbWeight::get().reads(14_u64))
			.saturating_add(T::DbWeight::get().writes(6_u64))
	}
	/// Seven moves of stake between eight validators on root: an unstake and a stake
	/// each, and the move of what is left at one validator of weight zero.
	fn rebalance_basket() -> Weight {
		Weight::from_parts(3_000_000_000, 120_000)
			.saturating_add(T::DbWeight::get().reads(360_u64))
			.saturating_add(T::DbWeight::get().writes(200_u64))
	}
	/// The basket and its lock. The claim's own weight is added to this
	/// (`RailsStaking::claim_root_weight`).
	fn harvest_basket() -> Weight {
		Weight::from_parts(60_000_000, 8_000)
			.saturating_add(T::DbWeight::get().reads(4_u64))
			.saturating_add(T::DbWeight::get().writes(2_u64))
	}
	/// A mint, a swap, a stake on root at each of eight validators, a queued message
	/// and a receipt.
	fn execute_stable_for_basket() -> Weight {
		Weight::from_parts(3_000_000_000, 100_000)
			.saturating_add(T::DbWeight::get().reads(260_u64))
			.saturating_add(T::DbWeight::get().writes(130_u64))
	}
	/// An unstake on root at each of eight validators, a swap, a tUSD burn, a queued
	/// message and a receipt.
	fn execute_basket_for_stable() -> Weight {
		Weight::from_parts(3_000_000_000, 100_000)
			.saturating_add(T::DbWeight::get().reads(260_u64))
			.saturating_add(T::DbWeight::get().writes(130_u64))
	}
}

// For backwards compatibility and tests.
impl WeightInfo for () {
	fn execute() -> Weight {
		Weight::from_parts(500_000_000, 30_000)
			.saturating_add(RocksDbWeight::get().reads(43_u64))
			.saturating_add(RocksDbWeight::get().writes(28_u64))
	}
	/// A mint, a swap, a stake, the vault's shares, a queued message and a receipt.
	fn execute_stable_for_alpha() -> Weight {
		Weight::from_parts(1_500_000_000, 60_000)
			.saturating_add(RocksDbWeight::get().reads(84_u64))
			.saturating_add(RocksDbWeight::get().writes(50_u64))
	}
	/// A mint, a swap, a spend at a service and a receipt.
	fn execute_stable_for_credits() -> Weight {
		Weight::from_parts(1_500_000_000, 60_000)
			.saturating_add(RocksDbWeight::get().reads(89_u64))
			.saturating_add(RocksDbWeight::get().writes(52_u64))
	}
	/// An unstake, a stake, the shares of two vaults, a queued message and a receipt.
	fn execute_alpha_for_alpha() -> Weight {
		Weight::from_parts(2_000_000_000, 60_000)
			.saturating_add(RocksDbWeight::get().reads(114_u64))
			.saturating_add(RocksDbWeight::get().writes(62_u64))
	}
	/// An unstake, a swap, a tUSD burn, a queued message and a receipt.
	fn execute_alpha_for_stable() -> Weight {
		Weight::from_parts(2_000_000_000, 60_000)
			.saturating_add(RocksDbWeight::get().reads(88_u64))
			.saturating_add(RocksDbWeight::get().writes(48_u64))
	}
	/// An unstake, a spend at a service and a receipt.
	fn execute_alpha_for_credits() -> Weight {
		Weight::from_parts(2_000_000_000, 60_000)
			.saturating_add(RocksDbWeight::get().reads(109_u64))
			.saturating_add(RocksDbWeight::get().writes(54_u64))
	}
	/// What `execute_alpha_for_alpha` reads, discarded, and a queued refund and a receipt.
	fn execute_alpha_for_alpha_refunded() -> Weight {
		Weight::from_parts(2_000_000_000, 60_000)
			.saturating_add(RocksDbWeight::get().reads(114_u64))
			.saturating_add(RocksDbWeight::get().writes(10_u64))
	}
	fn ack_outbound() -> Weight {
		Weight::from_parts(150_000_000, 8_000)
			.saturating_add(RocksDbWeight::get().reads(12_u64))
			.saturating_add(RocksDbWeight::get().writes(5_u64))
	}
	fn bridge_out() -> Weight {
		Weight::from_parts(500_000_000, 30_000)
			.saturating_add(RocksDbWeight::get().reads(40_u64))
			.saturating_add(RocksDbWeight::get().writes(27_u64))
	}
	/// A payment into the bridge's account, a swap, a stake, the vault's shares and a
	/// queued message.
	fn bridge_out_for_alpha() -> Weight {
		Weight::from_parts(1_500_000_000, 60_000)
			.saturating_add(RocksDbWeight::get().reads(81_u64))
			.saturating_add(RocksDbWeight::get().writes(49_u64))
	}
	fn set_gateway() -> Weight {
		Weight::from_parts(30_000_000, 4_000)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn set_guardian() -> Weight {
		Weight::from_parts(30_000_000, 2_000)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn set_paused() -> Weight {
		Weight::from_parts(30_000_000, 2_000)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn register_token() -> Weight {
		Weight::from_parts(40_000_000, 4_000)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn set_tao_cap() -> Weight {
		Weight::from_parts(30_000_000, 2_000)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn open_market() -> Weight {
		Weight::from_parts(150_000_000, 12_000)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn list_market() -> Weight {
		Weight::from_parts(80_000_000, 8_000)
			.saturating_add(RocksDbWeight::get().reads(12_u64))
			.saturating_add(RocksDbWeight::get().writes(5_u64))
	}
	fn set_market_cap() -> Weight {
		Weight::from_parts(30_000_000, 4_000)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn skip_order() -> Weight {
		Weight::from_parts(40_000_000, 4_000)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(3_u64))
	}
	fn set_message_reserve() -> Weight {
		Weight::from_parts(80_000_000, 6_000)
			.saturating_add(RocksDbWeight::get().reads(7_u64))
			.saturating_add(RocksDbWeight::get().writes(2_u64))
	}
	fn fund_messages() -> Weight {
		Weight::from_parts(120_000_000, 8_000)
			.saturating_add(RocksDbWeight::get().reads(3_u64))
			.saturating_add(RocksDbWeight::get().writes(2_u64))
	}
	fn defer_outbound() -> Weight {
		Weight::from_parts(40_000_000, 6_000)
			.saturating_add(RocksDbWeight::get().reads(6_u64))
			.saturating_add(RocksDbWeight::get().writes(3_u64))
	}
	fn set_max_order_slots() -> Weight {
		Weight::from_parts(30_000_000, 4_000)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn grant_slots() -> Weight {
		Weight::from_parts(200_000_000, 10_000)
			.saturating_add(RocksDbWeight::get().reads(12_u64))
			.saturating_add(RocksDbWeight::get().writes(6_u64))
	}
	/// The limits and their version, and a queued message for each of the chain's portals,
	/// eight at the most. Storage: `Rails::{BridgeLimits, LimitsVersion, ChainPortals}`,
	/// and for each portal `Rails::{MessageReserve, NextMessage, NextOutbound, Deferred,
	/// OrderLimit, NextOrder, Outbox, HeadSince}`, `System::Account` (r:74 w:34)
	fn set_bridge_limits() -> Weight {
		Weight::from_parts(400_000_000, 40_000)
			.saturating_add(RocksDbWeight::get().reads(74_u64))
			.saturating_add(RocksDbWeight::get().writes(34_u64))
	}
	/// As `set_bridge_limits`, with `Rails::NetuidLimits` for `Rails::BridgeLimits`
	/// (r:74 w:34)
	fn set_bridge_netuid_limit() -> Weight {
		Weight::from_parts(400_000_000, 40_000)
			.saturating_add(RocksDbWeight::get().reads(74_u64))
			.saturating_add(RocksDbWeight::get().writes(34_u64))
	}
	/// A payment into the bridge's account and a queued message. Storage:
	/// `Tusd::Bridges`, `Rails::{MessageReserve, MessageCeiling, LimitsVersion,
	/// BridgeLimits, NetuidLimits, NextMessage, NextOutbound, Deferred, OrderLimit,
	/// NextOrder, Outbox, HeadSince}`, `System::Account` x2 (r:13 w:6)
	fn send_bridge_limits() -> Weight {
		Weight::from_parts(200_000_000, 10_000)
			.saturating_add(RocksDbWeight::get().reads(13_u64))
			.saturating_add(RocksDbWeight::get().writes(6_u64))
	}
	/// Reserved: the call fails before it reads storage.
	fn bridge_lock_gamma() -> Weight {
		Weight::from_parts(30_000_000, 0)
	}
	/// Whether each of eight validators is on root, and the basket.
	fn open_basket() -> Weight {
		Weight::from_parts(80_000_000, 12_000)
			.saturating_add(RocksDbWeight::get().reads(10_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	/// As `open_basket`, and the weights that wait.
	fn set_basket_weights() -> Weight {
		Weight::from_parts(80_000_000, 12_000)
			.saturating_add(RocksDbWeight::get().reads(10_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	fn set_basket_cap() -> Weight {
		Weight::from_parts(30_000_000, 4_000)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
	/// The basket, the registry and a queued message.
	fn list_basket() -> Weight {
		Weight::from_parts(150_000_000, 20_000)
			.saturating_add(RocksDbWeight::get().reads(14_u64))
			.saturating_add(RocksDbWeight::get().writes(6_u64))
	}
	/// Seven moves of stake between eight validators on root: an unstake and a stake
	/// each, and the move of what is left at one validator of weight zero.
	fn rebalance_basket() -> Weight {
		Weight::from_parts(3_000_000_000, 120_000)
			.saturating_add(RocksDbWeight::get().reads(360_u64))
			.saturating_add(RocksDbWeight::get().writes(200_u64))
	}
	/// The basket and its lock. The claim's own weight is added to this
	/// (`RailsStaking::claim_root_weight`).
	fn harvest_basket() -> Weight {
		Weight::from_parts(60_000_000, 8_000)
			.saturating_add(RocksDbWeight::get().reads(4_u64))
			.saturating_add(RocksDbWeight::get().writes(2_u64))
	}
	/// A mint, a swap, a stake on root at each of eight validators, a queued message
	/// and a receipt.
	fn execute_stable_for_basket() -> Weight {
		Weight::from_parts(3_000_000_000, 100_000)
			.saturating_add(RocksDbWeight::get().reads(260_u64))
			.saturating_add(RocksDbWeight::get().writes(130_u64))
	}
	/// An unstake on root at each of eight validators, a swap, a tUSD burn, a queued
	/// message and a receipt.
	fn execute_basket_for_stable() -> Weight {
		Weight::from_parts(3_000_000_000, 100_000)
			.saturating_add(RocksDbWeight::get().reads(260_u64))
			.saturating_add(RocksDbWeight::get().writes(130_u64))
	}
}
