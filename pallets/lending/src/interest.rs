//! The debt index, scheduled interest charges and the default of a short. The interest and
//! the default of a long are in `longs`; its charges are scheduled and run here.
//!
//! Accrual. A short owes interest for every block on its opening TAO value `P` (the sale
//! proceeds locked at open), at that block's rate `min(cap, r_b * max(1, u_stretch))` with
//! `u_stretch = q * ShortSlowPrice / (C + P)` and `r_b` the utilisation-scaled short rate:
//! `r_b = base + (cap - base) * u_cap`, where `base = min(max(apr, y_b), cap)` and `u_cap`
//! is open-interest utilisation of the short cap (the same count and share the open check
//! uses). Live one-block spot does not enter the amount or the rate: the stretch uses the
//! 25-block EMA. No short is visited per block. Each subnet with open shorts has a debt
//! index (`DebtIndexes`): three running sums of per-block rate terms that do not depend on
//! any position (`math::DebtSums`). `on_initialize` reads the subnet's util-scaled short
//! rate and slow price once per block and adds one term to each sum: the only per-block
//! work, and it is per subnet. A position keeps the sums it last accrued to. Its interest
//! over the blocks since is a function of its `P`, its `q`, its `C + P` and the difference
//! of the sums (`math::accrue`), so a charge or a close costs the same after one block as
//! after a thousand.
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
//! The default. A short defaults in three places: a scheduled charge that leaves the
//! collateral at zero with interest still due; an end-block force settle when the chain
//! cannot close the short in full (`expiry`); and a scheduled charge of a short whose end
//! window has already ended (a pre-v8 overdue short left open at upgrade, end-lane entry
//! already gone) **after** a normal full close was tried and failed — same rule as
//! `expire_short` / Jacob 2026-12-16: the borrower gets the normal close when it can fill.
//! No price alone defaults a short. The proceeds and remaining collateral buy the alpha
//! back, up to `q`, with no swap fee; a minted short burns what it bought and moves the
//! rest of `q` to `ResidualAlpha`; a lift-funded short returns the bought alpha and its
//! lifted TAO to the pool. The unpaid interest is forgiven. TAO the buy did not spend goes
//! into the pool, then any TAO restored above what the open removed (`P`, or `L + P`) is
//! burned as a squeeze — the same rule as a holder's close — so the pool never ends above
//! its pre-open TAO by leftover collateral. Nothing goes back to the holder at a default.
//! A close never defaults a position.
//!
//! A position of a subnet being dissolved has no charge and no default: its entry is
//! dropped when it fires and the dissolution settles the position. That settlement
//! charges no interest: what accrued since the position's last charge is not paid. The
//! settlement drops the subnet's index.

use alloc::vec::Vec;
use frame_support::weights::Weight;
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::SubnetTAO;
use sp_runtime::{SaturatedConversion, traits::Saturating};
use subtensor_runtime_common::{NetUid, Token};

