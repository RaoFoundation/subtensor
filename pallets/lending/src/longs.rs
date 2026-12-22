//! Longs (`docs/lending/SPEC-longs.md`): the holder's operations (`open_long`,
//! `close_long`) and the pieces the other paths share with them: the sale value of the
//! collateral, the interest of a long, its default and the removal of a position.
//!
//! The open of a long takes alpha out of the holder's stake as collateral `A` and lifts `L`
//! TAO and `floor(L * R / T)` alpha out of the pool, the pool's own ratio, so the price does
//! not move. The holder gets `L`. A close puts back exactly what was lifted. The collateral
//! is fixed at the open: there is no top-up and no withdrawal.
//!
//! The cover of an open counts alpha ([`Pallet::dump_cover`]): the collateral and the lifted
//! alpha together must be at least the alpha that makes the pool whole if the lifted TAO
//! never comes back and all the alpha the subnet has at the open is sold into the pool,
//! plus the alpha that pays the most interest the long can owe on that pool. The check
//! reads no price and no sale value, so a split of the long gains nothing.
//!
//! The lift cap and the cover of an open are checked twice ([`Pallet::checked_lift`]): on
//! the pool of the start of the block (`pool`) and on the live pool. An open must pass
//! both. A buy earlier in the same block makes the live pool larger, and a larger pool
//! asks for less: the pool of the start of the block then holds the open to what it would
//! have needed with no such buy. A sale earlier in the same block makes the live pool
//! smaller, and the live pool then holds the open to more. The lift itself is taken from
//! the live pool, in its own ratio.
//!
//! The collateral is valued by what the pool would pay for it only after the open:
//! `sale(A)`, the swap's own simulation of a sale with no swap fee, after price impact
//! ([`Pallet::sale_value`]), on the live pool with the lift still out. The interest rate
//! and a default read it. The trades the chain makes for a long pay no swap fee.
//!
//! Interest. A long owes interest on `L`, in TAO, and pays it from its collateral. The base
//! rate and the cap of every block count in full, from the subnet's rate sums (`interest`,
//! `math::RateSums`). The utilisation `u = L / sale(A)` is read once at each accrual (a
//! scheduled charge, a close, an expiry) and applies to the blocks since the one before:
//! `sale(A)` is a swap simulation of one long's collateral, which the chain does not run
//! for every long in every block. A long whose collateral sells for more than its lifted
//! TAO, the usual case, pays the base rate of each block, to the rao. A collateral that
//! sells for nothing pays the rate cap.
//!
//! An accrual pays its interest at once ([`Pallet::settle_long_interest`]): the chain takes
//! from the collateral the least alpha whose sale pays the interest, or all of it if no
//! part does, sells it into the pool and burns the TAO the sale paid. The interest sale
//! always counts as done. If the pool does not take the sale, or takes a part of it, the
//! alpha goes into the pool all the same, and the interest of those blocks is paid. A long
//! carries no unpaid interest, and nothing is ever taken from the holder's free balance
//! for interest.
//!
//! The default. A long defaults at a scheduled charge that leaves it no collateral, and at
//! its expiry. The pool keeps the least collateral whose sale would pay `L`, or all of it
//! if no part would (also when the pool cannot make that trade); the lifted alpha and the
//! kept collateral go into the pool, and the rest of the collateral goes back to the
//! holder's stake. The lifted TAO stays with the holder. Nothing here can fail.

use frame_support::{
    dispatch::DispatchResult,
    ensure,
    storage::with_storage_layer,
    traits::tokens::{Fortitude, Preservation, fungible::Inspect},
};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{SubnetAlphaIn, SubnetMechanism, SubnetTAO};
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use crate::{
    Config, Error, Event, HolderPositions, IsLongingEnabled, LendingParamsStore,
    LongCollateralTotal, LongLiftTotal, LongParamsStore, LongPositions, MaxPositionsPerHolderStore,
    Pallet,
    math::{RateSums, dump_cover_alpha, interest_at_cap, lifted_alpha, value_floor, within_share},
    params::{LendingParams, LongParams},
    pool::Pool,
    types::{LongAccrual, LongPosition, Side},
};

type CurrencyOf<T> = <T as pallet_subtensor::Config>::Currency;

/// A long as stored.
pub type LongOf<T> = LongPosition<<T as frame_system::Config>::AccountId, BlockNumberFor<T>>;

/// What an open of a long would do on one reading of the pool: the amounts its checks
/// read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lift {
    /// The alpha lifted with `L` on that pool: `floor(L * R / T)`.
    pub lifted_alpha: u64,
    /// The alpha the collateral and the lifted alpha together must reach
    /// ([`Pallet::dump_cover`]). Zero when the cover check is off. `None` if no amount of
    /// alpha covers this lift.
    pub required_alpha: Option<u64>,
}

impl Lift {
    /// Whether `collateral` covers this lift.
    #[must_use]
    pub fn is_covered_by(&self, collateral: u64) -> bool {
        self.required_alpha
            .is_some_and(|required| collateral.saturating_add(self.lifted_alpha) >= required)
    }
}

