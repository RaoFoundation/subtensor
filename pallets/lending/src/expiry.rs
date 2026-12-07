//! The maximum duration of a long and what the chain does when it is reached. A short has
//! no maximum duration: it ends only by its holder's close, a default at a scheduled charge
//! or the dissolution of its subnet.
//!
//! Nothing ends a long of either kind before `opened_at + max_long_duration_blocks`. From
//! that block the long is in its end window, one day at most, and the chain ends it at a
//! random block of that window, decided at that block (`schedule`). No one knows the block
//! ahead of time, so no one can move the price for it. A holder that wants a price bound
//! closes the long itself before the window starts. The duration is read when the hook
//! runs: raising it moves the windows of open longs later, and lowering it moves them
//! earlier, so older longs can end at once.
//!
//! The ends of a block are the longs that fire in it, oldest set of opening blocks first
//! ([`Pallet::expire_due`]).
//!
//! An end defaults a long (`longs`): its accrued interest is charged first, and the chain
//! does not take the lifted TAO from the holder.
//!
//! There is no per-block budget: every end that fires at a block runs in that block. A long
//! of a subnet being dissolved is skipped: its entry is dropped and the dissolution settles
//! it.

use frame_system::pallet_prelude::BlockNumberFor;

use crate::{
    BuyLongPositions, Config, LendingParamsStore, LongParamsStore, LongPositions, Pallet,
    schedule::{FiredEntry, Lane},
    types::Side,
};

/// What one `expire_due` took from the end lane, for the weight of `on_initialize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Expired {
    /// Ends of longs taken, the dropped entries of dissolving subnets included.
    pub longs: u32,
    /// `Schedule` keys the walk read.
    pub reads: u32,
}

impl<T: Config> Pallet<T> {
    /// The maximum duration of a long of either kind in force now, in blocks.
    #[must_use]
    pub fn max_long_duration_blocks() -> u32 {
        LongParamsStore::<T>::get().max_long_duration_blocks
    }

    /// The block from which the chain ends a long of either kind opened at `opened_at`,
    /// under the duration in force now: the first block of its end window
    /// ([`Self::ends_from`]).
    #[must_use]
    pub fn long_expires_at(opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        Self::ends_from(opened_at)
    }

    /// Ends the longs whose end fires at `now`, oldest set of opening blocks first, and
    /// returns what it took: every end that fires, with no budget. Nothing here can fail.
    pub(crate) fn expire_due(now: BlockNumberFor<T>) -> Expired {
        let fired = Self::fired(Lane::LongEnd, now);
        let mut expired = Expired {
            reads: fired.reads,
            ..Default::default()
        };
        if fired.entries.is_empty() {
            return expired;
        }
        let lending = LendingParamsStore::<T>::get();
        for entry in fired.entries {
            let FiredEntry {
                window,
                side,
                netuid,
                ref who,
                ..
            } = entry;
            expired.longs = expired.longs.saturating_add(1);
            if Self::is_dissolving(netuid) {
                // The dissolution settles this long.
                Self::take_fired(Lane::LongEnd, &entry);
                continue;
            }
            // The entry is of this long, and the long's own window has started: a long of
            // a set starts later than the set does.
            let is_due = |opened_at: BlockNumberFor<T>| {
                Self::end_set(opened_at) == window && Self::ends_from(opened_at) <= now
            };
            match side {
                Side::Short => {}
                Side::Long => {
                    if let Some(pos) = LongPositions::<T>::get(netuid, who)
                        && is_due(pos.opened_at)
                    {
                        Self::take_fired(Lane::LongEnd, &entry);
                        Self::expire_long(netuid, who, pos, now, &lending);
                    }
                }
                Side::BuyLong => {
                    if let Some(pos) = BuyLongPositions::<T>::get(netuid, who)
                        && is_due(pos.opened_at)
                    {
                        Self::take_fired(Lane::LongEnd, &entry);
                        Self::expire_buy_long(netuid, who, pos, now, &lending);
                    }
                }
            }
        }
        expired
    }
}
