//! The debt index, scheduled interest charges and the default of a short. The interest and
//! the default of a long are in `longs`; its charges are scheduled and run here.
//!
//! Accrual. A short owes interest for every block on its debt value at that block's spot
//! price, `q * spot_b`, at that block's rate `min(cap, base_b * max(1, u_b))` with
//! `u_b = q * spot_b / (C + P)` and `base_b = min(max(apr, y_b + m), cap)`. No short is
//! visited per block. Each subnet with open shorts has a debt index (`DebtIndexes`): three
//! running sums of per-block terms that do not depend on any position (`math::DebtSums`).
//! `on_initialize` reads the subnet's spot price and base rate once per block and adds one
//! term to each sum: the only per-block work, and it is per subnet. A position keeps the
//! sums it last accrued to. Its interest over the blocks since is a function of its `q`,
//! its `C + P` and the difference of the sums (`math::accrue`), so a charge or a close costs
//! the same after one block as after a thousand.
//!
//! The index is stepped before anything else in a block reads it, so a short opened in a
//! block starts to accrue with the next block, and a short that ends in a block has paid
//! for that block. A subnet gets its index with its first position and loses it with its
//! last.
//!
//! The same index carries the sums of the longs (`math::RateSums`): the base rate and the
//! cap of every block, with no price, because a long owes interest on a fixed amount of TAO.
//! `math::accrue_long` says how a long's interest follows from them, and `longs` how the
//! long pays it from its collateral.
//!
//! Charges. Every open position of a live subnet has one entry in `Due`, at its `charge_at`,
//! keyed by its side. `on_initialize` drains the buckets up to the current block in order, at
//! most `max_charges_per_block` charges per block, shorts and longs together; `NextDue` is
//! the first bucket not yet drained, so a backlog carries over. A charge accrues the position
//! to the current block (`types::Position::accrue_to`), takes `min(due, C)` from the
//! collateral and burns it.
//!
//! The grid. A position is charged at `opened_at + n * charge_interval_blocks`, with the
//! interval live at the charge. After a charge at `now` the next one is the first grid block
//! after `now`, so a charge that ran late rejoins the grid instead of drifting, and a change
//! of the interval applies from each position's next charge.
//!
//! An overdue short (`expiry`) accrues at the rate cap. Each of its scheduled charges that
//! it can pay is followed by the chain's full close of it, tried again. If that close goes
//! through, the short has ended; if not, the short waits for its next charge.
//!
//! The default. A scheduled charge is the only place a short defaults: when it leaves the
//! collateral at zero with interest still due. No price defaults a short. The proceeds buy
//! the minted alpha back, up to `q`, with no swap fee, and the alpha bought is burned; what
//! the proceeds could not buy moves to `ResidualAlpha`; the unpaid interest is forgiven.
//! TAO the buy did not spend goes into the pool: what is left when the proceeds bought all
//! of `q`, what one buy could not take, or all of it when the pool did not take the buy.
//! Nothing goes back to the holder at a default. A close never defaults a position.
//!
//! A position of a subnet being dissolved has no scheduled charge and no default: its entry
//! is dropped when it comes due and the dissolution settles the position. That settlement
//! charges no interest: what accrued since the position's last charge is not paid. The
//! settlement drops the subnet's index.

use alloc::vec::Vec;
use frame_support::weights::Weight;
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::{
    SaturatedConversion,
    traits::{One, Saturating},
};
use subtensor_runtime_common::NetUid;

use crate::{
    Config, DebtIndexes, Due, Event, LendingParamsStore, LongLiftTotal, NextDue, Pallet, Positions,
    SyntheticOutstanding, TotalPositions, WeightInfo,
    longs::{MAX_EXPIRY_PROBES, MAX_PROBES_PER_SEARCH},
    math::{DebtSums, RateSums},
    params::LendingParams,
    types::{DebtIndex, Side},
};

/// What one `collect_due` did, for the weight of `on_initialize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Collected {
    /// `Due` entries of shorts taken: the charges run, the defaulting ones and the dropped
    /// entries of dissolving subnets included.
    pub charges: u32,
    /// `Due` entries of longs taken, counted the same way.
    pub long_charges: u32,
    /// `Due` buckets read.
    pub buckets: u32,
    /// Charges that ended in a default, of either side.
    pub defaults: u32,
}

impl Collected {
    /// `Due` entries taken, of both sides: what the per-block budget counts.
    #[must_use]
    pub fn taken(&self) -> u32 {
        self.charges.saturating_add(self.long_charges)
    }
}

