//! The holder's operations on a short (`open_short`, `add_collateral`, `close_short`) and the
//! pieces the other paths share with them: the interest accrual of a touch, the buy-back and
//! the removal of a position.
//!
//! Every trade goes through the swap of `pallet_subtensor`. An open runs its sale first and
//! checks the result afterwards: the proceeds and the pool the checks read are the ones the
//! sale really left, and a failed check rolls the whole call back. A buy-back of an exact
//! amount of alpha is priced by simulating the same swap ([`Pallet::buy_cost`]).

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
use sp_runtime::{DispatchError, SaturatedConversion};
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

use crate::{
    Config, Due, Error, Event, Expiries, HolderPositions, IsShortingEnabled, LendingParamsStore,
    Pallet, Positions, ResidualAlpha, ShortParamsStore, ShortProceedsTotal, SyntheticOutstanding,
    TotalPositions,
    math::{
        ALPHA_SUPPLY_CAP, DebtSums, Price, next_charge_block, short_cover, smallest_input,
        value_floor, within_share,
    },
    params::{LendingParams, ShortParams},
    types::{Position, Side},
};

type CurrencyOf<T> = <T as pallet_subtensor::Config>::Currency;

/// The most swap simulations one buy-back quote runs. An exact estimate costs two.
pub const MAX_QUOTE_PROBES: u32 = 16;

/// The swap fee rate is in parts of `u16::MAX`.
pub(crate) const FEE_DEN: u128 = 65_535;

/// What the mint and sale of an open left, for the checks that follow it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sale {
    /// `P`: the TAO the sale paid. It is on the subnet account until the open moves it.
    pub proceeds: u64,
    /// `floor(q * spot)`: the short's size at the spot price before the sale.
    pub notional: u64,
    /// The cover `M * max(P, q * spot)`, rounded up; `None` if it does not fit `u64`.
    pub cover: Option<u64>,
}

/// What a close did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Closed {
    /// Interest settled from the collateral and burned.
    pub interest: u64,
    /// TAO the buy-back cost.
    pub cost: u64,
    /// TAO refunded to the holder.
    pub refund: u64,
}

impl<T: Config> Pallet<T> {
    /// The spot price of `netuid`: the price of its pool now, in TAO per alpha.
    #[must_use]
    pub fn spot_price(netuid: NetUid) -> Price {
        <T as pallet_subtensor::Config>::SwapInterface::current_alpha_price(netuid.into())
    }

    /// The base rate of `netuid` under `lending`: `min(max(apr, y + m), cap)` with `y` the
    /// yearly yield of the subnet's stakers.
    #[must_use]
    pub fn base_rate_bps(netuid: NetUid, lending: &LendingParams) -> u32 {
        lending.base_rate_bps(pallet_subtensor::Pallet::<T>::lending_staker_yield_bps(
            netuid,
        ))
    }

    /// Whether `netuid` is being dissolved. From its dissolution flag until its cleanup ends,
    /// its positions are settled by the dissolution alone.
    #[must_use]
    pub fn is_dissolving(netuid: NetUid) -> bool {
        pallet_subtensor::Pallet::<T>::lending_is_dissolving(netuid)
    }

    /// Sets a per-subnet book, and removes the entry of a book that is empty.
    pub(crate) fn set_book<S>(netuid: NetUid, value: u64)
    where
        S: frame_support::storage::StorageMap<NetUid, u64, Query = u64>,
    {
        if value == 0 {
            S::remove(netuid);
        } else {
            S::insert(netuid, value);
        }
    }

    /// Takes `proceeds` out of the proceeds total of `netuid`.
    pub(crate) fn lower_proceeds_total(netuid: NetUid, proceeds: u64) {
        if proceeds > 0 {
            Self::set_book::<ShortProceedsTotal<T>>(
                netuid,
                ShortProceedsTotal::<T>::get(netuid).saturating_sub(proceeds),
            );
        }
    }

