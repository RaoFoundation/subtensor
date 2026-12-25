//! The pool of a subnet as the checks of an open read it: at the start of the block.
//!
//! A buy or a sale earlier in a block moves the live pool. A check that read the live pool
//! could be moved by a trade the opener makes in the same block and undoes after the open.
//! So the block hook records the pool of every subnet once, before any extrinsic of the
//! block and before lending's own trades of the block ([`Pallet::step_pools_and_averages`]),
//! and the checks of an open read that record ([`Pallet::block_start_pool`]).
//!
//! The record is the pool after the chain's own block step: lending's hook runs after the
//! hooks of `pallet_subtensor` and of the swap.
//!
//! The record is kept only while a switch is on: a chain with every switch off pays three
//! reads a block for the pool record, plus the always-on slow cover price walk. A subnet
//! has no record in the block in which the first switch is turned on, and no position
//! opens on it in that block.
//!
//! [`ShortSlowPrice`] is updated every block for every active trading subnet, whether or
//! not any lending switch is on and whether or not the subnet has positions. That walk is
//! separate from the switch-gated pool record.
//!
//! A quote is not a check. It reads the pool as it is when the quote runs
//! ([`Pallet::live_pool`]): that is the closest reading of the start of the next block.

use frame_support::{traits::Get, weights::Weight};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{FirstEmissionBlockNumber, SubnetAlphaIn, SubnetTAO, SubtokenEnabled};
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use crate::{
    BlockStartPools, Config, IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, Pallet,
    ShortSettleAlpha, ShortSettlePrice, ShortSlowPrice,
    math::{Price, short_slow_price_weight},
    types::BlockStartPool,
};

/// Conservative storage-read weight constant for one subnet's block-start pool record:
/// covers the subnet in the list of subnets, the swap spot price reads (mechanism, both
/// reserves, and pool weights), and fallback reserve reads when the swap short-circuits.
/// The per-subnet dissolution-state read was removed because live subnets in
/// `NetworksAdded` are never dissolving (checked in `try_state`), while the numeric
/// weight constant is intentionally kept unchanged (`[NON-BREAKING]`). The slow cover
/// price is weighed separately ([`SHORT_SLOW_PRICE_READS_PER_SUBNET`]).
pub const BLOCK_START_READS_PER_SUBNET: u64 = 8;

/// Conservative storage-read weight constant for one subnet's [`ShortSlowPrice`] step:
/// covers the subnet in the list, the four swap price reads, and the stored slow cover
/// price. The per-subnet dissolution-state read was removed (live `NetworksAdded`
/// subnets are never dissolving), while the numeric weight constant is intentionally
/// kept unchanged (`[NON-BREAKING]`).
///
/// FILL-IN: DbWeight estimate until a dedicated `step_pools_and_averages` benchmark lands
/// on reference hardware. Matches the established `block_start_weight` style.
pub const SHORT_SLOW_PRICE_READS_PER_SUBNET: u64 = 6;

/// Conservative storage-read weight constant per trading subnet already holding a settle
/// snapshot: covers both settle maps, `SubnetAlphaIn` (reused from swap spot when
/// available), `moving_price_step` (FirstEmission + halving + moving alpha), and the swap
/// spot (~4). Position books are not scanned. The per-subnet dissolving check was removed
/// (live `NetworksAdded` subnets are never dissolving), while the numeric weight constant
/// is intentionally kept unchanged (`[NON-BREAKING]`).
pub const SETTLE_STEP_READS_PER_SUBNET: u64 = 11;

/// Writes of one settle step: [`ShortSettlePrice`] and [`ShortSettleAlpha`].
pub const SETTLE_STEP_WRITES_PER_SUBNET: u64 = 2;

/// A subnet's pool as one reading of it: the reserves and the spot price.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pool {
    /// `T`: the pool TAO (`SubnetTAO`), in rao.
    pub tao: u64,
    /// `R`: the pool alpha (`SubnetAlphaIn`), in rao.
    pub alpha: u64,
    /// The spot price, in TAO per alpha.
    pub spot: Price,
}