/// The pool an open of a long is checked on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LiftedPool {
    /// `T`: the pool TAO before the lift.
    pub tao: u64,
    /// `R`: the pool alpha before the lift.
    pub alpha: u64,
    /// `L`: the TAO the open lifts.
    pub lifted_tao: u64,
    /// The alpha the open lifts with it.
    pub lifted_alpha: u64,
}

/// What settling the accrued interest of a long did. The interest is always paid by it:
/// a long carries no unpaid interest.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LongInterest {
    /// The interest that was due, in rao TAO.
    pub due: u64,
    /// The collateral that left the long for it and went into the pool, in rao alpha.
    pub alpha_sold: u64,
    /// The TAO the sale paid: burned. Less than `due` if the collateral did not sell for
    /// it, and zero if the pool did not take the sale.
    pub burned: u64,
}

/// What a close of a long did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LongClosed {
    /// `L`: the TAO taken from the holder and put back into the pool.
    pub lifted_tao: u64,
    /// The alpha put back into the pool.
    pub lifted_alpha: u64,
    /// The interest the close settled.
    pub interest: LongInterest,
    /// The collateral returned to the holder's stake: what the interest left of it.
    pub collateral_returned: u64,
}

/// Why a long is being defaulted: the event it deposits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DefaultCause {
    /// A scheduled charge that left the long no collateral.
    Charge,
    /// The maximum duration.
    Expiry,
}

impl<T: Config> Pallet<T> {
    /// `sale(A)`: the TAO a sale of `alpha` into the pool of `netuid` would pay now, by the
    /// swap's own simulation, after price impact and with no swap fee, rounded down. Zero if
    /// the pool would refuse the sale.
    #[must_use]
    pub fn sale_value(netuid: NetUid, alpha: u64) -> u64 {
        pallet_subtensor::Pallet::<T>::lending_sim_sell(netuid, AlphaBalance::from(alpha)).to_u64()
    }

    /// The admission checks of an open of a long: longing is on and the subnet is not
    /// being dissolved. Root already excludes a subnet with no pool from the records.
    pub(crate) fn ensure_long_open_allowed(netuid: NetUid) -> DispatchResult {
        ensure!(IsLongingEnabled::<T>::get(), Error::<T>::LongingDisabled);
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        ensure!(!netuid.is_root(), Error::<T>::SubnetNotInEmission);
        Self::ensure_dynamic_subnet(netuid)?;
        Ok(())
    }

    /// `X`: the alpha supply of `netuid` now, in rao. It is the chain's own count of the
    /// subnet's alpha issuance: `SubnetAlphaIn + SubnetAlphaOut`, and the alpha the swap
    /// keeps in its reservoir. `SubnetProtocolAlpha` is not added: the protocol buys its
    /// alpha out of the pool, which already puts it in `SubnetAlphaOut`. It is read at the
    /// open only, and counts no alpha that comes later.
    #[must_use]
    pub fn dumpable_alpha(netuid: NetUid) -> u128 {
        u128::from(pallet_subtensor::Pallet::<T>::get_alpha_issuance(netuid).to_u64())
    }

    /// The dump cover of an open (spec section 4): the alpha count that `collateral` and
    /// the lifted alpha together must reach.
    ///
    /// `required = ceil(X * (1 - (1 - l)^(1 / w_alpha)) * dump_cover_bps / 10,000) + h`
    ///
    /// - `l = L / T`, with `T` the pool TAO before the lift, and `w_alpha` the pool's alpha
    ///   weight. On an even pool the factor is `2l - l^2`.
    /// - `X` is [`Self::dumpable_alpha`]: the subnet's alpha supply now.
    /// - `h` is the interest headroom: the alpha whose sale raises the most interest the
    ///   long can owe (`L` at `rate_cap_bps` for `max_long_duration_blocks`) on the pool as
    ///   it would be with all the alpha but this long's in it, `X - (A + lifted alpha)`.
    ///   An interest sale pays no swap fee, so none is in it.
    ///
    /// Everything is rounded up, in the pool's favour. Zero when `dump_cover_bps` is zero:
    /// the check is off. `None` if no amount covers the lift: the dumped pool could not pay
    /// the interest at any size of sale, an amount does not fit, or one of the three powers
    /// (the lifted share, the dumped pool, the interest headroom) overflows. An overflow is
    /// never read as a zero or priced as 1 rao: the open is refused.
    #[must_use]
    pub fn dump_cover(
        netuid: NetUid,
        pool: &LiftedPool,
        collateral: u64,
        long: &LongParams,
    ) -> Option<u64> {
        if long.dump_cover_bps == 0 {
            return Some(0);
        }
        // Stable one-for-one subnets are refused by open admission, so only the dynamic
        // balancer reaches this cover formula.
        let balancer = pallet_subtensor_swap::SwapBalancer::<T>::get(netuid);
        let supply = Self::dumpable_alpha(netuid);
        let tao_left = pool.tao.checked_sub(pool.lifted_tao)?;
        let alpha_left = pool.alpha.checked_sub(pool.lifted_alpha)?;
        // `(1 - l)^(w_tao / w_alpha)`. A power that does not fit is not a factor of zero:
        // the cover is not priced, and the open is refused.
        let shrink = balancer.try_exp_quote_base(tao_left, pool.lifted_tao)?;
        let dump = dump_cover_alpha(
            supply,
            pool.tao,
            pool.lifted_tao,
            shrink,
            long.dump_cover_bps,
        )?;

        // The pool after a dump of all the alpha but this long's: its alpha, and the TAO
        // the pool's invariant leaves it, rounded down.
        let locked = collateral.saturating_add(pool.lifted_alpha);
        let dumped_alpha = u64::try_from(supply.saturating_sub(u128::from(locked)))
            .ok()?
            .max(alpha_left);
        let squeeze =
            balancer.try_exp_base_quote(alpha_left, dumped_alpha.saturating_sub(alpha_left))?;
        let dumped_tao = value_floor(tao_left, squeeze);
        let interest = interest_at_cap(
            pool.lifted_tao,
            long.rate_cap_bps,
            long.max_long_duration_blocks,
        )?;
        if interest >= dumped_tao {
            return None;
        }
        // An overflow of this power is not a headroom of 1 rao. No collateral
        // amount is priced, so the open is refused.
        let headroom = balancer
            .try_get_base_needed_for_quote(dumped_tao, dumped_alpha, interest)?
            .checked_add(1)?;
        dump.checked_add(headroom)
    }

