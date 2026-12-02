//! Longs (`docs/lending/SPEC-longs.md`): the holder's operations (`open_long`,
//! `add_long_collateral`, `add_long_interest`, `close_long`) and the pieces the other paths
//! share with them: the sale value of the collateral, the interest of a long, its default
//! and the removal of a position.
//!
//! A long trades nothing. Its open takes alpha out of the holder's stake as collateral `A`
//! and lifts `L` TAO and `floor(L * R / T)` alpha out of the pool, the pool's own ratio, so
//! the price does not move. The holder gets `L`. A close puts back exactly what was lifted.
//!
//! The collateral is valued by what the pool would pay for it: `sale(A)`, the swap's own
//! simulation of a sale, after price impact and fees ([`Pallet::sale_value`]). The cover of
//! an open reads it before the lift. The interest rate and a default read it on the live
//! pool, with the lift still out.
//!
//! Interest. A long owes interest on `L`, from its interest balance `I`, a TAO balance in
//! its custody. The base rate and the cap of every block count in full, from the subnet's
//! rate sums (`interest`, `math::RateSums`). The utilisation `u = (L + accrued) / sale(A)`
//! is read at each accrual (a scheduled charge, an interest top-up, a close, an expiry, a
//! settlement) and applies to the blocks since the one before: `sale(A)` is a swap
//! simulation of one long's collateral, which the chain does not run for every long in
//! every block. A long whose collateral is worth more than what it owes, the usual case,
//! pays the base rate of each block, to the rao.
//!
//! The default. A long defaults at a scheduled charge its interest balance cannot pay, and
//! at its expiry. The pool keeps the least collateral whose sale would pay what the long
//! owes (`L` plus unpaid interest), or all of it if no part would; the lifted alpha and the
//! kept collateral go into the pool, and the rest of the collateral goes back to the
//! holder's stake. The lifted TAO stays with the holder. Nothing here can fail.

use frame_support::{
    dispatch::DispatchResult,
    ensure,
    storage::with_storage_layer,
    traits::{
        Get,
        tokens::{Fortitude, Preservation, fungible::Inspect, fungible::Mutate},
    },
};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{SubnetAlphaIn, SubnetMechanism, SubnetTAO};
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use crate::{
    Config, Error, Event, HolderPositions, IsLongingEnabled, LendingParamsStore, LongLiftTotal,
    LongParamsStore, LongPositions, Pallet,
    math::{RateSums, bisect_smallest, lifted_alpha, long_cover, smallest_input, within_share},
    params::LendingParams,
    positions::{FEE_DEN, MAX_QUOTE_PROBES},
    types::{LongAccrual, LongPosition, Side},
};

type CurrencyOf<T> = <T as pallet_subtensor::Config>::Currency;

/// A long as stored.
pub type LongOf<T> = LongPosition<<T as frame_system::Config>::AccountId, BlockNumberFor<T>>;

/// What an open of a long would do: the amounts its checks read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lift {
    /// The alpha lifted with `L`: `floor(L * R / T)`.
    pub lifted_alpha: u64,
    /// `sale(A)`: what the pool would pay for the collateral, before the lift.
    pub sale_value: u64,
    /// The cover `M * L`, rounded up; `None` if it does not fit `u64`.
    pub cover: Option<u64>,
}

/// What a close of a long did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LongClosed {
    /// `L`: the TAO taken from the holder and put back into the pool.
    pub lifted_tao: u64,
    /// The alpha put back into the pool.
    pub lifted_alpha: u64,
    /// The collateral returned to the holder's stake.
    pub collateral: u64,
    /// Interest settled from the interest balance and burned.
    pub interest: u64,
    /// What was left of the interest balance, refunded to the holder.
    pub refund: u64,
}

/// Why a long is being defaulted: the event it deposits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DefaultCause {
    /// A scheduled charge the interest balance could not pay.
    MissedCharge,
    /// The maximum duration.
    Expiry,
}

impl<T: Config> Pallet<T> {
    /// `sale(A)`: the TAO a sale of `alpha` into the pool of `netuid` would pay now, by the
    /// swap's own simulation, after price impact and fees, rounded down. Zero if the pool
    /// would refuse the sale.
    #[must_use]
    pub fn sale_value(netuid: NetUid, alpha: u64) -> u64 {
        pallet_subtensor::Pallet::<T>::lending_sim_sell(netuid, AlphaBalance::from(alpha)).to_u64()
    }

