//! The debt index, scheduled interest charges and the default of a short. The interest and
//! the default of a long are in `longs`; its charges are scheduled and run here.
//!
//! Accrual. A short owes interest for every block on its opening TAO value `P` (the sale
//! proceeds locked at open), at that block's rate `min(cap, base_b * max(1, u))` with
//! `u = q * ShortSlowPrice / (C + P)` and `base_b = min(max(apr, y_b), cap)`. Live one-block
//! spot does not enter the amount or the rate: the stretch uses the 25-block EMA. No short
//! is visited per block. Each subnet with open shorts has a debt index (`DebtIndexes`):
//! three running sums of per-block rate terms that do not depend on any position
//! (`math::DebtSums`). `on_initialize` reads the subnet's base rate and slow price once per
//! block and adds one term to each sum: the only per-block work, and it is per subnet. A
//! position keeps the sums it last accrued to. Its interest over the blocks since is a
//! function of its `P`, its `q`, its `C + P` and the difference of the sums
//! (`math::accrue`), so a charge or a close costs the same after one block as after a
//! thousand.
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
//! Charges. Every open position of a live subnet is charged once in every charge window,
//! at a random block of the window, decided at that block (`schedule`): the windows are
//! the chain's blocks cut into runs of `charge_interval_blocks`, the same for every
//! position. No one knows the block of a charge ahead of time. `on_initialize` runs every
//! charge that fires at the block, shorts and longs together, with no per-block budget. A
//! charge accrues the position to the current block (`types::Position::accrue_to`), so it
//! takes everything owed since the charge before, whatever the number of blocks between
//! them. It takes `min(due, C)` from the collateral and burns it.
//!
//! A position is first charged in the window after the one it was opened in, and after a
//! charge its next one is in the next window. A change of the interval applies from each
//! position's next charge.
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
//! A position of a subnet being dissolved has no charge and no default: its entry is
//! dropped when it fires and the dissolution settles the position. That settlement
//! charges no interest: what accrued since the position's last charge is not paid. The
//! settlement drops the subnet's index.

use alloc::vec::Vec;
use frame_support::weights::Weight;
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::{SaturatedConversion, traits::Saturating};
use subtensor_runtime_common::NetUid;

use crate::{
    Config, DebtIndexes, Event, LendingParamsStore, LongLiftTotal, LongParamsStore, Pallet,
    Positions, ShortSlowPrice, SyntheticOutstanding, WeightInfo,
    longs::{MAX_EXPIRY_PROBES, MAX_PROBES_PER_SEARCH},
    math::{DebtSums, Price, RateSums},
    params::LendingParams,
    schedule::Lane,
    types::{DebtIndex, ShortKind, Side},
};

/// What one `collect_due` did, for the weight of `on_initialize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Collected {
    /// Charges of shorts taken: the charges run, the defaulting ones and the dropped
    /// entries of dissolving subnets included.
    pub charges: u32,
    /// Charges of longs taken, counted the same way.
    pub long_charges: u32,
    /// `Schedule` keys the walk read.
    pub reads: u32,
    /// Charges that ended in a default, of either side.
    pub defaults: u32,
}

