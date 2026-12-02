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
//! An expiry closes a short like a full close, with no slippage bound: it settles the
//! accrued interest, buys `q` back from the proceeds and then the collateral, burns it and
//! refunds the rest. If the proceeds and collateral cannot buy all of `q`, it is handled like
//! a default: what they buy is burned and the rest of `q` moves to `ResidualAlpha`.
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

    /// Closes one expired short: settles its interest, buys back what its proceeds and
    /// collateral can, up to `q`, burns it, moves any rest of `q` to `ResidualAlpha`, refunds
    /// what is left of custody and removes the position.
    fn expire_short(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: Position<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) {
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        let sums = Self::debt_sums(netuid, now, lending);
        Self::settle_interest(netuid, who, &mut pos, &custody, &sums, lending);
        let funds = pos.proceeds.saturating_add(pos.collateral);
        let (alpha_bought, tao_spent, refund) = Self::buy_back(netuid, who, &custody, pos.q, funds);
        let residual_alpha = pos.q.saturating_sub(alpha_bought);
        Self::retire(netuid, who, &pos, residual_alpha);
        Self::deposit_event(Event::ShortExpired {
            who: who.clone(),
            netuid,
            alpha_bought,
            tao_spent,
            refund,
            residual_alpha,
        });
    }
}