impl<T: Config> Pallet<T> {
    /// The pool of `netuid` as it is now.
    #[must_use]
    pub fn live_pool(netuid: NetUid) -> Pool {
        Pool {
            tao: SubnetTAO::<T>::get(netuid).to_u64(),
            alpha: SubnetAlphaIn::<T>::get(netuid).to_u64(),
            spot: Self::spot_price(netuid),
        }
    }

    /// The pool of `netuid` as it was at the start of this block. `None` if the block hook
    /// did not record it in this block: no switch was on when the block began, or the
    /// subnet did not exist then.
    #[must_use]
    pub fn block_start_pool(netuid: NetUid) -> Option<Pool> {
        let now = frame_system::Pallet::<T>::block_number();
        BlockStartPools::<T>::get(netuid)
            .filter(|recorded| recorded.at == now)
            .map(|recorded| Pool {
                tao: recorded.tao,
                alpha: recorded.alpha,
                spot: recorded.spot,
            })
    }

    /// Spot used for short cover: `max(block_start_spot, ShortSlowPrice)`. Falls back to
    /// `block_start_spot` when the slow price has not been seeded yet.
    #[must_use]
    pub fn cover_spot(netuid: NetUid, block_start_spot: Price) -> Price {
        ShortSlowPrice::<T>::get(netuid)
            .map(|slow| block_start_spot.max(slow))
            .unwrap_or(block_start_spot)
    }

    /// The price a short's interest base is floored at: [`ShortSlowPrice`] by itself, the
    /// slow cover price of the start of the block, not its max with spot. Falls back to
    /// `block_start_spot` when the slow price has not been seeded yet.
    #[must_use]
    pub fn interest_floor_price(netuid: NetUid, block_start_spot: Price) -> Price {
        ShortSlowPrice::<T>::get(netuid).unwrap_or(block_start_spot)
    }

    /// Whether `netuid` has finished `start_call` and has subtoken trading enabled.
    /// Mainnet sets both together in `start_call`; the migration and the block hook use
    /// the same gate so settle averages track every trading subnet, not open loans.
    #[must_use]
    pub fn trading_is_active(netuid: NetUid) -> bool {
        FirstEmissionBlockNumber::<T>::get(netuid).is_some() && SubtokenEnabled::<T>::get(netuid)
    }

    /// Updates [`ShortSlowPrice`] from `spot` at the start of the block: seeds on first
    /// write, otherwise `next = a * spot + (1 - a) * old` with half-life 25 blocks.
    /// Called from [`Self::step_pools_and_averages`] with the live spot, before any
    /// extrinsic of the block.
    pub(crate) fn step_short_slow_price(netuid: NetUid, spot: Price) {
        let current = ShortSlowPrice::<T>::get(netuid);
        let next = match current {
            None => spot,
            Some(old) => {
                let a = short_slow_price_weight();
                a.saturating_mul(spot).saturating_add(
                    Price::saturating_from_num(1)
                        .saturating_sub(a)
                        .saturating_mul(old),
                )
            }
        };
        // Always materialize absent keys (`None != Some(next)`); intentionally skip
        // redundant equal-value overlay writes (matching `SubnetFastMovingPrice`).
        if current != Some(next) {
            ShortSlowPrice::<T>::insert(netuid, next);
        }
    }

    fn seed_settle_price(netuid: NetUid, spot: impl FnOnce() -> Price) -> Price {
        match ShortSlowPrice::<T>::get(netuid) {
            Some(slow) => {
                let moving = Price::saturating_from_num(
                    pallet_subtensor::SubnetMovingPrice::<T>::get(netuid),
                );
                slow.max(moving)
            }
            None => spot(),
        }
    }

    /// Seeds [`ShortSettlePrice`] and [`ShortSettleAlpha`] for `netuid` when either map is
    /// missing. Preserves a full existing snapshot. Seed price is
    /// `max(ShortSlowPrice, SubnetMovingPrice)` when the slow cover EMA exists, else live
    /// spot; alpha seeds from the current `SubnetAlphaIn`. Returns whether it wrote.
    pub(crate) fn seed_settle_averages(netuid: NetUid) -> bool {
        let has_price = ShortSettlePrice::<T>::contains_key(netuid);
        let has_alpha = ShortSettleAlpha::<T>::contains_key(netuid);
        if has_price && has_alpha {
            return false;
        }
        let alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
        if !has_price {
            let seed = Self::seed_settle_price(netuid, || Self::spot_price(netuid));
            ShortSettlePrice::<T>::insert(netuid, seed);
        }
        if !has_alpha {
            ShortSettleAlpha::<T>::insert(netuid, alpha);
        }
        true
    }