    /// Checks 5 to 7 of an open of a long on the reading `pool` of the subnet's pool, and
    /// the amount check 8 reads: the size, what the lift leaves in the pool, the minimum
    /// size and the lift cap, in that order, and then the dump cover of the lift. Reads
    /// only: nothing is lifted here.
    pub(crate) fn check_lift_on(
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        pool: &Pool,
    ) -> Result<Lift, DispatchError> {
        let long = LongParamsStore::<T>::get();
        let lending = LendingParamsStore::<T>::get();
        ensure!(lifted_tao > 0, Error::<T>::InvalidAmount);
        let (pool_tao, pool_alpha) = (pool.tao, pool.alpha);
        let lifted_alpha =
            lifted_alpha(lifted_tao, pool_tao, pool_alpha).ok_or(Error::<T>::InvalidAmount)?;
        ensure!(
            lifted_tao < pool_tao && lifted_alpha < pool_alpha,
            Error::<T>::InvalidAmount
        );
        ensure!(
            lifted_tao >= lending.min_notional,
            Error::<T>::BelowMinNotional
        );
        let pool_tao_after = pool_tao.saturating_sub(lifted_tao);
        let lift_total =
            u128::from(LongLiftTotal::<T>::get(netuid)).saturating_add(u128::from(lifted_tao));
        ensure!(
            within_share(lift_total, pool_tao_after, long.max_long_share_bps),
            Error::<T>::LongInterestCapExceeded
        );
        let pool = LiftedPool {
            tao: pool_tao,
            alpha: pool_alpha,
            lifted_tao,
            lifted_alpha,
        };
        Ok(Lift {
            lifted_alpha,
            required_alpha: Self::dump_cover(netuid, &pool, collateral, &long),
        })
    }

    /// Checks 5 to 8 of an open of a long or of a buying long: the size, the minimum size,
    /// the lift cap and the cover, on the pool `start` of the start of the block and on the
    /// live pool. The open must pass on both: a trade earlier in the same block cannot
    /// make the cap or the cover easier than either pool makes it. Returns the alpha the
    /// lift takes out of the live pool. Reads only.
    pub(crate) fn checked_lift(
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        start: &Pool,
    ) -> Result<u64, DispatchError> {
        let at_start = Self::check_lift_on(netuid, lifted_tao, collateral, start)?;
        let live = Self::check_lift_on(netuid, lifted_tao, collateral, &Self::live_pool(netuid))?;
        ensure!(
            at_start.is_covered_by(collateral) && live.is_covered_by(collateral),
            Error::<T>::CoverageNotMet
        );
        Ok(live.lifted_alpha)
    }

    /// Takes `lifted` out of the lift total of `netuid`.
    pub(crate) fn lower_lift_total(netuid: NetUid, lifted: u64) {
        Self::set_book::<LongLiftTotal<T>>(
            netuid,
            LongLiftTotal::<T>::get(netuid).saturating_sub(lifted),
        );
    }

    /// Takes `alpha` out of the collateral total of `netuid`: collateral that an interest
    /// sale sold, or that left a long that ended.
    pub(crate) fn lower_collateral_total(netuid: NetUid, alpha: u64) {
        if alpha == 0 {
            return;
        }
        Self::set_book::<LongCollateralTotal<T>>(
            netuid,
            LongCollateralTotal::<T>::get(netuid).saturating_sub(alpha),
        );
    }

