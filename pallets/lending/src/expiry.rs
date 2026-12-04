//! The maximum duration of a position and what the chain does when it is reached.
//!
//! A short expires at `opened_at + max_short_duration_blocks` and a long at
//! `opened_at + max_long_duration_blocks`, each read with the parameter live at the check:
//! raising it extends open positions, and lowering it makes older positions expire at once.
//! `Expiries` indexes every open position of a live subnet by its side and then by its
//! opening block, in big-endian bytes, so iterating one side of the index visits its
//! positions oldest first. Every position of a side has the same duration, so that is also
//! the order of expiry of that side.
//!
//! The expiries of a block are one queue across shorts and longs, oldest opening block
//! first ([`Pallet::due_expiries`]): `on_initialize` reads the due entries of each side
//! from its start, puts the two lists together by opening block, and takes them in that
//! order. Neither side goes first. Of two positions opened in the same block, the short is
//! taken first.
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
//! At most `max_expiries_per_block` index entries are taken per block, of both sides
//! together; the rest carry over. A position of a subnet being dissolved is skipped: its
//! index entry is dropped and the dissolution settles it.

use alloc::vec::Vec;
use frame_support::{traits::Get, weights::Weight};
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

/// The proof size of one entry of the expiry index, in bytes: what the benchmarks count for
/// a read of `Expiries` (its largest key, 59 bytes, and the trie path to it).
pub const EXPIRY_ENTRY_PROOF_SIZE: u64 = 2_534;

/// What one `expire_due` took from the expiry index, for the weight of `on_initialize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Expired {
    /// Index entries of shorts taken, the dropped entries of dissolving subnets included.
    pub shorts: u32,
    /// Index entries of longs taken, counted the same way.
    pub longs: u32,
    /// Due index entries the queue read and left for a later block: the queue reads the
    /// due entries of each side, up to the budget, before it puts them in one order.
    pub left: u32,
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
            Side::Long | Side::BuyLong => LongParamsStore::<T>::get().max_long_duration_blocks,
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

    /// The weight of `left` due index entries that the one queue read and left for a later
    /// block: one read each. The measured weights of the expiries count the entries taken.
    #[must_use]
    pub fn left_in_queue_weight(left: u32) -> Weight {
        T::DbWeight::get()
            .reads(left.into())
            .saturating_add(Weight::from_parts(
                0,
                EXPIRY_ENTRY_PROOF_SIZE.saturating_mul(left.into()),
            ))
    }

    /// Ends the positions that have reached their maximum duration, shorts and longs as one
    /// queue, oldest opening block first, and returns the index entries it took: at most
    /// `max_expiries_per_block`. Nothing here can fail.
    pub(crate) fn expire_due(now: BlockNumberFor<T>) -> Expired {
        let budget = Self::work_budgets().max_expiries_per_block;
        let (due, left) = Self::due_expiries(now, budget);
        let mut expired = Expired {
            left,
            ..Default::default()
        };
        if due.is_empty() {
            return expired;
        }
        let lending = LendingParamsStore::<T>::get();
        for (opened, side, netuid, who) in due {
            Expiries::<T>::remove((side, opened, netuid, who.clone()));
            match side {
                Side::Short => expired.shorts = expired.shorts.saturating_add(1),
                Side::Long | Side::BuyLong => expired.longs = expired.longs.saturating_add(1),
            }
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
                Side::BuyLong => {
                    if let Some(pos) = crate::BuyLongPositions::<T>::get(netuid, &who)
                        && Self::block_key(pos.opened_at) == opened
                    {
                        Self::expire_buy_long(netuid, &who, pos, now, &lending);
                    }
                }
            }
        }
        expired
    }

    /// The index entries that are due at `now`, of both sides as one queue: oldest opening
    /// block first, at most `budget`. Each side is read from its start and stops at its
    /// first entry that is not due; a side holds its entries in the order of its expiries.
    /// The two lists are put together by opening block. For the same block the short comes
    /// first. Also returns the number of due entries it read and did not take.
    pub(crate) fn due_expiries(
        now: BlockNumberFor<T>,
        budget: u32,
    ) -> (Vec<(BlockKey, Side, NetUid, T::AccountId)>, u32) {
        let now_blocks: u64 = now.saturated_into();
        let most = usize::try_from(budget).unwrap_or(usize::MAX);
        let due_of = |side: Side| {
            let duration = u64::from(Self::max_duration_blocks(side));
            Expiries::<T>::iter_key_prefix((side,))
                .take(most)
                .take_while(move |(opened, _, _)| {
                    u64::from_be_bytes(*opened).saturating_add(duration) <= now_blocks
                })
                .map(move |(opened, netuid, who)| (opened, side, netuid, who))
        };
        let mut due: Vec<_> = due_of(Side::Short)
            .chain(due_of(Side::Long))
            .chain(due_of(Side::BuyLong))
            .collect();
        // Stable: entries of one block keep the order above, shorts before longs.
        due.sort_by_key(|(opened, _, _, _)| *opened);
        let read = due.len();
        due.truncate(most);
        let left = u32::try_from(read.saturating_sub(due.len())).unwrap_or(u32::MAX);
        (due, left)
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
