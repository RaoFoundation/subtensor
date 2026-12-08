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
use pallet_subtensor::{SubnetAlphaIn, SubnetTAO};
use subtensor_runtime_common::{NetUid, Token};

use crate::{
    BlockStartPools, Config, IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, Pallet,
    ShortSettlePrice, SyntheticOutstanding, math::Price, types::BlockStartPool,
};

/// Storage reads of one subnet's record: the subnet in the list of subnets, its
/// dissolution state, its two reserves, and the four reads of the swap's price (the
/// mechanism, the two reserves and the pool's weights).
pub const BLOCK_START_READS_PER_SUBNET: u64 = 8;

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

    /// The per-alpha cost of buying back all open shorts as one group: the pool's unclamped
    /// spot price times `A / (A - S)`, where `A` is the same `SubnetAlphaIn` reserve the spot
    /// price uses and `S` is the alpha the shorts owe. Since spot is `TAO / A`, the group costs
    /// `TAO × S / (A - S)`, or `TAO / (A - S)` per alpha. Every short pays that same pro-rata
    /// share of the group close. `None` when that price is undefined.
    #[must_use]
    pub fn buy_back_price(netuid: NetUid, outstanding: u64) -> Option<Price> {
        let alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
        let remaining = alpha.checked_sub(outstanding).filter(|left| *left > 0)?;
        Some(
            Self::spot_price(netuid)
                .saturating_mul(Price::saturating_from_num(alpha))
                .saturating_div(Price::saturating_from_num(remaining)),
        )
    }

    /// Advances the slow buy-back price of each subnet with open shorts by the same step
    /// as `SubnetMovingPrice`. A new average starts at the current moving price. The
    /// average holds before start_call, while dissolution is pending, and whenever buying
    /// back all owed alpha would exhaust the pool. It is removed when no shorts remain.
    pub(crate) fn update_short_settle_prices() -> Weight {
        let mut reads = 0u64;
        let mut writes = 0u64;
        for (netuid, outstanding) in SyntheticOutstanding::<T>::iter() {
            // The walk, dissolution state, old price, mechanism and moving-price seed. A
            // step that has a first-emission block adds three EMA reads, `SubnetAlphaIn`,
            // and the swap price's four. A missing first-emission block stops at its read.
            // (The mechanism is read again by the swap price.)
            reads = reads.saturating_add(5);
            if Self::is_dissolving(netuid) {
                continue;
            }
            let Some(old) = ShortSettlePrice::<T>::get(netuid) else {
                ShortSettlePrice::<T>::insert(
                    netuid,
                    pallet_subtensor::Pallet::<T>::get_moving_alpha_price(netuid),
                );
                writes = writes.saturating_add(1);
                continue;
            };
            let Some(step) = pallet_subtensor::Pallet::<T>::moving_price_step(netuid) else {
                continue;
            };
            reads = reads.saturating_add(8);
            let Some(current) = Self::buy_back_price(netuid, outstanding) else {
                continue;
            };
            let next = step.saturating_mul(current).saturating_add(
                Price::saturating_from_num(1)
                    .saturating_sub(step)
                    .saturating_mul(old),
            );
            ShortSettlePrice::<T>::insert(netuid, next);
            writes = writes.saturating_add(1);
        }
        T::DbWeight::get().reads_writes(reads, writes)
    }

    /// Records the pool of `netuid` as the pool of the start of block `now`.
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

    /// Records the pool of every live subnet at the start of block `now`, if any switch is
    /// on. The block hook calls it before anything else. Returns the number of subnets it
    /// recorded.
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
            Self::record_block_start_pool(netuid, now);
            recorded = recorded.saturating_add(1);
        }
        recorded
    }

    /// The weight of the records of a block that recorded `recorded` subnets: the three
    /// switches, and per subnet [`BLOCK_START_READS_PER_SUBNET`] reads and one write. It
    /// is the database weight of that storage access, not a measurement.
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
}