    /// Accrues `pos` to the debt sums `sums` of its subnet and burns the interest its
    /// collateral pays. Then writes the books down to what custody holds, if the burn left
    /// dust the chain removed. Returns the interest burned.
    ///
    /// This is the accrual of a touch and of a scheduled charge. It never defaults the
    /// position: interest the collateral cannot pay stays due.
    pub(crate) fn settle_interest(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &mut Position<BlockNumberFor<T>>,
        custody: &T::AccountId,
        sums: &DebtSums,
        lending: &LendingParams,
    ) -> u64 {
        let before = *pos;
        let amount = pos.accrue_to(sums);
        if amount == 0 {
            return 0;
        }
        let burned = Self::burn(custody, amount);
        let rate_bps = before.rate_bps(
            Self::spot_price(netuid),
            Self::base_rate_bps(netuid, lending),
            lending.rate_cap_bps,
        );
        Self::deposit_event(Event::InterestCharged {
            who: who.clone(),
            netuid,
            burned,
            rate_bps,
        });
        let written_off = Self::follow_custody(pos, custody);
        Self::lower_proceeds_total(netuid, written_off);
        burned
    }

    /// Removes every record of a short that ended (a close, an expiry, a default or a
    /// dissolution settlement): the position, its scheduled charge, its expiry entry, the
    /// holder's entry and the count, and takes it off the subnet's books. `residual` is the
    /// part of `q` that was not bought back; it moves to `ResidualAlpha`. Moves no funds.
    pub(crate) fn retire(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &Position<BlockNumberFor<T>>,
        residual: u64,
    ) {
        Positions::<T>::remove(netuid, who);
        Self::drop_position_records(Side::Short, netuid, who, pos.charge_at, pos.opened_at);
        let outstanding = SyntheticOutstanding::<T>::get(netuid).saturating_sub(pos.q);
        Self::set_book::<SyntheticOutstanding<T>>(netuid, outstanding);
        Self::drop_idle_debt_index(netuid);
        Self::lower_proceeds_total(netuid, pos.proceeds);
        if residual > 0 {
            ResidualAlpha::<T>::mutate(netuid, |total| *total = total.saturating_add(residual));
        }
    }

    /// Removes the records a position of either side shares with the other: its scheduled
    /// charge, its expiry entry, the holder's entry and the count.
    pub(crate) fn drop_position_records(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        charge_at: BlockNumberFor<T>,
        opened_at: BlockNumberFor<T>,
    ) {
        Due::<T>::remove(charge_at, (side, netuid, who.clone()));
        Expiries::<T>::remove((side, Self::block_key(opened_at), netuid, who.clone()));
        HolderPositions::<T>::mutate_exists(who, |held| {
            if let Some(list) = held {
                list.retain(|entry| *entry != (side, netuid));
                if list.is_empty() {
                    *held = None;
                }
            }
        });
        TotalPositions::<T>::mutate(|count| *count = count.saturating_sub(1));
    }

    /// Adds the records a new position of either side shares with the other: its first
    /// scheduled charge, its expiry entry, the holder's entry and the count. Refuses a
    /// holder who already holds the most positions.
    pub(crate) fn add_position_records(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        charge_at: BlockNumberFor<T>,
        opened_at: BlockNumberFor<T>,
    ) -> DispatchResult {
        Self::schedule_charge(side, netuid, who, charge_at);
        Expiries::<T>::insert((side, Self::block_key(opened_at), netuid, who.clone()), ());
        HolderPositions::<T>::try_append(who, (side, netuid))
            .map_err(|()| Error::<T>::TooManyPositions)?;
        TotalPositions::<T>::mutate(|count| *count = count.saturating_add(1));
        Ok(())
    }

    /// The smallest TAO input whose buy on `netuid` returns at least `alpha_out` now, fee
    /// included. Every candidate is priced by the swap's own simulation, so a buy of the
    /// result returns at least `alpha_out` on the same state. `None` if the pool cannot sell
    /// that much alpha at any price it accepts.
    #[must_use]
    pub fn buy_cost(netuid: NetUid, alpha_out: u64) -> Option<u64> {
        if alpha_out == 0 {
            return Some(0);
        }
        let estimate = Self::buy_cost_estimate(netuid, alpha_out)?;
        smallest_input(
            estimate,
            |tao| {
                pallet_subtensor::Pallet::<T>::lending_sim_buy(netuid, TaoBalance::from(tao))
                    .is_some_and(|out| out.to_u64() >= alpha_out)
            },
            MAX_QUOTE_PROBES,
        )
    }

