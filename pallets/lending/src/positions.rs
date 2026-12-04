//! The holder's operations on a short (`open_short`, `close_short`) and the pieces the other
//! paths share with them: the interest accrual, the buy-back and the removal of a position.
//! The collateral of a short is fixed at its open: there is no top-up and no withdrawal.
//!
//! Every trade goes through the swap of `pallet_subtensor`. An open runs its sale first and
//! checks the result afterwards: the proceeds the checks read are the ones the sale really
//! paid, and a failed check rolls the whole call back. The spot price and the pool TAO the
//! checks read are those of the start of the block (`pool`), so a trade earlier in the same
//! block does not move them. A buy-back of an exact amount of alpha is priced by the pool
//! formula ([`Pallet::buy_cost`]).
//!
//! Fees ([`Fee`]). The sale of an open and the buy-back of a holder's close pay the swap
//! fee. The trades the chain makes pay none: the interest buy, the buy-back of a default
//! and the buy-back of the chain's close at an expiry.
//!
//! A close takes TAO from the short's custody only, its proceeds and its collateral, and
//! never from the holder's free balance. If they do not pay for all of `q`, the close is
//! refused and the short stays open.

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
        ALPHA_SUPPLY_CAP, DebtSums, Price, buy_back_with_margin, next_charge_block, short_cover,
        value_floor, within_share,
    },
    params::{LendingParams, ShortParams},
    pool::Pool,
    types::{Position, Side},
};

type CurrencyOf<T> = <T as pallet_subtensor::Config>::Currency;

/// The swap fee rate is in parts of `u16::MAX`.
pub(crate) const FEE_DEN: u128 = 65_535;

/// What the mint and sale of an open left, for the checks that follow it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sale {
    /// `P`: the TAO the sale paid. It is on the subnet account until the open moves it.
    pub proceeds: u64,
    /// `floor(q * spot)`: the short's size at the spot price of the pool the checks read.
    pub notional: u64,
    /// The cover `M * max(P, q * spot)`, rounded up; `None` if it does not fit `u64`.
    pub cover: Option<u64>,
}

/// Who closes a short in full.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CloseBy {
    /// Its holder, with `close_short`. The buy-back pays the swap fee.
    Holder,
    /// The chain, at the short's maximum duration or at a later retry. The buy-back pays
    /// no swap fee.
    Chain,
}

impl CloseBy {
    /// The fee the buy-back of this close pays.
    #[must_use]
    pub fn fee(self) -> Fee {
        match self {
            CloseBy::Holder => Fee::Normal,
            CloseBy::Chain => Fee::None,
        }
    }
}

/// The swap fee of a lending trade.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fee {
    /// The fee of any swap: a trade a holder asks for.
    Normal,
    /// No fee: a trade the chain makes for lending (interest, a default, an expiry).
    None,
}

impl Fee {
    /// Whether the swap drops its fee.
    #[must_use]
    pub fn is_free(self) -> bool {
        matches!(self, Fee::None)
    }
}