    /// Checks 1 to 3 of an open of a long: longing is on, the subnet is not being dissolved
    /// and it is in the emission set.
    pub(crate) fn ensure_long_open_allowed(netuid: NetUid) -> DispatchResult {
        ensure!(IsLongingEnabled::<T>::get(), Error::<T>::LongingDisabled);
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        ensure!(
            pallet_subtensor::Pallet::<T>::lending_in_emission_set(netuid),
            Error::<T>::SubnetNotInEmission
        );
        Ok(())
    }

    /// Checks 5 to 7 of an open of a long, and the amounts check 8 reads: the size, what the
    /// lift leaves in the pool, the minimum size and the lift cap, in that order. Reads
    /// only: nothing is lifted here, so the sale value is the one of the pool before the
    /// lift.
    pub(crate) fn check_lift(
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
    ) -> Result<Lift, DispatchError> {
        let long = LongParamsStore::<T>::get();
        let lending = LendingParamsStore::<T>::get();
        ensure!(lifted_tao > 0, Error::<T>::InvalidAmount);
        let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
        let pool_alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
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
        Ok(Lift {
            lifted_alpha,
            sale_value: Self::sale_value(netuid, collateral),
            cover: long_cover(lifted_tao, long.cover_bps),
        })
    }

    /// Takes `lifted` out of the lift total of `netuid`.
    fn lower_lift_total(netuid: NetUid, lifted: u64) {
        Self::set_book::<LongLiftTotal<T>>(
            netuid,
            LongLiftTotal::<T>::get(netuid).saturating_sub(lifted),
        );
    }

    /// Accrues `pos` to the rate sums `rates` of its subnet, with the sale value of its
    /// collateral read now, and burns the interest its interest balance pays. Then writes
    /// the balance down to what custody holds, if the burn left dust the chain removed.
    /// Returns the interest burned.
    ///
    /// This is the accrual of a touch, of a scheduled charge, of an expiry and of a
    /// settlement. It never defaults the long: interest the balance cannot pay stays due.
    pub(crate) fn settle_long_interest(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &mut LongOf<T>,
        custody: &T::AccountId,
        rates: &RateSums,
        lending: &LendingParams,
    ) -> u64 {
        let sale = Self::sale_value(netuid, pos.collateral);
        let rate_bps = pos.rate_bps(
            sale,
            Self::base_rate_bps(netuid, lending),
            lending.rate_cap_bps,
        );
        let amount = pos.accrue_to(rates, sale);
        if amount == 0 {
            return 0;
        }
        let burned = Self::burn(custody, amount);
        Self::deposit_event(Event::LongInterestCharged {
            who: who.clone(),
            netuid,
            burned,
            rate_bps,
        });
        Self::follow_long_custody(pos, custody);
        burned
    }

    /// Removes every record of a long that ended (a close, a default, an expiry or a
    /// dissolution settlement): the position, its scheduled charge, its expiry entry, the
    /// holder's entry and the count, and takes its lifted TAO off the subnet's lift total.
    /// Moves no funds and no alpha.
    pub(crate) fn retire_long(netuid: NetUid, who: &T::AccountId, pos: &LongOf<T>) {
        LongPositions::<T>::remove(netuid, who);
        Self::drop_position_records(Side::Long, netuid, who, pos.charge_at, pos.opened_at);
        Self::lower_lift_total(netuid, pos.lifted_tao);
        Self::drop_idle_debt_index(netuid);
    }

    /// The collateral the pool keeps at a default of a long that owes `debt`: the least part
    /// of `collateral` whose sale would pay at least `debt` now, or all of it if no part
    /// would. Every candidate is priced by the swap's own simulation.
    ///
    /// The search starts at the pool invariant's own answer and corrects it against the
    /// simulation. If that does not find the amount within its probes, a bisection of the
    /// whole collateral does: its result pays `debt` and is above the least such amount by
    /// at most `collateral / 2^MAX_QUOTE_PROBES`, in favour of the pool.
    #[must_use]
    pub fn collateral_for_debt(netuid: NetUid, collateral: u64, debt: u64) -> u64 {
        if debt == 0 {
            return 0;
        }
        if Self::sale_value(netuid, collateral) < debt {
            return collateral;
        }
        let pays = |alpha: u64| Self::sale_value(netuid, alpha) >= debt;
        Self::sale_cost_estimate(netuid, debt)
            .and_then(|estimate| smallest_input(estimate.min(collateral), pays, MAX_QUOTE_PROBES))
            .filter(|kept| *kept <= collateral)
            .unwrap_or_else(|| bisect_smallest(0, collateral, pays, MAX_QUOTE_PROBES))
    }

