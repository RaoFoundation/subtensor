//! The maximum duration of a position and what the chain does when it is reached.
//!
//! Nothing ends a position before `opened_at + max_short_duration_blocks`, for a short,
//! or `opened_at + max_long_duration_blocks`, for a long of either kind. From that block
//! the position is in its end window, one day at most, and the chain ends it at a random
//! block of that window, decided at that block (`schedule`). No one knows the block ahead
//! of time, so no one can move the price for it. A holder that wants a price bound closes
//! the position itself before the window starts. The durations are read when the hook
//! runs: raising one moves the windows of open positions later, and lowering one moves
//! them earlier, so older positions can end at once.
//!
//! The ends of a block are one queue across shorts and longs: the positions that fire in
//! the block, oldest set of opening blocks first, and of one set the shorts first
//! ([`Pallet::expire_due`]). Neither side goes first.
//!
//! An end closes a short as its holder's close does, with no slippage bound: it settles
//! the accrued interest, buys all of `q` back from the proceeds and then the collateral,
//! burns it and refunds the rest. The close is all or nothing. No part of `q` is written
//! off at an end.
//!
//! A short the chain cannot close in full stays open and becomes overdue. Its interest up
//! to that block is charged at its own rate, and from the next block it accrues at the
//! rate cap. Its entry of the end lane is gone: the chain tries the full close again at
//! each of its interest charges (`interest`), once in every charge window, at a random
//! block, and within `max_charges_per_block`, after the charge. The short ends when a
//! close goes through, when its holder closes it, or when a charge leaves its collateral
//! at zero with interest still due: then it defaults as any short does.
//!
//! An end defaults a long (`longs`): its accrued interest is charged first, and the chain
//! does not take the lifted TAO from the holder.
//!
//! At most `max_expiries_per_block` ends run per block, of both sides together; the rest
//! fire first in the next block. A position of a subnet being dissolved is skipped: its
//! entry is dropped and the dissolution settles it.

use alloc::vec::Vec;
use frame_system::pallet_prelude::BlockNumberFor;
use subtensor_runtime_common::NetUid;

use crate::{
    Config, Event, LendingParamsStore, LongParamsStore, LongPositions, Pallet, Positions,
    ShortParamsStore,
    params::LendingParams,
    positions::CloseBy,
    schedule::{FiredEntry, Lane},
    types::{Position, Side},
};

/// What one `expire_due` took from the end lanes, for the weight of `on_initialize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Expired {
    /// Ends of shorts taken, the dropped entries of dissolving subnets included.
    pub shorts: u32,
    /// Ends of longs taken, counted the same way.
    pub longs: u32,
    /// `Schedule` keys the walks read.
    pub reads: u32,
}

impl Expired {
    /// Ends taken, of both sides: what the per-block budget counts.
    #[must_use]
    pub fn taken(&self) -> u32 {
        self.shorts.saturating_add(self.longs)
    }
}

impl<T: Config> Pallet<T> {
    /// The maximum duration of a position of `side` in force now, in blocks.
    #[must_use]
    pub fn max_duration_blocks(side: Side) -> u32 {
        match side {
            Side::Short => ShortParamsStore::<T>::get().max_short_duration_blocks,
            Side::Long | Side::BuyLong => LongParamsStore::<T>::get().max_long_duration_blocks,
        }
    }

    /// The block from which the chain ends a short opened at `opened_at`, under the
    /// duration in force now: the first block of its end window ([`Self::ends_from`]).
    #[must_use]
    pub fn expires_at(opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        Self::ends_from(Side::Short, opened_at)
    }

    /// The block from which the chain ends a long of either kind opened at `opened_at`,
    /// under the duration in force now: the first block of its end window
    /// ([`Self::ends_from`]).
    #[must_use]
    pub fn long_expires_at(opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        Self::ends_from(Side::Long, opened_at)
    }