/// What the buy-back of a default did.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BoughtBack {
    /// The alpha bought and burned.
    pub alpha_bought: u64,
    /// The TAO the buy spent.
    pub tao_spent: u64,
    /// TAO the buy did not spend and that went into the pool with no alpha out.
    pub tao_to_pool: u64,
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
    /// staker yield lending reads, twice the subnet's root proportion.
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

    /// Accrues `pos` to the debt sums `sums` of its subnet and pays the interest its
    /// collateral pays ([`Self::pay_short_interest`]). Then writes the books down to what
    /// custody holds, if the payment left dust the chain removed. Returns the interest
    /// paid, in rao TAO.
    ///
    /// This is the accrual of a close, of a scheduled charge and of an expiry (the chain's
    /// close, and the accrual of a short it could not close). It never defaults the
    /// position: interest the collateral cannot pay stays due until a scheduled charge
    /// defaults the short, and is forgiven at a close.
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
        // The rate of the charge, at the price before the charge's own buy moves it.
        let rate_bps = before.rate_bps(
            Self::spot_price(netuid),
            Self::base_rate_bps(netuid, lending),
            lending.rate_cap_bps,
        );
        let (tao, alpha_burned) = Self::pay_short_interest(netuid, custody, amount);
        Self::deposit_event(Event::InterestCharged {
            who: who.clone(),
            netuid,
            tao,
            alpha_burned,
            rate_bps,
        });
        let written_off = Self::follow_custody(pos, custody);
        Self::lower_proceeds_total(netuid, written_off);
        tao
    }

    /// Pays `amount` rao of interest out of `custody`: buys alpha from the pool with it,
    /// with no swap fee, and burns the alpha. The debt of the short is not lowered by it.
    /// If the pool does not take the buy, the TAO goes into the pool's reserve with no
    /// alpha out. Either way the interest is paid: nothing is retried. Returns the TAO
    /// that left custody and the alpha burned.
    fn pay_short_interest(netuid: NetUid, custody: &T::AccountId, amount: u64) -> (u64, u64) {
        let bought = with_storage_layer(|| {
            pallet_subtensor::Pallet::<T>::lending_buy_and_burn(
                netuid,
                custody,
                TaoBalance::from(amount),
                AlphaBalance::from(u64::MAX),
                true,
            )
        });
        match bought {
            Ok(alpha) => (amount, alpha.to_u64()),
            Err(_) => (Self::into_pool(netuid, custody, amount), 0),
        }
    }

    /// Moves up to `amount` rao of `from` into the pool of `netuid`, with no alpha out: TAO
    /// of a short that a trade of the chain could not spend. Returns the amount the pool
    /// got. It cannot fail. A subnet with no account has no pool: the TAO is burned.
    pub(crate) fn into_pool(netuid: NetUid, from: &T::AccountId, amount: u64) -> u64 {
        match pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid) {
            Some(subnet_account) => {
                let moved = Self::pay(from, &subnet_account, amount);
                pallet_subtensor::Pallet::<T>::lending_deposit_tao(netuid, TaoBalance::from(moved));
                moved
            }
            None => {
                Self::burn(from, amount);
                0
            }
        }
    }

    /// Removes every record of a short that ended (a close by its holder or by the chain,
    /// a default or a dissolution settlement): the position, its scheduled charge, its
    /// expiry entry, the holder's entry and the count, and takes it off the subnet's books.
    /// `residual` is the part of `q` that was not bought back; it moves to `ResidualAlpha`.
    /// Moves no funds.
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

    /// The TAO a buy of `alpha_out` on `netuid` is given, with the swap fee `fee` pays:
    /// the pool formula, rounded up. There is no search. A close pays this amount plus
    /// [`buy_back_with_margin`] and runs the swap once. `None` if the pool has no such
    /// buy: it holds no more alpha than `alpha_out`, or the amount does not fit.
    #[must_use]
    pub fn buy_cost(netuid: NetUid, alpha_out: u64, fee: Fee) -> Option<u64> {
        if alpha_out == 0 {
            return Some(0);
        }
        Self::buy_cost_estimate(netuid, alpha_out, fee)
    }

    /// The pool formula for [`Self::buy_cost`], rounded up:
    /// `T * ((X / (X - a))^(w_base / w_quote) - 1)`, grossed up by the swap fee if the buy
    /// pays one.
    fn buy_cost_estimate(netuid: NetUid, alpha_out: u64, fee: Fee) -> Option<u64> {
        if SubnetMechanism::<T>::get(netuid) != 1 {
            // A stable subnet trades one for one.
            return Some(alpha_out);
        }
        let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
        let pool_alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
        let left = pool_alpha.checked_sub(alpha_out).filter(|left| *left > 0)?;
        // (left / X)^(w_base / w_quote), in (0, 1]. A power that does not fit has no
        // price: the buy is not quoted.
        let shrink = pallet_subtensor_swap::SwapBalancer::<T>::get(netuid)
            .try_exp_base_quote(left, alpha_out)?;
        let growth = U64F64::from_num(1)
            .checked_div(shrink)?
            .saturating_sub(U64F64::from_num(1));
        let net = U64F64::from_num(pool_tao)
            .checked_mul(growth)?
            .checked_ceil()?
            .checked_to_num::<u64>()?;
        if fee.is_free() {
            return Some(net);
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

    /// A buy of `q` filled when the swap returned at least `q`. A shortfall is refused.
    /// Alpha above `q` is not the holder's: the swap leaves it in the pool.
    pub(crate) fn ensure_buy_back_filled(q: u64, got: u64) -> DispatchResult {
        ensure!(got >= q, Error::<T>::BuyBackUnderfilled);
        Ok(())
    }

    /// The buy-back of a default: buys back up to `q` alpha with at most `funds` of the TAO
    /// in `custody`, with no swap fee, burns it, and empties custody into the pool.
    ///
    /// - If `funds` pay the rounded-up cost plus the safety margin, `q` is bought.
    ///   Alpha above `q` stays in the pool.
    /// - If they do not, they buy what they can, in one buy. That is the existing
    ///   partial buy: custody that cannot pay the margin is not a new path.
    /// - TAO the buy did not spend goes into the pool with no alpha out: what is left
    ///   after all of `q` was bought, what one buy could not take, or all of it if the pool
    ///   did not take the buy.
    ///
    /// Nothing goes back to the holder. It cannot fail.
    ///
    /// The buy takes its TAO out of custody first and the rest moves after it, so the rest
    /// does not move the price the buy was sized on. A rest below the existential deposit
    /// is removed by the chain as dust when the buy leaves it behind.
    pub(crate) fn buy_back(
        netuid: NetUid,
        custody: &T::AccountId,
        q: u64,
        funds: u64,
    ) -> BoughtBack {
        let mut done = BoughtBack::default();
        // A full buy pays the rounded-up cost plus the safety margin. Custody that cannot
        // pay the margin takes the existing partial buy: one swap for what it holds.
        let all_of_q = Self::buy_cost(netuid, q, Fee::None)
            .and_then(buy_back_with_margin)
            .filter(|tao_in| *tao_in <= funds);
        let spend = all_of_q.unwrap_or_else(|| {
            funds.min(pallet_subtensor::Pallet::<T>::lending_max_buy_input(netuid).to_u64())
        });
        let bought = with_storage_layer(|| -> Result<u64, DispatchError> {
            let burned = pallet_subtensor::Pallet::<T>::lending_buy_and_burn(
                netuid,
                custody,
                TaoBalance::from(spend),
                AlphaBalance::from(q),
                true,
            )?
            .to_u64();
            // A full buy must return at least `q`. Alpha above `q` stays in the pool.
            // A miss buys nothing: the layer rolls back and the TAO goes into the pool.
            if all_of_q.is_some() {
                Self::ensure_buy_back_filled(q, burned)?;
            }
            Ok(burned)
        });
        if let Ok(burned) = bought {
            done.alpha_bought = burned;
            done.tao_spent = spend;
        }
        done.tao_to_pool = Self::into_pool(netuid, custody, Self::balance(custody));
        done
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
    /// The minimum size, the open-interest cap and the cover read `pool` and not the live
    /// pool: an open passes the pool of the start of the block, so neither the short's own
    /// sale nor a trade earlier in the same block moves what the short is held to. The cap
    /// is on that pool's TAO less the proceeds of this sale.
    pub(crate) fn mint_and_check(
        netuid: NetUid,
        q: u64,
        min_tao_out: u64,
        short: &ShortParams,
        lending: &LendingParams,
        pool: &Pool,
    ) -> Result<Sale, DispatchError> {
        ensure!(q > 0, Error::<T>::InvalidAmount);
        let issued = pallet_subtensor::Pallet::<T>::get_alpha_issuance(netuid).to_u64();
        ensure!(
            issued
                .checked_add(q)
                .is_some_and(|total| total <= ALPHA_SUPPLY_CAP),
            Error::<T>::AlphaSupplyCap
        );
        let proceeds =
            pallet_subtensor::Pallet::<T>::lending_mint_and_sell(netuid, AlphaBalance::from(q))?
                .to_u64();
        ensure!(proceeds >= min_tao_out, Error::<T>::SlippageExceeded);
        let notional = value_floor(q, pool.spot);
        ensure!(
            notional >= lending.min_notional,
            Error::<T>::BelowMinNotional
        );
        let pool_tao_after = pool.tao.saturating_sub(proceeds);
        let proceeds_total =
            u128::from(ShortProceedsTotal::<T>::get(netuid)).saturating_add(u128::from(proceeds));
        ensure!(
            within_share(proceeds_total, pool_tao_after, short.max_short_share_bps),
            Error::<T>::ShortInterestCapExceeded
        );
        Ok(Sale {
            proceeds,
            notional,
            cover: short_cover(q, proceeds, pool.spot, short.cover_bps),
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
        // The pool of the start of this block. There is none in the block in which the
        // first switch was turned on: shorts open from the next block.
        let pool = Self::block_start_pool(netuid).ok_or(Error::<T>::ShortingDisabled)?;
        let short = ShortParamsStore::<T>::get();
        let lending = LendingParamsStore::<T>::get();
        let sale = Self::mint_and_check(netuid, q, min_tao_out, &short, &lending, &pool)?;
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

    /// The full close of a short, by its holder (`close_short`) or by the chain (an expiry,
    /// and the retries of an overdue short): settles the accrued interest, buys exactly `q`
    /// back for at most `max_tao_in`, burns it, refunds the rest of custody and removes the
    /// position. It is all or nothing, and it is paid from custody only: the proceeds and
    /// the collateral. Interest the collateral could not pay is forgiven. The interest is
    /// paid before the checks on the buy-back, so the whole close is one storage layer: a
    /// refused close leaves nothing behind.
    pub(crate) fn do_close_short(
        who: &T::AccountId,
        netuid: NetUid,
        max_tao_in: u64,
        by: CloseBy,
    ) -> Result<Closed, DispatchError> {
        with_storage_layer(|| Self::close_short_in_layer(who, netuid, max_tao_in, by))
    }

    fn close_short_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
        max_tao_in: u64,
        by: CloseBy,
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
        let formula =
            Self::buy_cost(netuid, pos.q, by.fee()).ok_or(Error::<T>::SlippageExceeded)?;
        // The rounded-up cost plus the safety margin. Custody that cannot pay the margin
        // is the existing insolvent close: nothing is bought and the position stays.
        let cost = buy_back_with_margin(formula).ok_or(Error::<T>::Overflow)?;
        ensure!(cost <= max_tao_in, Error::<T>::SlippageExceeded);
        ensure!(
            u128::from(cost) <= pos.holdings(),
            Error::<T>::CloseInsolvent
        );
        // Empty custody in one withdrawal and split it, as a dissolution does. `cost`
        // goes to the subnet account for the buy-back and the rest is the holder's
        // refund. Leaving `cost` in custody for a later transfer reaps the account when
        // `cost` is below the existential deposit: the chain dusts it, the buy finds
        // nothing, and the close rolls back.
        let subnet = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid)
            .ok_or(pallet_subtensor::Error::<T>::SubnetNotExists)?;
        let (paid, refund) = Self::pay_out(&custody, Some(&subnet), cost, who);
        ensure!(paid == cost, Error::<T>::CloseInsolvent);
        let burned = pallet_subtensor::Pallet::<T>::lending_buy_and_burn_deposited(
            netuid,
            TaoBalance::from(paid),
            AlphaBalance::from(pos.q),
            by.fee().is_free(),
        )?;
        // One swap. It must return at least `q`. Alpha above `q` stays in the pool.
        Self::ensure_buy_back_filled(pos.q, burned.to_u64())?;
        Self::retire(netuid, who, &pos, 0);
        let refund = refund.saturating_add(Self::sweep(&custody, who));
        Self::deposit_event(match by {
            CloseBy::Holder => Event::PositionClosed {
                who: who.clone(),
                netuid,
                alpha: pos.q,
                cost,
                refund,
            },
            CloseBy::Chain => Event::ShortExpired {
                who: who.clone(),
                netuid,
                alpha_bought: pos.q,
                tao_spent: cost,
                refund,
            },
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