    /// Where [`Self::buy_cost`] starts its search: the pool invariant's own answer,
    /// `T * ((X / (X - a))^(w_base / w_quote) - 1)`, grossed up by the swap fee. Only a
    /// starting point: the search corrects it against the swap's simulation.
    fn buy_cost_estimate(netuid: NetUid, alpha_out: u64) -> Option<u64> {
        if SubnetMechanism::<T>::get(netuid) != 1 {
            // A stable subnet trades one for one.
            return Some(alpha_out);
        }
        let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
        let pool_alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
        let left = pool_alpha.checked_sub(alpha_out).filter(|left| *left > 0)?;
        // (left / X)^(w_base / w_quote), in (0, 1].
        let shrink =
            pallet_subtensor_swap::SwapBalancer::<T>::get(netuid).exp_base_quote(left, alpha_out);
        let growth = U64F64::from_num(1)
            .checked_div(shrink)?
            .saturating_sub(U64F64::from_num(1));
        let net = U64F64::from_num(pool_tao)
            .checked_mul(growth)?
            .checked_ceil()?
            .checked_to_num::<u64>()?;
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

    /// Ends a short's custody: buys back up to `q` alpha with at most `funds` of its TAO and
    /// burns it (exactly `q` if `funds` can pay for it, else what `funds` buy), and refunds
    /// everything else custody holds to `who`. Returns the alpha bought, the TAO spent and
    /// the TAO refunded.
    ///
    /// This is the buy-back of the paths that must not fail (a default, an expiry). It is
    /// total: if the pool cannot execute the buy, nothing is bought, nothing is spent and
    /// the TAO goes back to the holder. The refund leaves custody before the buy does, so
    /// the buy never leaves a remainder below the existential deposit behind.
    pub(crate) fn buy_back(
        netuid: NetUid,
        who: &T::AccountId,
        custody: &T::AccountId,
        q: u64,
        funds: u64,
    ) -> (u64, u64, u64) {
        let spend = if q == 0 || funds == 0 {
            0
        } else {
            match Self::buy_cost(netuid, q) {
                Some(cost) if cost <= funds => cost,
                _ => {
                    funds.min(pallet_subtensor::Pallet::<T>::lending_max_buy_input(netuid).to_u64())
                }
            }
        };
        let unspent = Self::balance(custody).saturating_sub(spend);
        let mut refund = Self::pay(custody, who, unspent);
        let (bought, spent) = with_storage_layer(|| {
            pallet_subtensor::Pallet::<T>::lending_buy_and_burn(
                netuid,
                custody,
                TaoBalance::from(spend),
                AlphaBalance::from(q),
            )
        })
        .map_or((0, 0), |burned| (burned.to_u64(), spend));
        refund = refund.saturating_add(Self::sweep(custody, who));
        (bought, spent, refund)
    }

    /// Checks 1 to 3 of an open: shorting is on, the subnet is not being dissolved and it is
    /// in the emission set.
    pub(crate) fn ensure_open_allowed(netuid: NetUid) -> DispatchResult {
        ensure!(IsShortingEnabled::<T>::get(), Error::<T>::ShortingDisabled);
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

    /// Checks 5 to 8 of an open, and the mint and sale they read: the size, the supply cap,
    /// the sale and its slippage bound, the minimum size and the open-interest cap, in that
    /// order. The sale is executed here; the caller's storage layer rolls it back if this or
    /// a later check fails. The proceeds stay on the subnet account.
    ///
    /// The minimum size and the cover read the spot price as it is before the sale: the
    /// short's own sale lowers the price, and must not lower what the short is held to.
    pub(crate) fn mint_and_check(
        netuid: NetUid,
        q: u64,
        min_tao_out: u64,
        short: &ShortParams,
        lending: &LendingParams,
    ) -> Result<Sale, DispatchError> {
        ensure!(q > 0, Error::<T>::InvalidAmount);
        let issued = pallet_subtensor::Pallet::<T>::get_alpha_issuance(netuid).to_u64();
        ensure!(
            issued
                .checked_add(q)
                .is_some_and(|total| total <= ALPHA_SUPPLY_CAP),
            Error::<T>::AlphaSupplyCap
        );
        let spot = Self::spot_price(netuid);
        let proceeds =
            pallet_subtensor::Pallet::<T>::lending_mint_and_sell(netuid, AlphaBalance::from(q))?
                .to_u64();
        ensure!(proceeds >= min_tao_out, Error::<T>::SlippageExceeded);
        let notional = value_floor(q, spot);
        ensure!(
            notional >= lending.min_notional,
            Error::<T>::BelowMinNotional
        );
        let pool_tao_after = SubnetTAO::<T>::get(netuid).to_u64();
        let proceeds_total =
            u128::from(ShortProceedsTotal::<T>::get(netuid)).saturating_add(u128::from(proceeds));
        ensure!(
            within_share(proceeds_total, pool_tao_after, short.max_short_share_bps),
            Error::<T>::ShortInterestCapExceeded
        );
        Ok(Sale {
            proceeds,
            notional,
            cover: short_cover(q, proceeds, spot, short.cover_bps),
        })
    }

    /// `open_short`: the ten checks of the spec in their order, then the position. The sale
    /// runs before the checks that read its result, so the whole call is one storage layer: a
    /// refused open leaves nothing behind, however it was called.
    pub(crate) fn do_open_short(
        who: &T::AccountId,
        netuid: NetUid,
        q: u64,
        collateral: u64,
        min_tao_out: u64,
    ) -> DispatchResult {
        with_storage_layer(|| Self::open_short_in_layer(who, netuid, q, collateral, min_tao_out))
    }

    fn open_short_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
        q: u64,
        collateral: u64,
        min_tao_out: u64,
    ) -> DispatchResult {
        Self::ensure_open_allowed(netuid)?;
        ensure!(
            !Positions::<T>::contains_key(netuid, who),
            Error::<T>::PositionExists
        );
        ensure!(
            HolderPositions::<T>::decode_len(who).unwrap_or(0)
                < T::MaxPositionsPerHolder::get() as usize,
            Error::<T>::TooManyPositions
        );
        let short = ShortParamsStore::<T>::get();
        let lending = LendingParamsStore::<T>::get();
        let sale = Self::mint_and_check(netuid, q, min_tao_out, &short, &lending)?;
        let held = collateral
            .checked_add(sale.proceeds)
            .ok_or(Error::<T>::Overflow)?;
        ensure!(
            sale.cover.is_some_and(|cover| held >= cover),
            Error::<T>::CoverageNotMet
        );
        ensure!(
            CurrencyOf::<T>::reducible_balance(who, Preservation::Preserve, Fortitude::Polite)
                .to_u64()
                >= collateral,
            Error::<T>::InsufficientBalance
        );

        // Commit. Custody is funded with the larger amount first, so neither transfer can
        // leave it below the existential deposit: the cover makes their sum far larger.
        let now = frame_system::Pallet::<T>::block_number();
        let custody = Self::custody_of(who, netuid, now);
        let fund_collateral = || -> DispatchResult {
            if collateral > 0 {
                CurrencyOf::<T>::transfer(
                    who,
                    &custody,
                    TaoBalance::from(collateral),
                    Preservation::Preserve,
                )
                .map_err(|_| Error::<T>::InsufficientBalance)?;
            }
            Ok(())
        };
        let fund_proceeds = || -> DispatchResult {
            if sale.proceeds > 0 {
                pallet_subtensor::Pallet::<T>::transfer_tao_from_subnet(
                    netuid,
                    &custody,
                    TaoBalance::from(sale.proceeds),
                )?;
            }
            Ok(())
        };
        if collateral >= sale.proceeds {
            fund_collateral()?;
            fund_proceeds()?;
        } else {
            fund_proceeds()?;
            fund_collateral()?;
        }

        let charge_at = Self::grid_block(now, now, lending.charge_interval_blocks);
        let seen = Self::open_debt_index(netuid, now, &lending).sums;
        let pos = Position::open(q, sale.proceeds, collateral, now, charge_at, seen);
        Positions::<T>::insert(netuid, who, pos);
        Self::add_position_records(Side::Short, netuid, who, charge_at, now)?;
        SyntheticOutstanding::<T>::insert(
            netuid,
            SyntheticOutstanding::<T>::get(netuid)
                .checked_add(q)
                .ok_or(Error::<T>::Overflow)?,
        );
        ShortProceedsTotal::<T>::insert(
            netuid,
            ShortProceedsTotal::<T>::get(netuid)
                .checked_add(sale.proceeds)
                .ok_or(Error::<T>::Overflow)?,
        );
        Self::deposit_event(Event::PositionOpened {
            who: who.clone(),
            netuid,
            q,
            proceeds: sale.proceeds,
            collateral,
        });
        Ok(())
    }

    /// `add_collateral`: settles the accrued interest, then adds `amount` to `C`.
    pub(crate) fn do_add_collateral(
        who: &T::AccountId,
        netuid: NetUid,
        amount: u64,
    ) -> DispatchResult {
        with_storage_layer(|| Self::add_collateral_in_layer(who, netuid, amount))
    }

    fn add_collateral_in_layer(who: &T::AccountId, netuid: NetUid, amount: u64) -> DispatchResult {
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        let mut pos = Positions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
        ensure!(amount > 0, Error::<T>::InvalidAmount);
        ensure!(
            pos.collateral
                .checked_add(amount)
                .and_then(|collateral| collateral.checked_add(pos.proceeds))
                .is_some(),
            Error::<T>::Overflow
        );
        ensure!(
            CurrencyOf::<T>::reducible_balance(who, Preservation::Preserve, Fortitude::Polite)
                .to_u64()
                >= amount,
            Error::<T>::InsufficientBalance
        );
        let now = frame_system::Pallet::<T>::block_number();
        let lending = LendingParamsStore::<T>::get();
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        // The new collateral reaches custody before the interest leaves it, so the burn
        // cannot leave custody below the existential deposit. The interest is still charged
        // on the position as it stood, from the collateral it had.
        CurrencyOf::<T>::transfer(
            who,
            &custody,
            TaoBalance::from(amount),
            Preservation::Preserve,
        )
        .map_err(|_| Error::<T>::InsufficientBalance)?;
        let sums = Self::debt_sums(netuid, now, &lending);
        Self::settle_interest(netuid, who, &mut pos, &custody, &sums, &lending);
        pos.collateral = pos.collateral.saturating_add(amount);
        Positions::<T>::insert(netuid, who, pos);
        Self::deposit_event(Event::CollateralAdded {
            who: who.clone(),
            netuid,
            amount,
        });
        Ok(())
    }

    /// `close_short`: settles the accrued interest, buys exactly `q` back for at most
    /// `max_tao_in`, burns it, refunds the rest of custody and removes the position. The
    /// interest is burned before the checks on the buy-back, so the whole call is one storage
    /// layer: a refused close leaves nothing behind.
    pub(crate) fn do_close_short(
        who: &T::AccountId,
        netuid: NetUid,
        max_tao_in: u64,
    ) -> Result<Closed, DispatchError> {
        with_storage_layer(|| Self::close_short_in_layer(who, netuid, max_tao_in))
    }

    fn close_short_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
        max_tao_in: u64,
    ) -> Result<Closed, DispatchError> {
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        let mut pos = Positions::<T>::get(netuid, who).ok_or(Error::<T>::NoPosition)?;
        let now = frame_system::Pallet::<T>::block_number();
        let lending = LendingParamsStore::<T>::get();
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        let sums = Self::debt_sums(netuid, now, &lending);
        let interest = Self::settle_interest(netuid, who, &mut pos, &custody, &sums, &lending);
        let cost = Self::buy_cost(netuid, pos.q).ok_or(Error::<T>::SlippageExceeded)?;
        ensure!(cost <= max_tao_in, Error::<T>::SlippageExceeded);
        ensure!(
            u128::from(cost) <= pos.holdings(),
            Error::<T>::CloseInsolvent
        );
        // The refund leaves custody before the buy does, so the buy never leaves a remainder
        // below the existential deposit behind.
        let unspent = Self::balance(&custody).saturating_sub(cost);
        let refund = Self::pay(&custody, who, unspent);
        let burned = pallet_subtensor::Pallet::<T>::lending_buy_and_burn(
            netuid,
            &custody,
            TaoBalance::from(cost),
            AlphaBalance::from(pos.q),
        )?;
        // The cost was priced by the swap's own simulation on this state.
        ensure!(burned.to_u64() == pos.q, Error::<T>::SlippageExceeded);
        Self::retire(netuid, who, &pos, 0);
        let refund = refund.saturating_add(Self::sweep(&custody, who));
        Self::deposit_event(Event::PositionClosed {
            who: who.clone(),
            netuid,
            alpha: pos.q,
            cost,
            refund,
        });
        Ok(Closed {
            interest,
            cost,
            refund,
        })
    }

    /// The first block after `now` on the charge grid of a position opened at `opened_at`.
    pub(crate) fn grid_block(
        opened_at: BlockNumberFor<T>,
        now: BlockNumberFor<T>,
        interval: u32,
    ) -> BlockNumberFor<T> {
        let opened: u64 = opened_at.saturated_into();
        let now: u64 = now.saturated_into();
        next_charge_block(opened, now, interval).saturated_into()
    }
}