/// `Due` buckets `on_initialize` visits per block. The cursor moves at most this far per
/// block, so catching up after a backlog costs a bounded number of bucket reads.
pub const MAX_DUE_BUCKETS_PER_BLOCK: u32 = 64;

impl<T: Config> Pallet<T> {
    /// Adds the blocks since its last step to the debt index of every subnet with open
    /// positions: one block, on a running chain. Returns the number of indexes.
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

    /// Brings one debt index up to `now` and returns it. Every block it had not counted is
    /// added at the spot price and the base rate read now: on a running chain that is this
    /// block alone, added by `on_initialize`, and a later call in the block adds nothing.
    fn step_debt_index(
        netuid: NetUid,
        mut index: DebtIndex<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtIndex<BlockNumberFor<T>> {
        let blocks: u64 = now.saturating_sub(index.at).saturated_into();
        if blocks > 0 {
            let base_bps = Self::base_rate_bps(netuid, lending);
            index.sums.step(
                Self::spot_price(netuid),
                base_bps,
                lending.rate_cap_bps,
                blocks,
            );
            index.rates.step(base_bps, lending.rate_cap_bps, blocks);
            index.at = now;
            DebtIndexes::<T>::insert(netuid, index);
        }
        index
    }

    /// The debt index of `netuid` up to `now`. A subnet with no index has no sums: nothing
    /// accrues on it.
    fn debt_index(
        netuid: NetUid,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtIndex<BlockNumberFor<T>> {
        DebtIndexes::<T>::get(netuid).map_or_else(
            || DebtIndex::starting_at(now),
            |index| Self::step_debt_index(netuid, index, now, lending),
        )
    }

    /// The debt sums of `netuid` up to `now`: what a short of the subnet accrues to.
    pub(crate) fn debt_sums(
        netuid: NetUid,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtSums {
        Self::debt_index(netuid, now, lending).sums
    }

    /// The rate sums of `netuid` up to `now`: what a long of the subnet accrues to.
    pub(crate) fn rate_sums(
        netuid: NetUid,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> RateSums {
        Self::debt_index(netuid, now, lending).rates
    }

    /// The sums a position opened at `now` starts from. Starts the subnet's index if this is
    /// its first position.
    pub(crate) fn open_debt_index(
        netuid: NetUid,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtIndex<BlockNumberFor<T>> {
        match DebtIndexes::<T>::get(netuid) {
            Some(index) => Self::step_debt_index(netuid, index, now, lending),
            None => {
                let index = DebtIndex::starting_at(now);
                DebtIndexes::<T>::insert(netuid, index);
                index
            }
        }
    }

    /// Drops the debt index of `netuid` if the subnet has no open position left: nothing
    /// accrues on it any more.
    pub(crate) fn drop_idle_debt_index(netuid: NetUid) {
        if SyntheticOutstanding::<T>::get(netuid) == 0 && LongLiftTotal::<T>::get(netuid) == 0 {
            DebtIndexes::<T>::remove(netuid);
        }
    }

    /// The weight of `count` scheduled charges of shorts. A charge burns interest and is
    /// scheduled again, or defaults the short. A charge of an overdue short that does not
    /// default is followed by the chain's full close of it, which goes through or is rolled
    /// back. The weight is the larger of the two measurements for that many shorts, each
    /// the heaviest way of its kind (a default; a charge and then a close that goes
    /// through), so it covers any mix.
    #[must_use]
    pub fn short_charges_weight(count: u32) -> Weight {
        <T as Config>::WeightInfo::charge_due(count)
            .max(<T as Config>::WeightInfo::charge_due_overdue(count))
    }

    /// The weight of `count` expiries of shorts. An expiry closes the short in full, or
    /// its close is rolled back and the short is charged and becomes overdue. The weight is
    /// the larger of the two measurements for that many shorts, so it covers any mix.
    #[must_use]
    pub fn short_expiries_weight(count: u32) -> Weight {
        <T as Config>::WeightInfo::expire_shorts(count)
            .max(<T as Config>::WeightInfo::expire_shorts_underwater(count))
    }

    /// The weight of `count` scheduled charges of longs. A charge sells collateral for its
    /// interest and is scheduled again, or sells all of it and defaults. The weight is the
    /// larger of the two measurements for that many longs, so it covers any mix, plus the
    /// one search of each at its limit ([`Self::search_margin`]).
    #[must_use]
    pub fn long_charges_weight(count: u32) -> Weight {
        <T as Config>::WeightInfo::charge_due_longs(count)
            .max(<T as Config>::WeightInfo::default_due_longs(count))
            .saturating_add(Self::search_margin(MAX_PROBES_PER_SEARCH).saturating_mul(count.into()))
    }

    /// The weight of `count` expiries of longs: the measurement, plus the two searches of
    /// each at their limits ([`Self::search_margin`]).
    #[must_use]
    pub fn long_expiries_weight(count: u32) -> Weight {
        <T as Config>::WeightInfo::expire_longs(count)
            .saturating_add(Self::search_margin(MAX_EXPIRY_PROBES).saturating_mul(count.into()))
    }

    /// The measured execution time of `probes` swap simulations on a pool that has been
    /// read: `sale_probes` for that many, less its fixed part. The measurements of a
    /// charge, an expiry and a close of a long ran their searches as the pool's own answer
    /// led them, in a few simulations. A search can run more, up to its limits; this is the
    /// time of that many, added whole to the measurement.
    #[must_use]
    pub fn search_margin(probes: u32) -> Weight {
        <T as Config>::WeightInfo::sale_probes(probes)
            .saturating_sub(<T as Config>::WeightInfo::sale_probes(0))
    }

    /// Adds the `Due` entry of a position at `at` and keeps `NextDue` at or before it.
    pub(crate) fn schedule_charge(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        at: BlockNumberFor<T>,
    ) {
        Due::<T>::insert(at, (side, netuid, who.clone()), ());
        NextDue::<T>::mutate(|next| {
            if next.is_none_or(|block| at < block) {
                *next = Some(at);
            }
        });
    }

    /// Runs the scheduled charges due at or before `now`, oldest bucket first, shorts and
    /// longs as the buckets hold them. It stops at `max_charges_per_block` entries or
    /// [`MAX_DUE_BUCKETS_PER_BLOCK`] buckets; `NextDue` keeps the place for the next block. A
    /// default is part of its charge, so the same budget bounds the defaults of a block.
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
                usize::try_from(budget.saturating_sub(collected.taken())).unwrap_or(usize::MAX);
            let entries: Vec<_> = Due::<T>::iter_key_prefix(cursor).take(room).collect();
            for (side, netuid, who) in entries {
                Due::<T>::remove(cursor, (side, netuid, who.clone()));
                let defaulted = match side {
                    Side::Short => {
                        collected.charges = collected.charges.saturating_add(1);
                        Self::charge_due(netuid, &who, now, &lending)
                    }
                    Side::Long => {
                        collected.long_charges = collected.long_charges.saturating_add(1);
                        Self::charge_long_due(netuid, &who, now, &lending)
                    }
                    Side::BuyLong => {
                        collected.long_charges = collected.long_charges.saturating_add(1);
                        Self::charge_buy_long_due(netuid, &who, now, &lending)
                    }
                };
                if defaulted {
                    collected.defaults = collected.defaults.saturating_add(1);
                }
            }
            if collected.taken() >= budget {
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
    /// defaults it. An overdue short that paid its charge is then closed in full, if the
    /// chain's close of it goes through now. Returns whether it defaulted. Nothing here can
    /// fail.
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
            // The dissolution settles this short.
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
        Self::schedule_charge(Side::Short, netuid, who, pos.charge_at);
        if pos.overdue {
            // The short is stored with its charge paid and its next one scheduled. A close
            // that goes through removes both; one that fails leaves them.
            Self::retry_close(netuid, who);
        }
        false
    }

    /// Defaults a short whose scheduled charge left its collateral at zero with interest
    /// still due: buys back what its proceeds can, up to `q` ([`Self::buy_back`]), burns
    /// it, moves the rest of `q` to `ResidualAlpha` and removes the position. TAO the
    /// buy-back did not spend goes into the pool, and the holder gets nothing. The unpaid
    /// interest is forgiven with it.
    fn default_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &crate::types::Position<BlockNumberFor<T>>,
        custody: &T::AccountId,
    ) {
        let bought = Self::buy_back(netuid, custody, pos.q, pos.proceeds);
        let residual_alpha = pos.q.saturating_sub(bought.alpha_bought);
        Self::retire(netuid, who, pos, residual_alpha);
        Self::deposit_event(Event::ShortDefaulted {
            who: who.clone(),
            netuid,
            alpha_bought: bought.alpha_bought,
            tao_spent: bought.tao_spent,
            tao_to_pool: bought.tao_to_pool,
            residual_alpha,
        });
    }
}
