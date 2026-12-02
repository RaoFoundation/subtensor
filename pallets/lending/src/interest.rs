//! Scheduled interest charges and the default.
//!
//! Every open short of a live subnet has one entry in `Due`, at its `charge_at`.
//! `on_initialize` drains the buckets up to the current block in order, at most
//! `max_charges_per_block` charges per block; `NextDue` is the first bucket not yet drained,
//! so a backlog carries over. A charge accrues the position to the current block at the rate
//! it reads from the position then (`types::Position::accrue_to`), takes `min(due, C)` from
//! the collateral and burns it.
//!
//! The grid. A position is charged at `opened_at + n * charge_interval_blocks`, with the
//! interval live at the charge. After a charge at `now` the next one is the first grid block
//! after `now`, so a charge that ran late rejoins the grid instead of drifting, and a change
//! of the interval applies from each position's next charge.
//!
//! The default. A scheduled charge is the only place a short defaults: when it leaves the
//! collateral at zero with interest still due. The proceeds buy the minted alpha back, up to
//! `q`, and the alpha bought is burned; what the proceeds could not buy moves to
//! `ResidualAlpha`; TAO the buy-back did not spend goes back to the holder; the unpaid
//! interest is forgiven. A touch (top-up, close) never defaults a position.
//!
//! A short of a subnet being dissolved has no scheduled charge and no default: its entry is
//! dropped when it comes due and the dissolution settles the short, with its interest.

use alloc::vec::Vec;
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::traits::{One, Saturating};
use subtensor_runtime_common::NetUid;

use crate::{
    Config, Due, Event, LendingParamsStore, NextDue, Pallet, Positions, TotalPositions,
    params::LendingParams,
};

/// What one `collect_due` did, for the weight of `on_initialize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Collected {
    /// `Due` entries taken: the charges run, the defaulting ones and the dropped entries of
    /// dissolving subnets included.
    pub charges: u32,
    /// `Due` buckets read.
    pub buckets: u32,
    /// Charges that ended in a default.
    pub defaults: u32,
}

/// `Due` buckets `on_initialize` visits per block. The cursor moves at most this far per
/// block, so catching up after a backlog costs a bounded number of bucket reads.
pub const MAX_DUE_BUCKETS_PER_BLOCK: u32 = 64;

impl<T: Config> Pallet<T> {
    /// Adds the `Due` entry of a short at `at` and keeps `NextDue` at or before it.
    pub(crate) fn schedule_charge(netuid: NetUid, who: &T::AccountId, at: BlockNumberFor<T>) {
        Due::<T>::insert(at, (netuid, who.clone()), ());
        NextDue::<T>::mutate(|next| {
            if next.is_none_or(|block| at < block) {
                *next = Some(at);
            }
        });
    }

    /// Runs the scheduled charges due at or before `now`, oldest bucket first. It stops at
    /// `max_charges_per_block` entries or [`MAX_DUE_BUCKETS_PER_BLOCK`] buckets; `NextDue`
    /// keeps the place for the next block. A default is part of its charge, so the same
    /// budget bounds the defaults of a block.
    pub(crate) fn collect_due(now: BlockNumberFor<T>) -> Collected {
        let Some(mut cursor) = NextDue::<T>::get() else {
            return Collected::default();
        };
        if cursor > now {
            return Collected::default();
        }
        let lending = LendingParamsStore::<T>::get();
        let budget = Self::work_budgets().max_charges_per_block;
        let mut collected = Collected::default();
        for _ in 0..MAX_DUE_BUCKETS_PER_BLOCK {
            if cursor > now {
                break;
            }
            collected.buckets = collected.buckets.saturating_add(1);
            let room =
                usize::try_from(budget.saturating_sub(collected.charges)).unwrap_or(usize::MAX);
            let entries: Vec<_> = Due::<T>::iter_key_prefix(cursor).take(room).collect();
            for (netuid, who) in entries {
                Due::<T>::remove(cursor, (netuid, who.clone()));
                if Self::charge_due(netuid, &who, now, &lending) {
                    collected.defaults = collected.defaults.saturating_add(1);
                }
                collected.charges = collected.charges.saturating_add(1);
            }
            if collected.charges >= budget {
                // The bucket may hold more: the next block resumes here.
                break;
            }
            cursor = cursor.saturating_add(One::one());
        }
        if TotalPositions::<T>::get() == 0 {
            NextDue::<T>::kill();
        } else {
            NextDue::<T>::put(cursor);
        }
        collected
    }

    /// Charges one short whose `Due` entry was just taken, and schedules its next charge or
    /// defaults it. Returns whether it defaulted. Nothing here can fail.
    pub(crate) fn charge_due(
        netuid: NetUid,
        who: &T::AccountId,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> bool {
        let Some(mut pos) = Positions::<T>::get(netuid, who) else {
            return false;
        };
        if Self::is_dissolving(netuid) {
            // The dissolution settles this short and charges its interest then.
            return false;
        }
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
        if pos.collateral == 0 && pos.accrual.due > 0 {
            Self::default_short(netuid, who, &pos, &custody);
            return true;
        }
        pos.charge_at = Self::grid_block(pos.opened_at, now, lending.charge_interval_blocks);
        Positions::<T>::insert(netuid, who, pos);
        Self::schedule_charge(netuid, who, pos.charge_at);
        false
    }

    /// Defaults a short whose scheduled charge left its collateral at zero with interest
    /// still due: buys back what its proceeds can, up to `q`, burns it, moves the rest of `q`
    /// to `ResidualAlpha`, refunds the TAO the buy-back did not spend and removes the
    /// position. The unpaid interest is forgiven with it.
    fn default_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &crate::types::Position<BlockNumberFor<T>>,
        custody: &T::AccountId,
    ) {
        let (alpha_bought, tao_spent, _) =
            Self::buy_back(netuid, who, custody, pos.q, pos.proceeds);
        let residual_alpha = pos.q.saturating_sub(alpha_bought);
        Self::retire(netuid, who, pos, residual_alpha);
        Self::deposit_event(Event::ShortDefaulted {
            who: who.clone(),
            netuid,
            alpha_bought,
            tao_spent,
            residual_alpha,
        });
    }
}