    /// The alpha whose sale into the pool of `netuid` pays `tao`, by the pool formula
    /// rounded up, or all of `alpha` if no part of it would. `worth` is `sale(alpha)`,
    /// which the caller has read. There is no search. The sale runs once. A fill short of
    /// `tao` still counts as paid: the alpha offered goes into the pool and there is no
    /// second sale. Approved by Jacob on 2026-12-04.
    ///
    /// This sizes the collateral an interest charge sells and the collateral a default
    /// keeps.
    #[must_use]
    pub fn alpha_to_raise(netuid: NetUid, alpha: u64, worth: u64, tao: u64) -> u64 {
        if tao == 0 {
            return 0;
        }
        if worth < tao {
            return alpha;
        }
        Self::sale_cost_estimate(netuid, tao).map_or(alpha, |amount| amount.min(alpha))
    }

    /// The pool formula for [`Self::alpha_to_raise`], rounded up: the alpha whose sale
    /// pays `tao_out`, `X * ((T / (T - t))^(w_quote / w_base) - 1)`. The balancer rounds
    /// down, so one rao is added. `None` if the pool holds no more TAO than `tao_out`,
    /// or the power does not fit. `None` makes the caller keep all of the alpha, the
    /// same as a sale the pool cannot price.
    fn sale_cost_estimate(netuid: NetUid, tao_out: u64) -> Option<u64> {
        if SubnetMechanism::<T>::get(netuid) != 1 {
            // A stable subnet trades one for one.
            return Some(tao_out);
        }
        let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
        let pool_alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
        if tao_out >= pool_tao {
            return None;
        }
        let net = pallet_subtensor_swap::SwapBalancer::<T>::get(netuid)
            .try_get_base_needed_for_quote(pool_tao, pool_alpha, tao_out)?;
        // The balancer rounds down. One rao more is the amount rounded up.
        Some(net.saturating_add(1))
    }