use crate::{
    Config, DebtIndexes, Event, LendingParamsStore, LongLiftTotal, LongParamsStore, Pallet,
    Positions, ShortParamsStore, ShortSlowPrice, SyntheticOutstanding, WeightInfo,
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
    /// Basket-flush weight from root-stake draws during short interest / default settles.
    pub flush_weight: Weight,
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
    /// added at the rates read now (shorts on opening TAO at the utilisation-scaled short
    /// rate, longs on lifted TAO at the long base rate): on a running chain that is this
    /// block alone, added by `on_initialize`, and a later call in the block adds nothing.
    /// Short sums stretch with [`ShortSlowPrice`], not live one-block spot.
    fn step_debt_index(
        netuid: NetUid,
        mut index: DebtIndex<BlockNumberFor<T>>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> DebtIndex<BlockNumberFor<T>> {
        let blocks: u64 = now.saturating_sub(index.at).saturated_into();
        if blocks > 0 {
            let short = ShortParamsStore::<T>::get();
            let short_bps = Self::short_rate_bps(netuid, lending, &short);
            let price = Self::short_interest_price(netuid);
            index
                .sums
                .step(short_bps, lending.rate_cap_bps, blocks, price);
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
    /// scheduled again, or defaults the short. The weight is the charge measurement for
    /// that many shorts (the heaviest way: a default).
    #[must_use]
    pub fn short_charges_weight(count: u32) -> Weight {
        <T as Config>::WeightInfo::charge_due(count)
    }

    /// The weight of `count` expiries of shorts. An expiry closes the short in full, or
    /// force-settles it as a default when the full close cannot fill. The weight is the
    /// larger of the two measurements for that many shorts, so it covers any mix.
    #[must_use]
    pub fn short_expiries_weight(count: u32) -> Weight {
        <T as Config>::WeightInfo::expire_shorts(count)
            .max(<T as Config>::WeightInfo::expire_shorts_underwater(count))
    }

    /// The weight of `count` scheduled charges of longs. A charge sells collateral for its
    /// interest and is scheduled again, or sells all of it and defaults. The weight is the
    /// larger of the two measurements for that many longs, so it covers any mix.
    ///
    /// Collateral sizing uses the direct pool formula ([`Self::alpha_to_raise`]), so there
    /// is no search-era probe padding on top of the measurement.
    #[must_use]
    pub fn long_charges_weight(count: u32) -> Weight {
        <T as Config>::WeightInfo::charge_due_longs(count)
            .max(<T as Config>::WeightInfo::default_due_longs(count))
    }

    /// The weight of `count` expiries of longs: the measurement alone. An expiry settles
    /// interest and defaults; both size collateral with the direct formula, so there is no
    /// search-era probe padding.
    #[must_use]
    pub fn long_expiries_weight(count: u32) -> Weight {
        <T as Config>::WeightInfo::expire_longs(count)
    }

    /// Unbounded test/benchmark helper calling [`Self::collect_due_bounded`].
    #[cfg(any(test, feature = "runtime-benchmarks"))]
    pub(crate) fn collect_due(now: BlockNumberFor<T>) -> Collected {
        Self::collect_due_bounded(now, Weight::MAX, usize::MAX)
    }

    /// Runs scheduled charges that fire at `now`, bounded by `weight_budget` and
    /// `max_actions`. Any remaining due entries stay in `Schedule` and continue on
    /// subsequent blocks. A default is part of its charge.
    pub(crate) fn collect_due_bounded(
        now: BlockNumberFor<T>,
        weight_budget: Weight,
        max_actions: usize,
    ) -> Collected {
        if max_actions == 0 {
            return Collected::default();
        }
        let fired = Self::fired_bounded(Lane::Charge, now, max_actions);
        let mut collected = Collected {
            reads: fired.reads,
            ..Default::default()
        };
        if fired.entries.is_empty() {
            return collected;
        }
        let part = |count: u32, weight: fn(u32) -> Weight| {
            if count == 0 {
                Weight::zero()
            } else {
                weight(count)
            }
        };
        let reads_weight = Self::schedule_reads_weight(collected.reads);
        let lending = LendingParamsStore::<T>::get();
        let mut actions = 0usize;
        for entry in fired.entries {
            if actions >= max_actions {
                break;
            }
            let (next_charges, next_long_charges) = match entry.side {
                Side::Short => (collected.charges.saturating_add(1), collected.long_charges),
                Side::Long | Side::BuyLong => {
                    (collected.charges, collected.long_charges.saturating_add(1))
                }
            };
            let candidate_weight = reads_weight
                .saturating_add(part(next_charges, Self::short_charges_weight))
                .saturating_add(part(next_long_charges, Self::long_charges_weight))
                .saturating_add(collected.flush_weight);
            if actions > 0 && !candidate_weight.all_lte(weight_budget) {
                break;
            }
            Self::take_fired(Lane::Charge, &entry);
            actions = actions.saturating_add(1);
            let (netuid, who) = (entry.netuid, &entry.who);
            let (defaulted, flush_weight) = match entry.side {
                Side::Short => {
                    collected.charges = next_charges;
                    Self::charge_due(netuid, who, now, &lending)
                }
                Side::Long => {
                    collected.long_charges = next_long_charges;
                    (
                        Self::charge_long_due(netuid, who, now, &lending),
                        Weight::zero(),
                    )
                }
                Side::BuyLong => {
                    collected.long_charges = next_long_charges;
                    (
                        Self::charge_buy_long_due(netuid, who, now, &lending),
                        Weight::zero(),
                    )
                }
            };
            collected.flush_weight = collected.flush_weight.saturating_add(flush_weight);
            if defaulted {
                collected.defaults = collected.defaults.saturating_add(1);
            }
        }
        collected
    }

    /// Charges one short whose charge was just taken, and schedules its next charge or
    /// defaults it. A short whose end window has already ended (a pre-v8 overdue short
    /// whose end-lane entry was dropped, or any short left past its end) is handled like
    /// [`Self::expire_short`]: try a normal full close first (`retry_close`); only if that
    /// fails, force-settle via [`Self::force_settle_short`]. The end-window check runs
    /// **before** `settle_interest` so the close / force-settle path owns interest once
    /// (no double charge). Returns `(defaulted, flush_weight)`. Nothing here can fail.
    pub(crate) fn charge_due(
        netuid: NetUid,
        who: &T::AccountId,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> (bool, Weight) {
        let Some(pos) = Positions::<T>::get(netuid, who) else {
            return (false, Weight::zero());
        };
        if Self::is_dissolving(netuid) {
            // The dissolution settles this short.
            return (false, Weight::zero());
        }
        // Past the end window: borrower gets the normal close when it can fill (Jacob
        // 2026-12-16 / Greg). Same order as expire_short — before any charge settle.
        if Self::ends_by(Side::Short, pos.opened_at) < now {
            if Self::retry_close(netuid, who) {
                return (false, Weight::zero());
            }
            let flush_weight = Self::force_settle_short(netuid, who, pos, now, lending);
            return (true, flush_weight);
        }
        let mut pos = pos;
        let proceeds_before = pos.proceeds;
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        let sums = Self::debt_sums(netuid, now, lending);
        let (_, mut flush_weight) =
            Self::settle_interest(netuid, who, &mut pos, &custody, &sums, lending);
        if pos.collateral == 0 && pos.accrual.due > 0 {
            flush_weight = flush_weight.saturating_add(Self::default_short(
                netuid,
                who,
                &pos,
                &custody,
                proceeds_before,
            ));
            return (true, flush_weight);
        }
        pos.charge_by = Self::next_charge_by(now, lending.charge_interval_blocks);
        Positions::<T>::insert(netuid, who, pos);
        Self::schedule_charge(Side::Short, netuid, who, pos.charge_by);
        (false, flush_weight)
    }

    /// Defaults a short: buys back what its proceeds and remaining collateral can, up to
    /// `q` ([`Self::buy_back`]), burns it (minted) or returns it to the pool (lift-funded),
    /// then for a minted short burns what it can of the unbought residual from the subnet's
    /// alpha reserve and writes only the unburnable remainder to `ResidualAlpha`, and
    /// removes the position. A lift-funded short has no residual and its lifted TAO goes
    /// into the pool. TAO the buy-back did not spend goes into the pool; then any TAO this
    /// settle put into the pool above what the open removed (`P`, or `L + P`) is burned
    /// via [`Self::apply_squeeze_burn`] so the pool never ends above its pre-open TAO.
    /// The holder gets nothing. The unpaid interest is forgiven with it.
    ///
    /// Called when a scheduled charge left collateral at zero with interest still due, and
    /// when an end-block full close could not fill ([`Self::force_settle_short`]).
    pub(crate) fn default_short(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &crate::types::Position<BlockNumberFor<T>>,
        custody: &T::AccountId,
        proceeds_before: u64,
    ) -> Weight {
        // A root-backed short moves all of its locked stake into custody first: a default
        // spends all of its collateral. Stake that is no longer there is not collateral.
        let mut pos = *pos;
        let mut flush_weight = Weight::zero();
        if Self::is_root_backed(netuid, who) {
            let (collateral, weight) =
                Self::materialize_root_collateral(netuid, who, custody, pos.collateral);
            pos.collateral = collateral;
            flush_weight = weight;
        }
        let pos = &pos;
        let funds = pos.proceeds.saturating_add(pos.collateral);
        // Measure SubnetTAO before the buy-back so the squeeze burn matches a holder's
        // close: only the net TAO this settle put into the pool above what the open
        // removed. Buy-back already moves unspent custody TAO into the pool (`tao_to_pool`).
        let pool_tao_before = SubnetTAO::<T>::get(netuid).to_u64();
        let bought = Self::buy_back(netuid, pos.kind, custody, pos.q, funds);
        // The default swap is fee-free and tao_spent excludes unspent custody.
        Self::record_cover(netuid, who, proceeds_before, bought.tao_spent);
        let restored = SubnetTAO::<T>::get(netuid)
            .to_u64()
            .saturating_sub(pool_tao_before);
        let removed = pos.proceeds.saturating_add(pos.lifted_tao);
        if let Some(subnet) = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid) {
            Self::apply_squeeze_burn(netuid, who, &subnet, restored, removed);
        }
        // A lift-funded short minted nothing: alpha it did not buy back is no synthetic
        // alpha left outstanding, and its lifted TAO went into the pool with the rest.
        let residual = match pos.kind {
            ShortKind::Mint => pos.q.saturating_sub(bought.alpha_bought),
            ShortKind::Lift => 0,
        };
        let residual_burned = Self::burn_minted_residual(netuid, residual);
        let residual_alpha = residual.saturating_sub(residual_burned);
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
            residual_burned,
        });
        flush_weight
    }
}
