//! The maximum duration of a position and what the chain does when it is reached.
//!
//! A short expires at `opened_at + max_short_duration_blocks` and a long at
//! `opened_at + max_long_duration_blocks`, each read with the parameter live at the check:
//! raising it extends open positions, and lowering it makes older positions overdue at once.
//! `Expiries` indexes every open position of a live subnet by its side and then by its
//! opening block, in big-endian bytes, so iterating one side of the index visits its
//! positions oldest first. Every position of a side has the same duration, so that is also
//! the order of expiry: `on_initialize` reads each side from its start and stops at the first
//! position that is not due.
//!
//! An expiry closes a short as its holder's close does, with no slippage bound: it settles
//! the accrued interest, buys all of `q` back from the proceeds and then the collateral,
//! burns it and refunds the rest. The close is all or nothing. No part of `q` is written
//! off at an expiry.
//!
//! A short the chain cannot close in full stays open and becomes overdue. Its interest up
//! to that block is charged at its own rate, and from the next block it accrues at the
//! rate cap. Its entry in the expiry index is gone: the chain tries the full close again
//! at each of its scheduled interest charges (`interest`), every `charge_interval_blocks`
//! on its own grid and within `max_charges_per_block`, after the charge. The short ends
//! when a close goes through, when its holder closes it, or when a scheduled charge leaves
//! its collateral at zero with interest still due: then it defaults as any short does.
//!
//! An expiry defaults a long (`longs`): its accrued interest is charged first, and the chain
//! does not take the lifted TAO from the holder.
//!
//! At most `max_expiries_per_block` index entries are taken per block, the shorts' first and
//! the longs' in what is left of the budget; the rest carry over. A position of a subnet
//! being dissolved is skipped: its index entry is dropped and the dissolution settles it.

use alloc::vec::Vec;
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::SaturatedConversion;
use subtensor_runtime_common::NetUid;

use crate::{
    Config, Event, Expiries, LendingParamsStore, LongParamsStore, LongPositions, Pallet, Positions,
    ShortParamsStore,
    params::LendingParams,
    positions::CloseBy,
    types::{Position, Side},
};

/// A block number as a key of the expiry index: its big-endian bytes, so the index iterates
/// in block order.
pub type BlockKey = [u8; 8];

/// What one `expire_due` took from the expiry index, for the weight of `on_initialize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Expired {
    /// Index entries of shorts taken, the dropped entries of dissolving subnets included.
    pub shorts: u32,
    /// Index entries of longs taken, counted the same way.
    pub longs: u32,
}

impl Expired {
    /// Index entries taken, of both sides: what the per-block budget counts.
    #[must_use]
    pub fn taken(&self) -> u32 {
        self.shorts.saturating_add(self.longs)
    }
}

impl<T: Config> Pallet<T> {
    /// The expiry-index key of a block.
    #[must_use]
    pub fn block_key(block: BlockNumberFor<T>) -> BlockKey {
        let block: u64 = block.saturated_into();
        block.to_be_bytes()
    }

    /// The maximum duration of a position of `side` in force now, in blocks.
    #[must_use]
    pub fn max_duration_blocks(side: Side) -> u32 {
        match side {
            Side::Short => ShortParamsStore::<T>::get().max_short_duration_blocks,
            Side::Long => LongParamsStore::<T>::get().max_long_duration_blocks,
        }
    }

    /// The block at which a short opened at `opened_at` expires, under the duration in force
    /// now.
    #[must_use]
    pub fn expires_at(opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        Self::side_expires_at(Side::Short, opened_at)
    }

    /// The block at which a long opened at `opened_at` expires, under the duration in force
    /// now.
    #[must_use]
    pub fn long_expires_at(opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        Self::side_expires_at(Side::Long, opened_at)
    }

    fn side_expires_at(side: Side, opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        let opened: u64 = opened_at.saturated_into();
        opened
            .saturating_add(u64::from(Self::max_duration_blocks(side)))
            .saturated_into()
    }

    /// Ends the positions that have reached their maximum duration, the shorts first and
    /// then the longs, each side oldest first, and returns the index entries it took. Each
    /// side stops at its first position that is not due; both stop at
    /// `max_expiries_per_block` entries together. Nothing here can fail.
    pub(crate) fn expire_due(now: BlockNumberFor<T>) -> Expired {
        let budget = Self::work_budgets().max_expiries_per_block;
        let shorts = Self::expire_side(Side::Short, now, budget);
        let longs = Self::expire_side(Side::Long, now, budget.saturating_sub(shorts));
        Expired { shorts, longs }
    }

    /// Takes the due entries of one side of the expiry index, at most `budget`, and ends
    /// their positions. Returns the number of entries taken.
    fn expire_side(side: Side, now: BlockNumberFor<T>, budget: u32) -> u32 {
        let now_blocks: u64 = now.saturated_into();
        let duration = u64::from(Self::max_duration_blocks(side));
        let due: Vec<_> = Expiries::<T>::iter_key_prefix((side,))
            .take(usize::try_from(budget).unwrap_or(usize::MAX))
            .take_while(|(opened, _, _)| {
                u64::from_be_bytes(*opened).saturating_add(duration) <= now_blocks
            })
            .collect();
        if due.is_empty() {
            return 0;
        }
        let lending = LendingParamsStore::<T>::get();
        let mut taken = 0u32;
        for (opened, netuid, who) in due {
            Expiries::<T>::remove((side, opened, netuid, who.clone()));
            taken = taken.saturating_add(1);
            if Self::is_dissolving(netuid) {
                // The dissolution settles this position.
                continue;
            }
            match side {
                Side::Short => {
                    if let Some(pos) = Positions::<T>::get(netuid, &who)
                        && Self::block_key(pos.opened_at) == opened
                    {
                        Self::expire_short(netuid, &who, pos, now, &lending);
                    }
                }
                Side::Long => {
                    if let Some(pos) = LongPositions::<T>::get(netuid, &who)
                        && Self::block_key(pos.opened_at) == opened
                    {
                        Self::expire_long(netuid, &who, pos, now, &lending);
                    }
                }
            }
        }
        taken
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

    /// Makes a short the chain could not close at its expiry overdue. Its interest up to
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
