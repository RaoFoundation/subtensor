//! The pool of a subnet as the checks of an open read it: at the start of the block.
//!
//! A buy or a sale earlier in a block moves the live pool. A check that read the live pool
//! could be moved by a trade the opener makes in the same block and undoes after the open.
//! So the block hook records the pool of every subnet once, before any extrinsic of the
//! block and before lending's own trades of the block ([`Pallet::record_block_start_pools`]),
//! and the checks of an open read that record ([`Pallet::block_start_pool`]).
//!
//! The record is the pool after the chain's own block step: lending's hook runs after the
//! hooks of `pallet_subtensor` and of the swap.
//!
//! The record is kept only while a switch is on: a chain with every switch off pays three
//! reads a block. A subnet has no record in the block in which the first switch is turned
//! on, and no position opens on it in that block.
//!
//! A quote is not a check. It reads the pool as it is when the quote runs
//! ([`Pallet::live_pool`]): that is the closest reading of the start of the next block.

use frame_support::{traits::Get, weights::Weight};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{FirstEmissionBlockNumber, SubnetAlphaIn, SubnetTAO, SubtokenEnabled};
use subtensor_runtime_common::{NetUid, Token};

use crate::{
    BlockStartPools, Config, IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, Pallet,
    ShortSettleAlpha, ShortSettlePrice, ShortSlowPrice,
    math::{Price, short_slow_price_weight},
    types::BlockStartPool,
};

/// Storage reads of one subnet's record: the subnet in the list of subnets, its
/// dissolution state, its two reserves, the four reads of the swap's price (the
/// mechanism, the two reserves and the pool's weights), and the slow cover price.
pub const BLOCK_START_READS_PER_SUBNET: u64 = 9;