    /// Where [`Self::collateral_for_debt`] starts its search: the alpha whose sale pays
    /// `tao_out` by the pool invariant, `X * ((T / (T - t))^(w_quote / w_base) - 1)`, grossed
    /// up by the swap fee. Only a starting point: the search corrects it against the swap's
    /// simulation. `None` if the invariant has no answer.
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
            .get_base_needed_for_quote(pool_tao, pool_alpha, tao_out);
        if net == 0 {
            return None;
        }
        let fee = u128::from(pallet_subtensor_swap::FeeRate::<T>::get(netuid));
        let keep = FEE_DEN.saturating_sub(fee).max(1);
        u64::try_from(
            u128::from(net)
                .saturating_mul(FEE_DEN)
                .saturating_add(keep.saturating_sub(1))
                .checked_div(keep)?,
        )
        .ok()
    }

    /// Defaults a long whose accrued interest has just been settled as far as its interest
    /// balance went (`tao_burned`): what is left of the balance goes back to the holder, the
    /// pool keeps the collateral that pays what the long owes ([`Self::collateral_for_debt`])
    /// and gets the lifted alpha back, the rest of the collateral goes back to the holder's
    /// stake, and the position is removed. The lifted TAO stays with the holder.
    pub(crate) fn default_long(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &LongOf<T>,
        custody: &T::AccountId,
        tao_burned: u64,
        cause: DefaultCause,
    ) {
        let refund = Self::sweep(custody, who);
        let unpaid_interest = pos.accrual.due;
        let alpha_kept = Self::collateral_for_debt(netuid, pos.collateral, pos.debt());
        let alpha_refunded = pos.collateral.saturating_sub(alpha_kept);
        pallet_subtensor::Pallet::<T>::lending_return_stake(
            netuid,
            who,
            &pos.hotkey,
            AlphaBalance::from(alpha_refunded),
        );
        pallet_subtensor::Pallet::<T>::lending_deposit_alpha(
            netuid,
            AlphaBalance::from(pos.lifted_alpha.saturating_add(alpha_kept)),
        );
        Self::retire_long(netuid, who, pos);
        let who = who.clone();
        let (lifted_tao, lifted_alpha) = (pos.lifted_tao, pos.lifted_alpha);
        Self::deposit_event(match cause {
            DefaultCause::MissedCharge => Event::LongDefaulted {
                who,
                netuid,
                lifted_tao,
                lifted_alpha,
                alpha_kept,
                alpha_refunded,
                unpaid_interest,
                tao_burned,
                refund,
            },
            DefaultCause::Expiry => Event::LongExpired {
                who,
                netuid,
                lifted_tao,
                lifted_alpha,
                alpha_kept,
                alpha_refunded,
                unpaid_interest,
                tao_burned,
                refund,
            },
        });
    }

    /// Charges one long whose `Due` entry was just taken, and schedules its next charge or
    /// defaults it: a charge the interest balance cannot pay is a default. Returns whether
    /// it defaulted. Nothing here can fail.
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
            // The dissolution settles this long and charges its interest then.
            return false;
        }
        let custody = Self::long_custody_of(who, netuid, pos.opened_at);
        let rates = Self::rate_sums(netuid, now, lending);
        let burned = Self::settle_long_interest(netuid, who, &mut pos, &custody, &rates, lending);
        if pos.accrual.due > 0 {
            Self::default_long(
                netuid,
                who,
                &pos,
                &custody,
                burned,
                DefaultCause::MissedCharge,
            );
            return true;
        }
        pos.charge_at = Self::grid_block(pos.opened_at, now, lending.charge_interval_blocks);
        Self::schedule_charge(Side::Long, netuid, who, pos.charge_at);
        LongPositions::<T>::insert(netuid, who, pos);
        false
    }

    /// Ends one expired long: charges its accrued interest from its interest balance, then
    /// defaults it. The chain does not take the lifted TAO from the holder.
    pub(crate) fn expire_long(
        netuid: NetUid,
        who: &T::AccountId,
        mut pos: LongOf<T>,
        now: BlockNumberFor<T>,
        lending: &LendingParams,
    ) {
        let custody = Self::long_custody_of(who, netuid, pos.opened_at);
        let rates = Self::rate_sums(netuid, now, lending);
        let burned = Self::settle_long_interest(netuid, who, &mut pos, &custody, &rates, lending);
        Self::default_long(netuid, who, &pos, &custody, burned, DefaultCause::Expiry);
    }

    /// Whether `who` can pay `amount` and keep its account alive.
    fn can_pay(who: &T::AccountId, amount: u64) -> bool {
        CurrencyOf::<T>::reducible_balance(who, Preservation::Preserve, Fortitude::Polite).to_u64()
            >= amount
    }

    /// Moves `amount` of `who` into the interest balance held by `custody`. An amount that
    /// would leave the custody below the existential deposit cannot be held, and is
    /// refused.
    fn fund_interest(who: &T::AccountId, custody: &T::AccountId, amount: u64) -> DispatchResult {
        if amount == 0 {
            return Ok(());
        }
        ensure!(Self::can_pay(who, amount), Error::<T>::InsufficientBalance);
        ensure!(
            Self::balance(custody).saturating_add(amount)
                >= CurrencyOf::<T>::minimum_balance().to_u64(),
            Error::<T>::InvalidAmount
        );
        CurrencyOf::<T>::transfer(
            who,
            custody,
            TaoBalance::from(amount),
            Preservation::Preserve,
        )
        .map_err(|_| Error::<T>::InsufficientBalance)?;
        Ok(())
    }

    /// Takes `amount` of the stake of `who` on `hotkey` for the collateral of a long.
    fn take_collateral(
        netuid: NetUid,
        who: &T::AccountId,
        hotkey: &T::AccountId,
        amount: u64,
    ) -> DispatchResult {
        pallet_subtensor::Pallet::<T>::lending_take_stake(
            netuid,
            who,
            hotkey,
            AlphaBalance::from(amount),
        )
        .map_err(|_| Error::<T>::InsufficientStake.into())
    }

    /// `open_long`: the ten checks of the spec in their order, then the position. The whole
    /// call is one storage layer: a refused open leaves nothing behind.
    pub(crate) fn do_open_long(
        who: &T::AccountId,
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        interest: u64,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        with_storage_layer(|| {
            Self::open_long_in_layer(who, netuid, lifted_tao, collateral, interest, hotkey)
        })
    }

    fn open_long_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
        lifted_tao: u64,
        collateral: u64,
        interest: u64,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        Self::ensure_long_open_allowed(netuid)?;
        ensure!(
            !LongPositions::<T>::contains_key(netuid, who),
            Error::<T>::PositionExists
        );
        ensure!(
            HolderPositions::<T>::decode_len(who).unwrap_or(0)
                < T::MaxPositionsPerHolder::get() as usize,
            Error::<T>::TooManyPositions
        );
        let lift = Self::check_lift(netuid, lifted_tao, collateral)?;
        ensure!(
            lift.cover.is_some_and(|cover| lift.sale_value >= cover),
            Error::<T>::CoverageNotMet
        );
        ensure!(
            pallet_subtensor::Pallet::<T>::get_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey, who, netuid
            )
            .to_u64()
                >= collateral,
            Error::<T>::InsufficientStake
        );
        ensure!(
            Self::can_pay(who, interest),
            Error::<T>::InsufficientBalance
        );

        // Commit.
        let lending = LendingParamsStore::<T>::get();
        let now = frame_system::Pallet::<T>::block_number();
        let custody = Self::long_custody_of(who, netuid, now);
        Self::fund_interest(who, &custody, interest)?;
        Self::take_collateral(netuid, who, hotkey, collateral)?;
        pallet_subtensor::Pallet::<T>::lending_lift(
            netuid,
            who,
            TaoBalance::from(lifted_tao),
            AlphaBalance::from(lift.lifted_alpha),
        )?;

        let charge_at = Self::grid_block(now, now, lending.charge_interval_blocks);
        let seen = Self::open_debt_index(netuid, now, &lending).rates;
        let pos = LongOf::<T> {
            lifted_tao,
            lifted_alpha: lift.lifted_alpha,
            collateral,
            interest,
            hotkey: hotkey.clone(),
            opened_at: now,
            accrual: LongAccrual {
                seen,
                remainder: 0,
                due: 0,
            },
            charge_at,
        };
        LongPositions::<T>::insert(netuid, who, pos);
        Self::add_position_records(Side::Long, netuid, who, charge_at, now)?;
        LongLiftTotal::<T>::insert(
            netuid,
            LongLiftTotal::<T>::get(netuid)
                .checked_add(lifted_tao)
                .ok_or(Error::<T>::Overflow)?,
        );
        Self::deposit_event(Event::LongOpened {
            who: who.clone(),
            netuid,
            lifted_tao,
            lifted_alpha: lift.lifted_alpha,
            collateral,
            interest,
        });
        Ok(())
    }

    /// `add_long_collateral`: adds `amount` of the caller's stake on `hotkey` to `A`. It
    /// settles no interest and does not default the position.
    pub(crate) fn do_add_long_collateral(
        who: &T::AccountId,
        netuid: NetUid,
        amount: u64,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        with_storage_layer(|| {
            ensure!(
                !Self::is_dissolving(netuid),
                Error::<T>::DissolutionInProgress
            );
            let mut pos = LongPositions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
            ensure!(amount > 0, Error::<T>::InvalidAmount);
            pos.collateral = pos
                .collateral
                .checked_add(amount)
                .ok_or(Error::<T>::Overflow)?;
            Self::take_collateral(netuid, who, hotkey, amount)?;
            LongPositions::<T>::insert(netuid, who, pos);
            Self::deposit_event(Event::LongCollateralAdded {
                who: who.clone(),
                netuid,
                amount,
            });
            Ok(())
        })
    }

    /// `add_long_interest`: adds `amount` to `I`, then settles the accrued interest from it.
    /// Adding first means a top-up can fund a charge that is due.
    pub(crate) fn do_add_long_interest(
        who: &T::AccountId,
        netuid: NetUid,
        amount: u64,
    ) -> DispatchResult {
        with_storage_layer(|| {
            ensure!(
                !Self::is_dissolving(netuid),
                Error::<T>::DissolutionInProgress
            );
            let mut pos = LongPositions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
            ensure!(amount > 0, Error::<T>::InvalidAmount);
            let interest = pos
                .interest
                .checked_add(amount)
                .ok_or(Error::<T>::Overflow)?;
            let now = frame_system::Pallet::<T>::block_number();
            let lending = LendingParamsStore::<T>::get();
            let custody = Self::long_custody_of(who, netuid, pos.opened_at);
            Self::fund_interest(who, &custody, amount)?;
            pos.interest = interest;
            let rates = Self::rate_sums(netuid, now, &lending);
            Self::settle_long_interest(netuid, who, &mut pos, &custody, &rates, &lending);
            LongPositions::<T>::insert(netuid, who, pos);
            Self::deposit_event(Event::LongInterestAdded {
                who: who.clone(),
                netuid,
                amount,
            });
            Ok(())
        })
    }

    /// `close_long`: settles the accrued interest, takes `L` from the holder, puts it and
    /// the lifted alpha back into the pool, returns the collateral to the holder's stake,
    /// refunds the rest of the interest balance and removes the position. The interest is
    /// burned before the checks that follow it, so the whole call is one storage layer: a
    /// refused close leaves nothing behind.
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
        let custody = Self::long_custody_of(who, netuid, pos.opened_at);
        let rates = Self::rate_sums(netuid, now, &lending);
        let interest =
            Self::settle_long_interest(netuid, who, &mut pos, &custody, &rates, &lending);
        ensure!(pos.accrual.due == 0, Error::<T>::InsufficientInterest);
        ensure!(
            Self::can_pay(who, pos.lifted_tao),
            Error::<T>::InsufficientBalance
        );
        pallet_subtensor::Pallet::<T>::lending_return_lift(
            netuid,
            who,
            TaoBalance::from(pos.lifted_tao),
            AlphaBalance::from(pos.lifted_alpha),
        )
        .map_err(|_| Error::<T>::InsufficientBalance)?;
        pallet_subtensor::Pallet::<T>::lending_return_stake(
            netuid,
            who,
            &pos.hotkey,
            AlphaBalance::from(pos.collateral),
        );
        Self::retire_long(netuid, who, &pos);
        let refund = Self::sweep(&custody, who);
        Self::deposit_event(Event::LongClosed {
            who: who.clone(),
            netuid,
            lifted_tao: pos.lifted_tao,
            lifted_alpha: pos.lifted_alpha,
            interest_burned: interest,
            refund,
        });
        Ok(LongClosed {
            lifted_tao: pos.lifted_tao,
            lifted_alpha: pos.lifted_alpha,
            collateral: pos.collateral,
            interest,
            refund,
        })
    }
}