    /// Advances the dissolution settle EMAs for one non-root, non-dissolving subnet.
    /// Returns `(reads, writes)` matching the settle weight accounting.
    fn step_settle_subnet(
        netuid: NetUid,
        current_block: u64,
        moving_alpha: Price,
        spot: Price,
        alpha_reserve: &mut Option<AlphaBalance>,
    ) -> (u64, u64) {
        // FirstEmission + SubtokenEnabled.
        let Some(first_emission_block) = FirstEmissionBlockNumber::<T>::get(netuid) else {
            return (2, 0);
        };
        if !SubtokenEnabled::<T>::get(netuid) {
            return (2, 0);
        }
        let alpha = alpha_reserve
            .get_or_insert_with(|| SubnetAlphaIn::<T>::get(netuid))
            .to_u64();
        let Some(old) = ShortSettlePrice::<T>::get(netuid) else {
            // Missing snapshot on a trading subnet: seed from max(slow, moving) or spot.
            let seed = Self::seed_settle_price(netuid, || spot);
            ShortSettlePrice::<T>::insert(netuid, seed);
            ShortSettleAlpha::<T>::insert(netuid, alpha);
            return (6, 2);
        };
        let Some(old_alpha) = ShortSettleAlpha::<T>::get(netuid) else {
            // Only a partially initialized pre-launch development state can reach this.
            ShortSettleAlpha::<T>::insert(netuid, alpha);
            return (4, 1);
        };
        let step = pallet_subtensor::Pallet::<T>::moving_price_step_with(
            netuid,
            first_emission_block,
            current_block,
            moving_alpha,
        );
        let one_minus_step = Price::saturating_from_num(1).saturating_sub(step);
        let next = step
            .saturating_mul(spot)
            .saturating_add(one_minus_step.saturating_mul(old));
        let alpha_step = step.saturating_mul(Price::saturating_from_num(alpha));
        let retained_alpha = one_minus_step.saturating_mul(Price::saturating_from_num(old_alpha));
        let next_alpha = alpha_step
            .saturating_add(retained_alpha)
            .saturating_to_num::<u64>();
        // Both settle keys are guaranteed present above; intentionally skip redundant
        // equal-value overlay writes (matching `SubnetFastMovingPrice`).
        if next != old {
            ShortSettlePrice::<T>::insert(netuid, next);
        }
        if next_alpha != old_alpha {
            ShortSettleAlpha::<T>::insert(netuid, next_alpha);
        }
        (10, 2)
    }