/// Per trading subnet already holding a settle snapshot: dissolving check, both settle
/// maps, `SubnetAlphaIn`, `moving_price_step` (FirstEmission + halving + moving alpha), and
/// the swap spot (~4). Position books are not scanned.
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
    /// Called from [`Self::record_block_start_pools`] with the same spot just recorded in
    /// [`BlockStartPools`], before any extrinsic of the block.
    pub(crate) fn step_short_slow_price(netuid: NetUid, spot: Price) {
        let next = match ShortSlowPrice::<T>::get(netuid) {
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
        ShortSlowPrice::<T>::insert(netuid, next);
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
            let seed = match ShortSlowPrice::<T>::get(netuid) {
                Some(slow) => {
                    let moving = Price::saturating_from_num(
                        pallet_subtensor::SubnetMovingPrice::<T>::get(netuid).to_num::<f64>(),
                    );
                    slow.max(moving)
                }
                None => Self::spot_price(netuid),
            };
            ShortSettlePrice::<T>::insert(netuid, seed);
        }
        if !has_alpha {
            ShortSettleAlpha::<T>::insert(netuid, alpha);
        }
        true
    }

    /// Advances the dissolution settle EMAs of every trading subnet, independent of open
    /// loans. Skips dissolving subnets (freeze). Seeds a missing snapshot with the same
    /// math as the first write used to; then steps price and alpha with
    /// `SubnetMovingPrice`'s factor.
    ///
    /// Weight scales with the number of trading subnets (~128 on mainnet), not with open
    /// positions. An already-seeded step costs about [`SETTLE_STEP_READS_PER_SUBNET`] reads
    /// and [`SETTLE_STEP_WRITES_PER_SUBNET`] writes; there is no scan of position books.
    pub(crate) fn update_short_settle_prices() -> Weight {
        let mut reads = 0u64;
        let mut writes = 0u64;
        for netuid in pallet_subtensor::Pallet::<T>::get_all_subnet_netuids() {
            // NetworksAdded walk already paid; per candidate: FirstEmission + SubtokenEnabled.
            reads = reads.saturating_add(2);
            if netuid.is_root() || !Self::trading_is_active(netuid) {
                continue;
            }
            reads = reads.saturating_add(1);
            if Self::is_dissolving(netuid) {
                continue;
            }
            let alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
            reads = reads.saturating_add(1);
            let Some(old) = ShortSettlePrice::<T>::get(netuid) else {
                // Missing snapshot on a trading subnet: seed from max(slow, moving) or spot.
                reads = reads.saturating_add(2);
                let seed = match ShortSlowPrice::<T>::get(netuid) {
                    Some(slow) => {
                        let moving = Price::saturating_from_num(
                            pallet_subtensor::SubnetMovingPrice::<T>::get(netuid).to_num::<f64>(),
                        );
                        slow.max(moving)
                    }
                    None => Self::spot_price(netuid),
                };
                ShortSettlePrice::<T>::insert(netuid, seed);
                ShortSettleAlpha::<T>::insert(netuid, alpha);
                writes = writes.saturating_add(2);
                continue;
            };
            let Some(old_alpha) = ShortSettleAlpha::<T>::get(netuid) else {
                // Only a partially initialized pre-launch development state can reach this.
                ShortSettleAlpha::<T>::insert(netuid, alpha);
                writes = writes.saturating_add(1);
                continue;
            };
            let Some(step) = pallet_subtensor::Pallet::<T>::moving_price_step(netuid) else {
                continue;
            };
            // moving_price_step + spot_price (swap's four) on top of the settle reads above.
            reads = reads.saturating_add(6);
            let current = Self::spot_price(netuid);
            let next = step.saturating_mul(current).saturating_add(
                Price::saturating_from_num(1)
                    .saturating_sub(step)
                    .saturating_mul(old),
            );
            let alpha_step = step.saturating_mul(Price::saturating_from_num(alpha));
            let retained_alpha = Price::saturating_from_num(1)
                .saturating_sub(step)
                .saturating_mul(Price::saturating_from_num(old_alpha));
            ShortSettlePrice::<T>::insert(netuid, next);
            ShortSettleAlpha::<T>::insert(
                netuid,
                alpha_step
                    .saturating_add(retained_alpha)
                    .saturating_to_num::<u64>(),
            );
            writes = writes.saturating_add(2);
        }
        T::DbWeight::get().reads_writes(reads, writes)
    }

    /// Records the pool of `netuid` as the pool of the start of block `now`. Returns the
    /// spot it stored, so the slow cover price can seed or step from the same reading.
    pub(crate) fn record_block_start_pool(netuid: NetUid, now: BlockNumberFor<T>) -> Price {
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
        spot
    }

    /// Records the pool of every live subnet at the start of block `now`, if any switch is
    /// on, and steps each subnet's slow cover price from that same spot. The block hook
    /// calls it before anything else. Returns the number of subnets it recorded.
    ///
    /// Per recorded subnet this adds: one read and one write of [`ShortSlowPrice`] on top
    /// of the block-start pool record (see [`BLOCK_START_READS_PER_SUBNET`] and
    /// [`Self::block_start_weight`]).
    pub(crate) fn record_block_start_pools(now: BlockNumberFor<T>) -> u32 {
        if !IsShortingEnabled::<T>::get()
            && !IsLongingEnabled::<T>::get()
            && !IsBuyLongingEnabled::<T>::get()
        {
            return 0;
        }
        let mut recorded = 0u32;
        for netuid in pallet_subtensor::Pallet::<T>::get_all_subnet_netuids() {
            // The root subnet has no pool, and a subnet being dissolved opens no position.
            if netuid.is_root() || Self::is_dissolving(netuid) {
                continue;
            }
            let spot = Self::record_block_start_pool(netuid, now);
            // Seed or step from the same spot just recorded. First write is always a seed
            // at this hook; never from a mid-block pool after trades.
            Self::step_short_slow_price(netuid, spot);
            recorded = recorded.saturating_add(1);
        }
        recorded
    }

    /// The weight of the records of a block that recorded `recorded` subnets: the three
    /// switches, and per subnet [`BLOCK_START_READS_PER_SUBNET`] reads and two writes
    /// (block-start pool and slow cover price). It is the database weight of that storage
    /// access, not a measurement.
    #[must_use]
    pub fn block_start_weight(recorded: u32) -> Weight {
        let recorded = u64::from(recorded);
        T::DbWeight::get().reads_writes(
            BLOCK_START_READS_PER_SUBNET
                .saturating_mul(recorded)
                .saturating_add(3),
            recorded.saturating_mul(2),
        )
    }
}
