//! The debt index, scheduled interest charges and the default.
//!
//! Accrual. A short owes interest for every block on its debt value at that block's spot
//! price, `q * spot_b`, at that block's rate `min(cap, base_b * max(1, u_b))` with
//! `u_b = q * spot_b / (C + P)` and `base_b = min(max(apr, y_b + m), cap)`. No short is
//! visited per block. Each subnet with open shorts has a debt index (`DebtIndexes`): three
//! running sums of per-block terms that do not depend on any position (`math::DebtSums`).
//! `on_initialize` reads the subnet's spot price and base rate once per block and adds one
//! term to each sum: the only per-block work, and it is per subnet. A position keeps the
//! sums it last accrued to. Its interest over the blocks since is a function of its `q`,
//! its `C + P` and the difference of the sums (`math::accrue`), so a charge or a touch costs
//! the same after one block as after a thousand.
//!
//! The index is stepped before anything else in a block reads it, so a short opened in a
//! block starts to accrue with the next block, and a short that ends in a block has paid
//! for that block. A subnet gets its index with its first short and loses it with its last.
//!
//! Charges. Every open short of a live subnet has one entry in `Due`, at its `charge_at`.
//! `on_initialize` drains the buckets up to the current block in order, at most
//! `max_charges_per_block` charges per block; `NextDue` is the first bucket not yet drained,
//! so a backlog carries over. A charge accrues the position to the current block
//! (`types::Position::accrue_to`), takes `min(due, C)` from the collateral and burns it.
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
//! dropped when it comes due and the dissolution settles the short, with its interest. The
//! subnet's index keeps stepping until the first step of that settlement, which takes it.

use alloc::vec::Vec;
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::{
    SaturatedConversion,
    traits::{One, Saturating},
};
use subtensor_runtime_common::NetUid;

use crate::{
    Config, DebtIndexes, Due, Event, LendingParamsStore, NextDue, Pallet, Positions,
    TotalPositions, math::DebtSums, params::LendingParams, types::DebtIndex,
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
    /// Adds the blocks since its last step to the debt index of every subnet with open
    /// shorts: one block, on a running chain. Returns the number of indexes.
    pub(crate) fn step_debt_indexes(now: BlockNumberFor<T>) -> u32 {
        let indexes: Vec<_> = DebtIndexes::<T>::iter().collect();
        if indexes.is_empty() {
            return 0;
        }
        let lending = LendingParamsStore::<T>::get();
        let mut stepped = 0u32;
        for (netuid, index) in indexes {
            Self::step_debt_index(netuid, index, now, &lending);
            stepped = stepped.saturating_add(1);
        }
        stepped
    }

    /// Brings one debt index up to `now` and returns its sums. Every block it had not
    /// counted is added at the spot price and the base rate read now: on a running chain
    /// that is this block alone, added by `on_initialize`, and a later call in the block
    /// adds nothing.
    fn step_debt_index(
        netuid: NetUid,
        mut index: DebtIndex<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtSums {
        let blocks: u64 = now.saturating_sub(index.at).saturated_into();
        if blocks > 0 {
            index.sums.step(
                Self::spot_price(netuid),
                Self::base_rate_bps(netuid, lending),
                lending.rate_cap_bps,
                blocks,
            );
            index.at = now;
            DebtIndexes::<T>::insert(netuid, index);
        }
        index.sums
    }

    /// The debt sums of `netuid` up to `now`: what a position of the subnet accrues to.
    pub(crate) fn debt_sums(
        netuid: NetUid,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtSums {
        DebtIndexes::<T>::get(netuid).map_or_else(DebtSums::default, |index| {
            Self::step_debt_index(netuid, index, now, lending)
        })
    }

    /// The debt sums a short opened at `now` starts from. Starts the subnet's index if this
    /// is its first short.
    pub(crate) fn open_debt_index(
        netuid: NetUid,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtSums {
        match DebtIndexes::<T>::get(netuid) {
            Some(index) => Self::step_debt_index(netuid, index, now, lending),
            None => {
                let sums = DebtSums::default();
                DebtIndexes::<T>::insert(netuid, DebtIndex { sums, at: now });
                sums
            }
        }
    }

    /// Ends the debt index of `netuid` at `now` and returns its sums: nothing accrues on the
    /// subnet after them.
    pub(crate) fn close_debt_index(
        netuid: NetUid,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtSums {
        let sums = Self::debt_sums(netuid, now, lending);
        DebtIndexes::<T>::remove(netuid);
        sums
    }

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
        let sums = Self::debt_sums(netuid, now, lending);
        Self::settle_interest(netuid, who, &mut pos, &custody, &sums, lending);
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