    /// Ends the positions whose end fires at `now`, shorts and longs as one queue, oldest
    /// set of opening blocks first and of one set the shorts first, and returns what it
    /// took: at most `max_expiries_per_block`. The positions of an arc that the budget
    /// did not reach fire first in the next block. Nothing here can fail.
    pub(crate) fn expire_due(now: BlockNumberFor<T>) -> Expired {
        let budget = Self::work_budgets().max_expiries_per_block;
        let most = usize::try_from(budget).unwrap_or(usize::MAX);
        let shorts = Self::fired(Lane::ShortEnd, now, budget);
        let longs = Self::fired(Lane::LongEnd, now, budget);
        let mut expired = Expired {
            reads: shorts.reads.saturating_add(longs.reads),
            ..Default::default()
        };
        // One queue. Each lane is in the order of its sets, so the stable sort keeps the
        // order of each lane, and what is taken of a lane is its start.
        let mut queue: Vec<(Lane, FiredEntry<T::AccountId>)> = shorts
            .entries
            .into_iter()
            .map(|entry| (Lane::ShortEnd, entry))
            .chain(
                longs
                    .entries
                    .into_iter()
                    .map(|entry| (Lane::LongEnd, entry)),
            )
            .collect();
        queue.sort_by_key(|(_, entry)| entry.window);
        // The first position of each lane that the budget did not reach: the rest of its
        // arc fires first in the next block.
        let first_left = |lane: Lane| {
            queue
                .iter()
                .skip(most)
                .find(|(of, _)| *of == lane)
                .map(|(_, entry)| entry.rest)
        };
        Self::carry(
            Lane::ShortEnd,
            first_left(Lane::ShortEnd).unwrap_or(shorts.cut),
        );
        Self::carry(
            Lane::LongEnd,
            first_left(Lane::LongEnd).unwrap_or(longs.cut),
        );
        queue.truncate(most);
        if queue.is_empty() {
            return expired;
        }
        let lending = LendingParamsStore::<T>::get();
        for (lane, entry) in queue {
            let FiredEntry {
                window,
                side,
                netuid,
                ref who,
                ..
            } = entry;
            match side {
                Side::Short => expired.shorts = expired.shorts.saturating_add(1),
                Side::Long | Side::BuyLong => expired.longs = expired.longs.saturating_add(1),
            }
            if Self::is_dissolving(netuid) {
                // The dissolution settles this position.
                Self::take_fired(lane, &entry);
                continue;
            }
            // The entry is of this position, and the position's own window has started:
            // a position of a set starts later than the set does.
            let is_due = |opened_at: BlockNumberFor<T>| {
                Self::end_set(opened_at) == window && Self::ends_from(side, opened_at) <= now
            };
            match side {
                Side::Short => {
                    if let Some(pos) = Positions::<T>::get(netuid, who)
                        && is_due(pos.opened_at)
                    {
                        Self::take_fired(lane, &entry);
                        Self::expire_short(netuid, who, pos, now, &lending);
                    }
                }
                Side::Long => {
                    if let Some(pos) = LongPositions::<T>::get(netuid, who)
                        && is_due(pos.opened_at)
                    {
                        Self::take_fired(lane, &entry);
                        Self::expire_long(netuid, who, pos, now, &lending);
                    }
                }
                Side::BuyLong => {
                    if let Some(pos) = crate::BuyLongPositions::<T>::get(netuid, who)
                        && is_due(pos.opened_at)
                    {
                        Self::take_fired(lane, &entry);
                        Self::expire_buy_long(netuid, who, pos, now, &lending);
                    }
                }
            }
        }
        expired
    }

    /// Closes one expired short in full, as its holder's close does and with no slippage
    /// bound. If the close fails, for any reason, nothing of it is left and the short
    /// becomes overdue ([`Self::mark_overdue`]).
    fn expire_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: Position<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) {
        if Self::retry_close(netuid, who) {
            return;
        }
        Self::mark_overdue(netuid, who, pos, now, lending);
    }

    /// The chain's full close of a short that has reached its maximum duration: all of `q`
    /// or nothing, with no slippage bound. A close that fails leaves nothing behind.
    /// Returns whether the short was closed.
    pub(crate) fn retry_close(netuid: NetUid, who: &T::AccountId) -> bool {
        Self::do_close_short(who, netuid, u64::MAX, CloseBy::Chain).is_ok()
    }

    /// Makes a short the chain could not close at its end overdue. Its interest up to
    /// `now` is charged at its own rate first, so the rate cap applies from the next block
    /// and to no block before the expiry. The short keeps its scheduled charge, where the
    /// chain tries the close again. It does not default here: only a scheduled charge
    /// defaults a short.
    fn mark_overdue(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: Position<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) {
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        let sums = Self::debt_sums(netuid, now, lending);
        Self::settle_interest(netuid, who, &mut pos, &custody, &sums, lending);
        pos.overdue = true;
        Positions::<T>::insert(netuid, who, pos);
        Self::deposit_event(Event::ShortOverdue {
            who: who.clone(),
            netuid,
        });
    }
}
