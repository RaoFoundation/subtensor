//! The maximum duration of a short and its automatic close.
//!
//! A short expires at `opened_at + max_short_duration_blocks`, read with the parameter live
//! at the check: raising it extends open shorts, and lowering it makes older shorts overdue
//! at once. `Expiries` indexes every open short of a live subnet by its opening block, in
//! big-endian bytes, so iterating the index visits the shorts oldest first. Every short has
//! the same duration, so that is also the order of expiry: `on_initialize` reads the index
//! from its start and stops at the first short that is not due.
//!
//! An expiry closes the short like a full close, with no slippage bound: it settles the
//! accrued interest, buys `q` back from the proceeds and then the collateral, burns it and
//! refunds the rest. If the proceeds and collateral cannot buy all of `q`, it is handled like
//! a default: what they buy is burned and the rest of `q` moves to `ResidualAlpha`.
//!
//! At most `max_expiries_per_block` index entries are taken per block; the rest carry over.
//! A short of a subnet being dissolved is skipped: its index entry is dropped and the
//! dissolution settles it.

use alloc::vec::Vec;
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::SaturatedConversion;
use subtensor_runtime_common::NetUid;

use crate::{
    Config, Event, Expiries, LendingParamsStore, Pallet, Positions, ShortParamsStore,
    params::LendingParams, types::Position,
};

/// A block number as the first key of the expiry index: its big-endian bytes, so the index
/// iterates in block order.
pub type BlockKey = [u8; 8];

impl<T: Config> Pallet<T> {
    /// The expiry-index key of a block.
    #[must_use]
    pub fn block_key(block: BlockNumberFor<T>) -> BlockKey {
        let block: u64 = block.saturated_into();
        block.to_be_bytes()
    }

    /// The block at which a short opened at `opened_at` expires, under the duration in force
    /// now.
    #[must_use]
    pub fn expires_at(opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        let opened: u64 = opened_at.saturated_into();
        opened
            .saturating_add(u64::from(
                ShortParamsStore::<T>::get().max_short_duration_blocks,
            ))
            .saturated_into()
    }

    /// Closes the shorts that have reached their maximum duration, oldest first, and returns
    /// the number of index entries it took. It stops at the first short that is not due and
    /// at `max_expiries_per_block` entries. Nothing here can fail.
    pub(crate) fn expire_due(now: BlockNumberFor<T>) -> u32 {
        let now_blocks: u64 = now.saturated_into();
        let duration = u64::from(ShortParamsStore::<T>::get().max_short_duration_blocks);
        let budget =
            usize::try_from(Self::work_budgets().max_expiries_per_block).unwrap_or(usize::MAX);
        let due: Vec<_> = Expiries::<T>::iter_keys()
            .take(budget)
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
            Expiries::<T>::remove((opened, netuid, who.clone()));
            taken = taken.saturating_add(1);
            if Self::is_dissolving(netuid) {
                // The dissolution settles this short.
                continue;
            }
            if let Some(pos) = Positions::<T>::get(netuid, &who)
                && Self::block_key(pos.opened_at) == opened
            {
                Self::expire_short(netuid, &who, pos, now, &lending);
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
        Self::settle_interest(
            netuid,
            who,
            &mut pos,
            &custody,
            now,
            Self::slow_price(netuid),
            lending,
        );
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