    /// Runs the three per-block pool/EMA updates in a single pass over live subnets,
    /// preserving per-subnet ordering and gating:
    /// 1. `ShortSettlePrice` / `ShortSettleAlpha` (trading subnets, pre-step `ShortSlowPrice` on seed),
    /// 2. `ShortSlowPrice` (all non-root, non-dissolving subnets, independent of switches),
    /// 3. `BlockStartPools` (all non-root, non-dissolving subnets when any switch is on).
    pub(crate) fn step_pools_and_averages(now: BlockNumberFor<T>) -> (Weight, u32, u32) {
        let any_switch = IsShortingEnabled::<T>::get()
            || IsLongingEnabled::<T>::get()
            || IsBuyLongingEnabled::<T>::get();
        let current_block = pallet_subtensor::Pallet::<T>::get_current_block_as_u64();
        let moving_alpha =
            Price::saturating_from_num(pallet_subtensor::SubnetMovingAlpha::<T>::get());
        let mut settle_reads = 0u64;
        let mut settle_writes = 0u64;
        let mut slow_updated = 0u32;
        let mut recorded = 0u32;

        // `get_all_subnet_netuids` returns only live `NetworksAdded` entries; dissolution
        // removes a subnet from `NetworksAdded` before marking `PendingDissolution`, so no
        // subnet in this list is dissolving (guarded by `try_state::check_live_subnets`).
        for netuid in pallet_subtensor::Pallet::<T>::get_all_subnet_netuids() {
            if netuid.is_root() {
                settle_reads = settle_reads.saturating_add(2);
                continue;
            }
            let (spot, tao_reserve, mut alpha_reserve) = Self::spot_price_with_reserves(netuid);
            let (reads, writes) = Self::step_settle_subnet(
                netuid,
                current_block,
                moving_alpha,
                spot,
                &mut alpha_reserve,
            );
            settle_reads = settle_reads.saturating_add(reads);
            settle_writes = settle_writes.saturating_add(writes);

            Self::step_short_slow_price(netuid, spot);
            slow_updated = slow_updated.saturating_add(1);

            if any_switch {
                BlockStartPools::<T>::insert(
                    netuid,
                    BlockStartPool {
                        at: now,
                        tao: tao_reserve
                            .unwrap_or_else(|| SubnetTAO::<T>::get(netuid))
                            .to_u64(),
                        alpha: alpha_reserve
                            .unwrap_or_else(|| SubnetAlphaIn::<T>::get(netuid))
                            .to_u64(),
                        spot,
                    },
                );
                recorded = recorded.saturating_add(1);
            }
        }
        (
            T::DbWeight::get().reads_writes(settle_reads, settle_writes),
            slow_updated,
            recorded,
        )
    }

    /// Records the pool of `netuid` as the pool of the start of block `now`.
    #[cfg(any(test, feature = "runtime-benchmarks"))]
    pub(crate) fn record_block_start_pool(netuid: NetUid, now: BlockNumberFor<T>) {
        let Pool { tao, alpha, spot } = Self::live_pool(netuid);
        BlockStartPools::<T>::insert(
            netuid,
            BlockStartPool {
                at: now,
                tao,
                alpha,
                spot,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn update_short_settle_prices() -> Weight {
        let current_block = pallet_subtensor::Pallet::<T>::get_current_block_as_u64();
        let moving_alpha =
            Price::saturating_from_num(pallet_subtensor::SubnetMovingAlpha::<T>::get());
        let mut reads = 0u64;
        let mut writes = 0u64;
        for netuid in pallet_subtensor::Pallet::<T>::get_all_subnet_netuids() {
            if netuid.is_root() {
                reads = reads.saturating_add(2);
                continue;
            }
            let (spot, _, mut alpha_reserve) = Self::spot_price_with_reserves(netuid);
            let (r, w) = Self::step_settle_subnet(
                netuid,
                current_block,
                moving_alpha,
                spot,
                &mut alpha_reserve,
            );
            reads = reads.saturating_add(r);
            writes = writes.saturating_add(w);
        }
        T::DbWeight::get().reads_writes(reads, writes)
    }

    /// The weight of the records of a block that recorded `recorded` subnets: the three
    /// switches, and per subnet [`BLOCK_START_READS_PER_SUBNET`] reads and one write
    /// (block-start pool). It is the database weight of that storage access, not a
    /// measurement.
    #[must_use]
    pub fn block_start_weight(recorded: u32) -> Weight {
        let recorded = u64::from(recorded);
        T::DbWeight::get().reads_writes(
            BLOCK_START_READS_PER_SUBNET
                .saturating_mul(recorded)
                .saturating_add(3),
            recorded,
        )
    }

    /// The weight of stepping [`ShortSlowPrice`] on `updated` active trading subnets:
    /// [`SHORT_SLOW_PRICE_READS_PER_SUBNET`] reads and one write each.
    ///
    /// FILL-IN: DbWeight until a dedicated benchmark on reference hardware replaces it.
    #[must_use]
    pub fn short_slow_price_update_weight(updated: u32) -> Weight {
        let updated = u64::from(updated);
        T::DbWeight::get().reads_writes(
            SHORT_SLOW_PRICE_READS_PER_SUBNET.saturating_mul(updated),
            updated,
        )
    }
}