    /// The interest sale of a long: sells `alpha` of its collateral into the pool, with no
    /// swap fee, and burns the TAO the sale paid: it leaves total issuance, and no account
    /// is credited. Returns the TAO burned.
    ///
    /// The sale always counts as done: all of `alpha` goes into the pool. Alpha the pool
    /// did not take as a trade (all of it if the pool refused the sale, the rest if the
    /// pool's price limit stopped it) goes into the pool's reserve with no TAO out. It
    /// cannot fail.
    pub(crate) fn sell_and_burn(netuid: NetUid, alpha: u64) -> u64 {
        if alpha == 0 {
            return 0;
        }
        let sale = with_storage_layer(|| {
            pallet_subtensor::Pallet::<T>::lending_sell(netuid, AlphaBalance::from(alpha))
        });
        let (sold, paid) = sale.map_or((0, 0), |(sold, paid)| (sold.to_u64(), paid.to_u64()));
        pallet_subtensor::Pallet::<T>::flow_out(netuid, paid.into());
        pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
            netuid,
            AlphaBalance::from(alpha.saturating_sub(sold)),
        );
        pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid)
            .map_or(0, |pot| Self::burn(&pot, paid))
    }

    /// Accrues `pos` to the rate sums `rates` of its subnet, with the sale value of its
    /// collateral read now, and pays the interest from the collateral: the least collateral
    /// whose sale pays the interest, or all of it if no part does, leaves the long and goes
    /// into the pool, and the TAO the sale paid is burned ([`Self::sell_and_burn`]). The
    /// interest of those blocks is paid by it, whatever the sale paid.
    ///
    /// This is the accrual of a scheduled charge, of a close and of an expiry. It never
    /// defaults the long: a scheduled charge defaults a long it left with no collateral.
    pub(crate) fn settle_long_interest(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &mut LongOf<T>,
        rates: &RateSums,
        long: &LongParams,
        buy: bool,
    ) -> LongInterest {
        let worth = Self::sale_value(netuid, pos.collateral);
        let rate_bps = pos.rate_bps(worth, Self::long_base_rate_bps(netuid), long.rate_cap_bps);
        let due = pos.accrue_to(rates, worth);
        if due == 0 {
            return LongInterest::default();
        }
        let alpha_sold = Self::alpha_to_raise(netuid, pos.collateral, worth, due);
        let burned = Self::sell_and_burn(netuid, alpha_sold);
        // The formula was rounded up and sold once. There is no second sale to chase a
        // few rao. The alpha offered goes into the pool either way, and the interest of
        // these blocks counts as paid.
        pos.collateral = pos.collateral.saturating_sub(alpha_sold);
        if buy {
            Self::reduce_buy_long_locked_collateral(netuid, who, pos.collateral);
        }
        Self::lower_collateral_total(netuid, alpha_sold);
        if alpha_sold > 0 {
            Self::deposit_event(Event::LongInterestCharged {
                who: who.clone(),
                netuid,
                burned,
                alpha_sold,
                rate_bps,
            });
        }
        LongInterest {
            due,
            alpha_sold,
            burned,
        }
    }

    /// Settles accrued interest for a voluntary buy-long close from the unlocked/levered
    /// portion (`pos.collateral - min_collateral`), never burning from conviction-locked
    /// principal. When `remaining_tao_in` is non-zero (opt-in `close_buy_long_v2`), any
    /// interest shortfall above what `sellable` alpha raises may be covered from `who`'s
    /// free TAO balance up to `*remaining_tao_in`. Fails with `CloseInsolvent` if the
    /// combined alpha sale and allowed free-TAO top-up cannot cover `due`.
    pub(crate) fn settle_buy_long_close_interest(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &mut LongOf<T>,
        rates: &RateSums,
        long: &LongParams,
        min_collateral: u64,
        remaining_tao_in: &mut u64,
    ) -> Result<LongInterest, DispatchError> {
        let worth = Self::sale_value(netuid, pos.collateral);
        let rate_bps = pos.rate_bps(worth, Self::long_base_rate_bps(netuid), long.rate_cap_bps);
        let due = pos.accrue_to(rates, worth);
        if due == 0 {
            return Ok(LongInterest::default());
        }
        let sellable = pos.collateral.saturating_sub(min_collateral);
        let sellable_worth = Self::sale_value(netuid, sellable);
        let (alpha_sold, burned) = if sellable > 0 && sellable_worth >= due {
            let alpha_sold = Self::alpha_to_raise(netuid, sellable, sellable_worth, due);
            let burned = Self::sell_and_burn(netuid, alpha_sold);
            (alpha_sold, burned)
        } else {
            ensure!(*remaining_tao_in > 0, Error::<T>::CloseInsolvent);
            let (alpha_sold, burned_from_alpha) = if sellable > 0 {
                (sellable, Self::sell_and_burn(netuid, sellable))
            } else {
                (0, 0)
            };
            let deficit = due.saturating_sub(burned_from_alpha);
            ensure!(deficit <= *remaining_tao_in, Error::<T>::CloseInsolvent);
            Self::burn_exact(who, deficit)?;
            *remaining_tao_in = remaining_tao_in.saturating_sub(deficit);
            (alpha_sold, burned_from_alpha.saturating_add(deficit))
        };
        pos.collateral = pos.collateral.saturating_sub(alpha_sold);
        Self::lower_collateral_total(netuid, alpha_sold);
        if alpha_sold > 0 || burned > 0 {
            Self::deposit_event(Event::LongInterestCharged {
                who: who.clone(),
                netuid,
                burned,
                alpha_sold,
                rate_bps,
            });
        }
        Ok(LongInterest {
            due,
            alpha_sold,
            burned,
        })
    }

    /// Removes `BuyLongLockedCollateral(netuid, who)` and reconciles `LockingColdkeys`
    /// for `hotkey`, removing the reverse entry only when neither an ordinary `Lock`
    /// nor a surviving `BuyLongLockedCollateral` references `hotkey`.
    pub(crate) fn remove_buy_long_locked_collateral(
        netuid: NetUid,
        who: &T::AccountId,
        hotkey: &T::AccountId,
    ) {
        crate::BuyLongLockedCollateral::<T>::remove(netuid, who);
        Self::reconcile_buy_long_locking_coldkey(netuid, who, hotkey);
    }

    /// Removes `LockingColdkeys(netuid, hotkey, who)` when neither an ordinary `Lock`
    /// nor a surviving `BuyLongLockedCollateral` references `hotkey`.
    pub(crate) fn reconcile_buy_long_locking_coldkey(
        netuid: NetUid,
        who: &T::AccountId,
        hotkey: &T::AccountId,
    ) {
        let has_ordinary_lock = pallet_subtensor::Lock::<T>::contains_key((who, netuid, hotkey));
        let has_buy_long_lock = crate::BuyLongLockedCollateral::<T>::get(netuid, who)
            .is_some_and(|(source, _)| source == *hotkey);
        if !has_ordinary_lock && !has_buy_long_lock {
            pallet_subtensor::Pallet::<T>::maybe_remove_locking_coldkey(hotkey, netuid, who);
        }
    }

    /// Reduces the separated conviction state to its shortfall below `remaining_collateral`.
    /// Debt sales consume unlocked and levered alpha before conviction-backed collateral.
    pub(crate) fn reduce_buy_long_locked_collateral(
        netuid: NetUid,
        who: &T::AccountId,
        remaining_collateral: u64,
    ) {
        let Some(pos) = crate::BuyLongPositions::<T>::get(netuid, who) else {
            return;
        };
        let Some((source, collateral_lock)) = crate::BuyLongLockedCollateral::<T>::get(netuid, who)
        else {
            return;
        };
        let Some(remaining) = pallet_subtensor::Pallet::<T>::lending_reduce_buy_long_lock(
            netuid,
            who,
            &pos.hotkey,
            collateral_lock,
            AlphaBalance::from(remaining_collateral),
        ) else {
            return;
        };
        if remaining.is_zero() {
            Self::remove_buy_long_locked_collateral(netuid, who, &source);
        } else {
            crate::BuyLongLockedCollateral::<T>::insert(netuid, who, (source, remaining));
        }
    }

    /// Returns `alpha` of the collateral of a long, of either kind, to a stake of its
    /// holder `who`: to the hotkey of the open, or, if that hotkey cannot take the stake
    /// as a position the holder can use, to the subnet's owner hotkey, with an event.
    /// Fails, and moves nothing, if neither can take it: the caller then refuses its
    /// operation, and the alpha stays on the position's books.
    pub(crate) fn return_collateral(
        netuid: NetUid,
        who: &T::AccountId,
        hotkey: &T::AccountId,
        alpha: u64,
        buy: bool,
    ) -> DispatchResult {
        let collateral_lock = buy
            .then(|| crate::BuyLongLockedCollateral::<T>::get(netuid, who))
            .flatten();
        let (taken_by, moved_lock) = pallet_subtensor::Pallet::<T>::lending_return_stake_for(
            netuid,
            who,
            hotkey,
            AlphaBalance::from(alpha),
            collateral_lock,
        )?;
        if let Some(remaining) = moved_lock {
            if remaining.is_zero() {
                Self::remove_buy_long_locked_collateral(netuid, who, hotkey);
            } else if taken_by == *hotkey {
                pallet_subtensor::Pallet::<T>::lending_merge_returned_buy_long_lock(
                    who, netuid, hotkey, remaining,
                );
                crate::BuyLongLockedCollateral::<T>::remove(netuid, who);
            } else {
                pallet_subtensor::Pallet::<T>::lending_migrate_existing_locks_to_hotkey(
                    who, netuid, &taken_by,
                );
                let preserve_conviction =
                    pallet_subtensor::Pallet::<T>::conviction_survives_hotkey_change(
                        hotkey, &taken_by,
                    );
                if let Some(moved) = pallet_subtensor::Pallet::<T>::lending_lock_after_migration(
                    who,
                    netuid,
                    hotkey,
                    &taken_by,
                    &remaining,
                    None,
                    None,
                    None,
                    None,
                    preserve_conviction,
                ) {
                    pallet_subtensor::Pallet::<T>::lending_merge_returned_buy_long_lock(
                        who, netuid, &taken_by, moved,
                    );
                }
                Self::remove_buy_long_locked_collateral(netuid, who, hotkey);
            }
        }
        if taken_by != *hotkey {
            Self::deposit_event(Event::CollateralReturnedToOwnerHotkey {
                who: who.clone(),
                netuid,
                hotkey: hotkey.clone(),
                owner_hotkey: taken_by,
                alpha,
            });
        }
        Ok(())
    }

    /// Whether a long of either kind opened at `opened_at` has reached its maximum
    /// duration at `now`: its end window has started.
    pub(crate) fn long_is_due(opened_at: BlockNumberFor<T>, now: BlockNumberFor<T>) -> bool {
        Self::ends_from(Side::Long, opened_at) <= now
    }

    /// Removes every record of a long that ended (a close, a default, an expiry or a
    /// dissolution settlement): the position, its scheduled charge, its expiry entry, the
    /// holder's entry and the count, and takes its lifted TAO off the subnet's lift total
    /// and the collateral it still held off the collateral total. Moves no funds and no
    /// alpha.
    pub(crate) fn retire_long(netuid: NetUid, who: &T::AccountId, pos: &LongOf<T>) {
        crate::LongFlowOpened::<T>::remove(netuid, who);
        LongPositions::<T>::remove(netuid, who);
        Self::dec_holder_hotkey_use(who, &pos.hotkey);
        Self::drop_position_records(Side::Long, netuid, who, pos.charge_by, pos.opened_at);
        // The long no longer uses its hotkey: the hotkey leaves the holder's list of
        // staking hotkeys if no stake and no other open long keep it there.
        pallet_subtensor::Pallet::<T>::lending_release_staking_hotkey(who, &pos.hotkey);
        Self::lower_lift_total(netuid, pos.lifted_tao);
        Self::lower_collateral_total(netuid, pos.collateral);
        // Settle averages stay continuous for the trading subnet; only cleanup clears them.
        Self::drop_idle_debt_index(netuid);
    }

    /// Defaults a long whose accrued interest has just been settled (`interest`): the pool
    /// keeps the collateral whose sale would pay the lifted TAO ([`Self::alpha_to_raise`]),
    /// and gets the lifted alpha back; the rest of the collateral goes back to the holder's
    /// stake; and the position is removed. The lifted TAO stays with the holder. A long
    /// owes no interest here: its interest is always paid when it is settled.
    ///
    /// If the pool cannot make the trade that sizes the kept collateral (its sale value is
    /// zero), all of the long's alpha goes into the pool and nothing goes to the holder.
    ///
    /// The one way this fails: the collateral that goes back cannot be returned to a stake
    /// the holder can use ([`Self::return_collateral`]). Nothing has moved then, and the
    /// caller keeps the long open.
    pub(crate) fn default_long(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &LongOf<T>,
        interest: &LongInterest,
        cause: DefaultCause,
    ) -> DispatchResult {
        let worth = Self::sale_value(netuid, pos.collateral);
        let alpha_kept = Self::alpha_to_raise(netuid, pos.collateral, worth, pos.lifted_tao);
        let alpha_refunded = pos.collateral.saturating_sub(alpha_kept);
        Self::return_collateral(netuid, who, &pos.hotkey, alpha_refunded, false)?;
        pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
            netuid,
            AlphaBalance::from(pos.lifted_alpha.saturating_add(alpha_kept)),
        );
        Self::retire_long(netuid, who, pos);
        let who = who.clone();
        let (lifted_tao, lifted_alpha) = (pos.lifted_tao, pos.lifted_alpha);
        let tao_burned = interest.burned;
        Self::deposit_event(match cause {
            DefaultCause::Charge => Event::LongDefaulted {
                who,
                netuid,
                lifted_tao,
                lifted_alpha,
                alpha_kept,
                alpha_refunded,
                tao_burned,
            },
            DefaultCause::Expiry => Event::LongExpired {
                who,
                netuid,
                lifted_tao,
                lifted_alpha,
                alpha_kept,
                alpha_refunded,
                tao_burned,
            },
        });
        Ok(())
    }

    /// Charges one long whose charge was just taken, and schedules its next charge or
    /// defaults it: a long with no collateral left after its charge defaults. Returns
    /// whether the long defaulted. Nothing here can fail.
    pub(crate) fn charge_long_due(
        netuid: NetUid,
        who: &T::AccountId,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) -> bool {
        let Some(mut pos) = LongPositions::<T>::get(netuid, who) else {
            return false;
        };
        if Self::is_dissolving(netuid) {
            // The dissolution settles this long.
            return false;
        }
        let rates = Self::rate_sums(netuid, now, lending);
        let interest = Self::settle_long_interest(
            netuid,
            who,
            &mut pos,
            &rates,
            &LongParamsStore::<T>::get(),
            false,
        );
        // A long with no collateral left defaults: nothing goes back to the holder, so
        // this default cannot fail. A long whose expiry was refused (`Self::expire_long`)
        // is tried again here.
        if (pos.collateral == 0 || Self::expiry_was_refused(Side::Long, netuid, who, &pos, now))
            && with_storage_layer(|| {
                let cause = if pos.collateral == 0 {
                    DefaultCause::Charge
                } else {
                    DefaultCause::Expiry
                };
                Self::default_long(netuid, who, &pos, &interest, cause)
            })
            .is_ok()
        {
            return true;
        }
        pos.charge_by = Self::next_charge_by(now, lending.charge_interval_blocks);
        Self::schedule_charge(Side::Long, netuid, who, pos.charge_by);
        LongPositions::<T>::insert(netuid, who, pos);
        false
    }

    /// Whether the end of a long of `side` was refused: the long has reached its maximum
    /// duration and its end is no longer scheduled. The hook takes the end of a long out
    /// of the schedule when it tries to end it.
    pub(crate) fn expiry_was_refused(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        pos: &LongOf<T>,
        now: BlockNumberFor<T>,
    ) -> bool {
        Self::long_is_due(pos.opened_at, now)
            && !Self::end_is_scheduled(side, netuid, who, pos.opened_at)
    }

    /// Ends one long whose end has fired: settles its accrued interest from its collateral,
    /// then defaults it. What the long owes at its end is its lifted TAO and no interest.
    /// The chain does not take the lifted TAO from the holder.
    ///
    /// If the collateral that goes back cannot be returned to a stake the holder can use,
    /// the end is refused: nothing of it is kept, and the long stays open, with no end
    /// scheduled. It keeps paying interest, the chain tries the default again at each of
    /// its charges ([`Self::charge_long_due`]), and the holder can close it.
    pub(crate) fn expire_long(
        netuid: NetUid,
        who: &T::AccountId,
        pos: LongOf<T>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) {
        let hotkey = pos.hotkey.clone();
        let ended = with_storage_layer(|| {
            let mut pos = pos;
            let rates = Self::rate_sums(netuid, now, lending);
            let interest = Self::settle_long_interest(
                netuid,
                who,
                &mut pos,
                &rates,
                &LongParamsStore::<T>::get(),
                false,
            );
            Self::default_long(netuid, who, &pos, &interest, DefaultCause::Expiry)
        });
        if ended.is_err() {
            Self::deposit_event(Event::CollateralReturnRefused {
                who: who.clone(),
                netuid,
                hotkey,
            });
        }
    }

    /// `open_long`: the nine checks of the spec in their order, then the position. The whole
    /// call is one storage layer: a refused open leaves nothing behind.
    pub(crate) fn do_open_long(
        who: &T::AccountId,
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        with_storage_layer(|| Self::open_long_in_layer(who, netuid, lifted_tao, collateral, hotkey))
    }

    fn open_long_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        Self::ensure_long_open_allowed(netuid)?;
        ensure!(
            !LongPositions::<T>::contains_key(netuid, who),
            Error::<T>::PositionExists
        );
        ensure!(
            HolderPositions::<T>::decode_len(who).unwrap_or(0)
                < MaxPositionsPerHolderStore::<T>::get() as usize,
            Error::<T>::TooManyPositions
        );
        // The pool of the start of this block. There is none in the block in which the
        // first switch was turned on: longs open from the next block.
        let start = Self::block_start_pool(netuid).ok_or(Error::<T>::LongingDisabled)?;
        let lifted_alpha = Self::checked_lift(netuid, lifted_tao, collateral, &start)?;
        ensure!(
            pallet_subtensor::Pallet::<T>::get_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey, who, netuid
            )
            .to_u64()
                >= collateral,
            Error::<T>::InsufficientStake
        );

        // Commit.
        let lending = LendingParamsStore::<T>::get();
        let now = frame_system::Pallet::<T>::block_number();
        pallet_subtensor::Pallet::<T>::lending_take_stake(
            netuid,
            who,
            hotkey,
            AlphaBalance::from(collateral),
        )
        .map_err(|_| Error::<T>::InsufficientStake)?;
        pallet_subtensor::Pallet::<T>::lending_lift(
            netuid,
            who,
            TaoBalance::from(lifted_tao),
            AlphaBalance::from(lifted_alpha),
        )?;

        if pallet_subtensor::FlowNet::<T>::contains_key(netuid) {
            pallet_subtensor::Pallet::<T>::flow_borrow_out(netuid, lifted_tao.into());
            crate::LongFlowOpened::<T>::insert(
                netuid,
                who,
                pallet_subtensor::Pallet::<T>::flow_clock(),
            );
        }
        let charge_by = Self::next_charge_by(now, lending.charge_interval_blocks);
        let seen = Self::open_debt_index(netuid, now, &lending).rates;
        let pos = LongOf::<T> {
            lifted_tao,
            lifted_alpha,
            collateral,
            hotkey: hotkey.clone(),
            opened_at: now,
            accrual: LongAccrual { seen, remainder: 0 },
            charge_by,
        };
        LongPositions::<T>::insert(netuid, who, pos);
        Self::inc_holder_hotkey_use(who, hotkey);
        Self::add_position_records(Side::Long, netuid, who, charge_by, now)?;
        LongLiftTotal::<T>::insert(
            netuid,
            LongLiftTotal::<T>::get(netuid)
                .checked_add(lifted_tao)
                .ok_or(Error::<T>::Overflow)?,
        );
        LongCollateralTotal::<T>::insert(
            netuid,
            LongCollateralTotal::<T>::get(netuid)
                .checked_add(collateral)
                .ok_or(Error::<T>::Overflow)?,
        );
        Self::deposit_event(Event::LongOpened {
            who: who.clone(),
            netuid,
            lifted_tao,
            lifted_alpha,
            collateral,
        });
        Ok(())
    }

    /// `close_long`: settles the accrued interest from the collateral, takes `L` from the
    /// holder, puts it and the lifted alpha back into the pool, returns what is left of the
    /// collateral to the holder's stake and removes the position. The holder's free balance
    /// pays `L` and never interest. The interest sale runs before the check that follows
    /// it, so the whole call is one storage layer: a refused close leaves nothing behind.
    pub(crate) fn do_close_long(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<LongClosed, DispatchError> {
        with_storage_layer(|| Self::close_long_in_layer(who, netuid))
    }

    fn close_long_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
    ) -> Result<LongClosed, DispatchError> {
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        let mut pos = LongPositions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
        let now = frame_system::Pallet::<T>::block_number();
        let lending = LendingParamsStore::<T>::get();
        let rates = Self::rate_sums(netuid, now, &lending);
        let interest = Self::settle_long_interest(
            netuid,
            who,
            &mut pos,
            &rates,
            &LongParamsStore::<T>::get(),
            false,
        );
        ensure!(
            CurrencyOf::<T>::reducible_balance(who, Preservation::Preserve, Fortitude::Polite)
                .to_u64()
                >= pos.lifted_tao,
            Error::<T>::InsufficientBalance
        );
        pallet_subtensor::Pallet::<T>::lending_return_lift(
            netuid,
            who,
            TaoBalance::from(pos.lifted_tao),
            AlphaBalance::from(pos.lifted_alpha),
        )
        .map_err(|_| Error::<T>::InsufficientBalance)?;
        if let Some(opened) = crate::LongFlowOpened::<T>::get(netuid, who) {
            pallet_subtensor::Pallet::<T>::flow_borrow_repay(
                netuid,
                pos.lifted_tao,
                pos.lifted_tao,
                opened,
            );
        }
        // The collateral goes back to a stake the holder can use, or the close is refused.
        Self::return_collateral(netuid, who, &pos.hotkey, pos.collateral, false)?;
        Self::retire_long(netuid, who, &pos);
        Self::deposit_event(Event::LongClosed {
            who: who.clone(),
            netuid,
            lifted_tao: pos.lifted_tao,
            lifted_alpha: pos.lifted_alpha,
            interest_burned: interest.burned,
            collateral_returned: pos.collateral,
        });
        Ok(LongClosed {
            lifted_tao: pos.lifted_tao,
            lifted_alpha: pos.lifted_alpha,
            interest,
            collateral_returned: pos.collateral,
        })
    }
}