impl Collected {
    /// Charges taken, of both sides.
    #[must_use]
    pub fn taken(&self) -> u32 {
        self.charges.saturating_add(self.long_charges)
    }
}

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

    /// Slow cover price used for short interest stretch: [`ShortSlowPrice`], falling back
    /// to the live pool spot when that average has not been seeded yet.
    #[must_use]
    pub(crate) fn short_interest_price(netuid: NetUid) -> Price {
        ShortSlowPrice::<T>::get(netuid).unwrap_or_else(|| Self::spot_price(netuid))
    }

    /// Brings one debt index up to `now` and returns it. Every block it had not counted is
    /// added at the base rates read now (shorts on opening TAO, longs on lifted TAO): on a
    /// running chain that is this block alone, added by `on_initialize`, and a later call
    /// in the block adds nothing. Short sums stretch with [`ShortSlowPrice`], not live
    /// one-block spot.
    fn step_debt_index(
        netuid: NetUid,
        mut index: DebtIndex<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtIndex<BlockNumberFor<T>> {
        let blocks: u64 = now.saturating_sub(index.at).saturated_into();
        if blocks > 0 {
            let short_yield_bps = Self::short_staker_yield_bps(netuid);
            let base_bps = lending.base_rate_bps(short_yield_bps);
            let price = Self::short_interest_price(netuid);
            index
                .sums
                .step(base_bps, lending.rate_cap_bps, blocks, price);
            let long = LongParamsStore::<T>::get();
            index.rates.step(
                long.base_rate_bps(Self::long_staker_yield_bps(netuid)),
                long.rate_cap_bps,
                blocks,
            );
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

    /// Runs every charge that fires at `now`, shorts and longs as the walk finds them, with
    /// no per-block budget. A default is part of its charge.
    pub(crate) fn collect_due(now: BlockNumberFor<T>) -> Collected {
        let fired = Self::fired(Lane::Charge, now);
        let mut collected = Collected {
            reads: fired.reads,
            ..Default::default()
        };
        if fired.entries.is_empty() {
            return collected;
        }
        let lending = LendingParamsStore::<T>::get();
        for entry in fired.entries {
            Self::take_fired(Lane::Charge, &entry);
            let (netuid, who) = (entry.netuid, &entry.who);
            let defaulted = match entry.side {
                Side::Short => {
                    collected.charges = collected.charges.saturating_add(1);
                    Self::charge_due(netuid, who, now, &lending)
                }
                Side::Long => {
                    collected.long_charges = collected.long_charges.saturating_add(1);
                    Self::charge_long_due(netuid, who, now, &lending)
                }
                Side::BuyLong => {
                    collected.long_charges = collected.long_charges.saturating_add(1);
                    Self::charge_buy_long_due(netuid, who, now, &lending)
                }
            };
            if defaulted {
                collected.defaults = collected.defaults.saturating_add(1);
            }
        }
        collected
    }

    /// Charges one short whose charge was just taken, and schedules its next charge or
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
        pos.charge_by = Self::next_charge_by(now, lending.charge_interval_blocks);
        Positions::<T>::insert(netuid, who, pos);
        Self::schedule_charge(Side::Short, netuid, who, pos.charge_by);
        if pos.overdue {
            // The short is stored with its charge paid and its next one scheduled. A close
            // that goes through removes both; one that fails leaves them.
            Self::retry_close(netuid, who);
        }
        false
    }

    /// Defaults a short whose scheduled charge left its collateral at zero with interest
    /// still due: buys back what its proceeds can, up to `q` ([`Self::buy_back`]), burns
    /// it, moves the rest of `q` to `ResidualAlpha` and removes the position. A lift-funded
    /// short puts what it bought back into the pool's reserve instead, has no residual,
    /// and its lifted TAO goes into the pool. TAO the
    /// buy-back did not spend goes into the pool, and the holder gets nothing. The unpaid
    /// interest is forgiven with it.
    fn default_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &crate::types::Position<BlockNumberFor<T>>,
        custody: &T::AccountId,
    ) {
        let bought = Self::buy_back(netuid, pos.kind, custody, pos.q, pos.proceeds);
        // Cap TAO restored (buy-back spend plus custody emptied into the pool, which
        // includes L for a lift-funded short) at what the open took out.
        if let Some(subnet) = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid) {
            Self::maybe_burn_short_squeeze(
                netuid,
                who,
                &subnet,
                bought.tao_spent.saturating_add(bought.tao_to_pool),
                pos.proceeds.saturating_add(pos.lifted_tao),
            );
        }
        // A lift-funded short minted nothing: alpha it did not buy back is no synthetic
        // alpha left outstanding, and its lifted TAO went into the pool with the rest.
        let residual_alpha = match pos.kind {
            ShortKind::Mint => pos.q.saturating_sub(bought.alpha_bought),
            ShortKind::Lift => 0,
        };
        Self::retire(netuid, who, pos, residual_alpha);
        if pos.kind == ShortKind::Lift {
            Self::deposit_event(Event::ShortLiftReturned {
                who: who.clone(),
                netuid,
                lifted_tao: pos.lifted_tao,
                alpha_returned: bought.alpha_bought,
            });
        }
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
