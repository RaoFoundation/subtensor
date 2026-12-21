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
//! burns it (or returns it with `L` for a lift-funded short) and refunds the rest. The
//! close is all or nothing when it can fill.
//!
//! A short the chain cannot close in full is force-settled in that same block: interest
//! is charged, the proceeds and remaining collateral buy back as much of `q` as they can
//! (the default path: a minted short burns what it bought and writes the rest to
//! `ResidualAlpha`; a lift-funded short returns the bought alpha and `L` to the pool),
//! and the position is removed. The holder gets nothing. There is no overdue state and no
//! later retry.
//!
//! An end defaults a long (`longs`): its accrued interest is charged first, and the chain
//! does not take the lifted TAO from the holder.
//!
//! There is no per-block budget: every end that fires at a block runs in that block, of
//! both sides. A position of a subnet being dissolved is skipped: its entry is dropped and
//! the dissolution settles it.

use alloc::vec::Vec;
use frame_support::weights::Weight;
use frame_system::pallet_prelude::BlockNumberFor;
use subtensor_runtime_common::NetUid;

use crate::{
    Config, LendingParamsStore, LongParamsStore, LongPositions, Pallet, Positions,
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
    /// Basket-flush weight from root-stake draws during short force-settles.
    pub flush_weight: Weight,
}

impl Expired {
    /// Ends taken, of both sides.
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

    /// Unbounded test/benchmark helper calling [`Self::expire_due_bounded`].
    #[cfg(any(test, feature = "runtime-benchmarks"))]
    pub(crate) fn expire_due(now: BlockNumberFor<T>) -> Expired {
        Self::expire_due_bounded(now, Weight::MAX, usize::MAX)
    }

    /// Ends the positions whose end fires at `now`, shorts and longs as one queue, oldest
    /// set of opening blocks first and of one set the shorts first, bounded by
    /// `weight_budget` and `max_actions`. Any remaining due entries stay in `Schedule`
    /// and continue on subsequent blocks. Nothing here can fail.
    pub(crate) fn expire_due_bounded(
        now: BlockNumberFor<T>,
        weight_budget: Weight,
        max_actions: usize,
    ) -> Expired {
        if max_actions == 0 {
            return Expired::default();
        }
        let shorts = Self::fired_bounded(Lane::ShortEnd, now, max_actions);
        let longs = Self::fired_bounded(Lane::LongEnd, now, max_actions);
        let mut expired = Expired {
            reads: shorts.reads.saturating_add(longs.reads),
            ..Default::default()
        };
        // One queue. Each lane is in the order of its sets, and the stable sort keeps the
        // order of each lane.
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
        if queue.is_empty() {
            return expired;
        }
        let part = |count: u32, weight: fn(u32) -> Weight| {
            if count == 0 {
                Weight::zero()
            } else {
                weight(count)
            }
        };
        let reads_weight = Self::schedule_reads_weight(expired.reads);
        let lending = LendingParamsStore::<T>::get();
        let mut actions = 0usize;
        for (lane, entry) in queue {
            if actions >= max_actions {
                break;
            }
            let FiredEntry {
                window,
                side,
                netuid,
                ref who,
                ..
            } = entry;
            let (next_shorts, next_longs) = match side {
                Side::Short => (expired.shorts.saturating_add(1), expired.longs),
                Side::Long | Side::BuyLong => (expired.shorts, expired.longs.saturating_add(1)),
            };
            let candidate_weight = reads_weight
                .saturating_add(part(next_shorts, Self::short_expiries_weight))
                .saturating_add(part(next_longs, Self::long_expiries_weight))
                .saturating_add(expired.flush_weight);
            if actions > 0 && !candidate_weight.all_lte(weight_budget) {
                break;
            }
            expired.shorts = next_shorts;
            expired.longs = next_longs;
            actions = actions.saturating_add(1);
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
                Side::Short => match Positions::<T>::get(netuid, who) {
                    Some(pos) if is_due(pos.opened_at) => {
                        Self::take_fired(lane, &entry);
                        expired.flush_weight = expired
                            .flush_weight
                            .saturating_add(Self::expire_short(netuid, who, pos, now, &lending));
                    }
                    // Position already gone: drop the orphan end row (and its ticket).
                    None => Self::take_fired(lane, &entry),
                    Some(_) => {}
                },
                Side::Long => match LongPositions::<T>::get(netuid, who) {
                    Some(pos) if is_due(pos.opened_at) => {
                        Self::take_fired(lane, &entry);
                        Self::expire_long(netuid, who, pos, now, &lending);
                    }
                    None => Self::take_fired(lane, &entry),
                    Some(_) => {}
                },
                Side::BuyLong => match crate::BuyLongPositions::<T>::get(netuid, who) {
                    Some(pos) if is_due(pos.opened_at) => {
                        Self::take_fired(lane, &entry);
                        Self::expire_buy_long(netuid, who, pos, now, &lending);
                    }
                    None => Self::take_fired(lane, &entry),
                    Some(_) => {}
                },
            }
        }
        expired
    }

    /// Closes one expired short in full, as its holder's close does and with no slippage
    /// bound. If the close fails, for any reason, the short is force-settled in this block
    /// as a default ([`Self::force_settle_short`]).
    fn expire_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: Position<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> Weight {
        if Self::retry_close(netuid, who) {
            return Weight::zero();
        }
        Self::force_settle_short(netuid, who, pos, now, lending)
    }

    /// The chain's full close of a short that has reached its maximum duration: all of `q`
    /// or nothing, with no slippage bound. A close that fails leaves nothing behind.
    /// Returns whether the short was closed.
    pub(crate) fn retry_close(netuid: NetUid, who: &T::AccountId) -> bool {
        Self::do_close_short(who, netuid, u64::MAX, CloseBy::Chain).is_ok()
    }

    /// Force-settles a short the chain could not close in full at its end: charges interest
    /// up to `now` at the short's own rate, then defaults it. The default buys back as much
    /// of `q` as the remaining proceeds and collateral can pay for, writes off the rest,
    /// and removes the position. The holder gets nothing.
    pub(crate) fn force_settle_short(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: Position<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> Weight {
        let proceeds_before = pos.proceeds;
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        let sums = Self::debt_sums(netuid, now, lending);
        let (_, settle_flush) =
            Self::settle_interest(netuid, who, &mut pos, &custody, &sums, lending);
        settle_flush.saturating_add(Self::default_short(
            netuid,
            who,
            &pos,
            &custody,
            proceeds_before,
        ))
    }
}
