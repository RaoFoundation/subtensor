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
//! Two kinds of short ([`ShortKind`]). The alpha a short sells comes either out of the
//! pool (lift-funded, the default) or out of nothing (minted, chosen by root with
//! [`crate::ShortFunding`]). A lift-funded open lifts `q` alpha and `L = floor(q * T / R)`
//! TAO out of the pool in its ratio, as a long lifts, and sells the `q` alpha into the
//! pool. Its custody holds `L` with the collateral and the proceeds, but `L` is the
//! pool's: it is never refunded, and never pays interest or counts for solvency. Its end
//! buys the alpha back and puts that alpha and `L` back into the pool's reserves. A minted
//! open mints `q` and sells it; its end burns the alpha it buys. Each position keeps its
//! kind, and ends by it.
//!
//! Fees ([`Fee`]). The sale of an open and the buy-back of a holder's close pay the swap
//! fee. The trades the chain makes pay none: the buy-back of a default and the buy-back of
//! the chain's close at an expiry. The interest of a short is no trade: it is burned.
//!
//! A close takes TAO from the short's custody only, its proceeds and its collateral, and
//! never from the holder's free balance. If they do not pay for all of `q`, the close is
//! refused and the short stays open. There is no partial voluntary close.
//!
//! Excess TAO. Every short close burns only the net TAO the pool kept from that short
//! above what the open removed: SubnetTAO gained on the buy-back (and the return of `L`
//! for Lift, or leftover custody sent via [`Self::into_pool`]) minus `P` (Mint) or
//! `L + P` (Lift). Buy-back swap fees leave for the block author and never enter
//! SubnetTAO, so they are not burned. A chain end that fills still uses the fee-free
//! `cost − P` anti-squeeze of update 39 (same helper, different inputs). Defaults and
//! end-block force settles use the same restored-minus-removed rule so the pool never
//! ends above its pre-open TAO by leftover collateral.

use frame_support::{
    dispatch::DispatchResult,
    ensure,
    storage::with_storage_layer,
    traits::{
        Get,
        tokens::{Fortitude, Preservation, fungible::Inspect, fungible::Mutate},
    },
    weights::Weight,
};
use frame_system::pallet_prelude::BlockNumberFor;
use pallet_subtensor::{SubnetAlphaIn, SubnetMechanism, SubnetTAO};
use sp_runtime::{DispatchError, traits::SaturatedConversion};
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

use crate::{
    Config, Error, Event, HolderPositions, IsShortingEnabled, LendingParamsStore, LongParamsStore,
    Pallet, Positions, ResidualAlpha, ShortCapPrincipalTotal, ShortClosedCountedThisBlock,
    ShortLiftTotal, ShortParamsStore, ShortProceedsTotal, SyntheticOutstanding, TotalPositions,
    math::{
        ALPHA_SUPPLY_CAP, DebtSums, Price, buy_back_with_margin, short_cover, short_interest_base,
        short_lifted_tao, utilisation_scaled_rate_bps, value_floor, within_share,
    },
    params::{LendingParams, ShortParams},
    pool::Pool,
    types::{Position, ShortKind, Side},
};

type CurrencyOf<T> = <T as pallet_subtensor::Config>::Currency;

/// The swap fee rate is in parts of `u16::MAX`.
pub(crate) const FEE_DEN: u128 = 65_535;

/// What the funding (a mint or a lift) and sale of an open left, for the checks that
/// follow it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sale {
    /// `L`: the TAO a lift-funded open lifted out of the pool; zero for a minted open. It
    /// is on the subnet account until the open moves it.
    pub lifted_tao: u64,
    /// `P`: the TAO the sale paid. It is on the subnet account until the open moves it.
    pub proceeds: u64,
    /// `floor(q * spot)`: the short's size at the spot price of the pool the checks read.
    pub notional: u64,
    /// The cover `M * max(P, q * spot)`, rounded up; `None` if it does not fit `u64`.
    pub cover: Option<u64>,
    /// The interest base the short freezes: `max(P, floor(q * slow price))` with the slow
    /// cover price of the start of the block (`math::short_interest_base`). Also the
    /// principal the open-interest cap counts. Moves no funds.
    pub interest_base: u64,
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
    /// The alpha bought: burned for a minted short, returned to the pool's reserve for a
    /// lift-funded one.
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
    /// Basket-flush weight incurred by root-collateral draws during this close.
    pub flush_weight: Weight,
}

impl<T: Config> Pallet<T> {
    /// The spot price of `netuid`: the price of its pool now, in TAO per alpha.
    #[must_use]
    pub fn spot_price(netuid: NetUid) -> Price {
        <T as pallet_subtensor::Config>::SwapInterface::current_alpha_price(netuid.into())
    }

    /// The spot price of `netuid` along with any reserves already loaded while computing it.
    #[must_use]
    pub(crate) fn spot_price_with_reserves(
        netuid: NetUid,
    ) -> (Price, Option<TaoBalance>, Option<AlphaBalance>) {
        <T as pallet_subtensor::Config>::SwapInterface::current_alpha_price_with_reserves(
            netuid.into(),
        )
    }

    /// The short staker yield of `netuid`: the EMA'd measured alpha-staker yield
    /// (nominator dividends after take over tempo peak stake), in bps/year.
    /// When no EMA is stored yet, falls back to
    /// [`crate::ShortYieldPerRootProportion`] × root proportion (default multiplier 2).
    #[must_use]
    pub fn short_staker_yield_bps(netuid: NetUid) -> u32 {
        pallet_subtensor::Pallet::<T>::measured_staker_yield_bps_with(
            netuid,
            crate::ShortYieldPerRootProportion::<T>::get(),
        )
    }

    /// The long staker yield of `netuid`: `X_long × root_proportion` in bps, with
    /// `X_long` from [`crate::LongYieldPerRootProportion`].
    #[must_use]
    pub fn long_staker_yield_bps(netuid: NetUid) -> u32 {
        pallet_subtensor::Pallet::<T>::lending_staker_yield_bps(
            netuid,
            crate::LongYieldPerRootProportion::<T>::get(),
        )
    }

    /// The short base rate of `netuid` under `lending`: `min(y_measured, cap)`.
    /// No APR floor — `lending.apr_bps` is retained for storage/API compatibility
    /// but does not enter the short base. Utilisation scaling still lifts toward cap.
    #[must_use]
    pub fn base_rate_bps(netuid: NetUid, lending: &LendingParams) -> u32 {
        crate::math::measured_base_rate_bps(
            lending.rate_cap_bps,
            Self::short_staker_yield_bps(netuid),
        )
    }

    /// Pool TAO the short open-interest utilisation reads: `min(start-of-block, live)`,
    /// matching the open-interest cap check's denominator when no sale is in flight.
    #[must_use]
    pub(crate) fn short_cap_pool_tao(netuid: NetUid) -> u64 {
        let live = SubnetTAO::<T>::get(netuid).to_u64();
        Self::block_start_pool(netuid)
            .map(|pool| pool.tao.min(live))
            .unwrap_or(live)
    }

    /// Short interest rate on `netuid` under `lending` and `short`: the utilisation-scaled
    /// rate every open short of the subnet accrues at (before per-position stretch).
    /// `u` uses [`Self::short_utilisation_counted`] (excluding `pending_short_covers`) so
    /// closed shorts never raise rates on open shorts.
    #[must_use]
    pub fn short_rate_bps(netuid: NetUid, lending: &LendingParams, short: &ShortParams) -> u32 {
        utilisation_scaled_rate_bps(
            Self::base_rate_bps(netuid, lending),
            lending.rate_cap_bps,
            Self::short_utilisation_counted(netuid),
            Self::short_cap_pool_tao(netuid),
            short.max_short_share_bps,
        )
    }

    /// The long base rate: long APR/cap and the long-side staker yield.
    #[must_use]
    pub fn long_base_rate_bps(netuid: NetUid) -> u32 {
        LongParamsStore::<T>::get().base_rate_bps(Self::long_staker_yield_bps(netuid))
    }

    /// Every open is limited to a dynamic balancer. Stable one-for-one pools cannot open
    /// shorts, walk-away longs or buying longs.
    pub(crate) fn ensure_dynamic_subnet(netuid: NetUid) -> DispatchResult {
        ensure!(
            SubnetMechanism::<T>::get(netuid) != 0,
            Error::<T>::StableSubnetNotAllowed
        );
        Ok(())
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

    /// Takes `lifted_tao` out of the short lift total of `netuid`.
    pub(crate) fn lower_short_lift_total(netuid: NetUid, lifted_tao: u64) {
        if lifted_tao > 0 {
            Self::set_book::<ShortLiftTotal<T>>(
                netuid,
                ShortLiftTotal::<T>::get(netuid).saturating_sub(lifted_tao),
            );
        }
    }

    /// Takes `principal` out of the open-interest principal of `netuid`.
    pub(crate) fn lower_cap_principal_total(netuid: NetUid, principal: u64) {
        if principal > 0 {
            Self::set_book::<ShortCapPrincipalTotal<T>>(
                netuid,
                ShortCapPrincipalTotal::<T>::get(netuid).saturating_sub(principal),
            );
        }
    }

    /// Lowers the books of a short whose custody was written down to what it holds
    /// ([`Self::follow_custody`]): the proceeds and lift totals by what was written off,
    /// and the open-interest principal by what its `opening_tao` fell, which is nonzero
    /// only for a short with no frozen base.
    pub(crate) fn write_down_books(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &mut Position<BlockNumberFor<T>>,
        custody: &T::AccountId,
    ) {
        let principal = pos.opening_tao();
        let root_backed = Self::is_root_backed(netuid, who);
        let (proceeds_off, lift_off) = Self::follow_custody(pos, custody, root_backed);
        Self::lower_proceeds_total(netuid, proceeds_off);
        Self::lower_short_lift_total(netuid, lift_off);
        Self::lower_cap_principal_total(netuid, principal.saturating_sub(pos.opening_tao()));
    }

    /// Counts `principal + lifted_tao` against the open-interest cap for the rest of this
    /// block after a short ends, then lowers the open books: `proceeds` from the proceeds
    /// total, `principal` (its `opening_tao`, exactly what its open added) from the
    /// open-interest principal and `lifted_tao` from the lift total. Opens in this block
    /// still see the amount; the next block's hook clears [`ShortClosedCountedThisBlock`].
    pub(crate) fn release_short_share(
        netuid: NetUid,
        proceeds: u64,
        principal: u64,
        lifted_tao: u64,
    ) {
        let counted = principal.saturating_add(lifted_tao);
        if counted > 0 {
            ShortClosedCountedThisBlock::<T>::mutate(netuid, |total| {
                *total = total.saturating_add(counted);
            });
        }
        Self::lower_proceeds_total(netuid, proceeds);
        Self::lower_cap_principal_total(netuid, principal);
        Self::lower_short_lift_total(netuid, lifted_tao);
    }

    /// Drops every subnet's same-block closed-short count. Called at the start of each
    /// block so room freed by closes becomes usable.
    pub(crate) fn clear_short_closed_counted_this_block() {
        let _ = ShortClosedCountedThisBlock::<T>::clear(u32::MAX, None);
    }

    /// Open-interest principal used for utilisation-scaled short interest rates:
    /// excludes `pending_short_covers` so closed shorts never raise rates on open shorts.
    #[must_use]
    pub fn short_utilisation_counted(netuid: NetUid) -> u128 {
        u128::from(ShortCapPrincipalTotal::<T>::get(netuid))
            .saturating_add(u128::from(ShortLiftTotal::<T>::get(netuid)))
            .saturating_add(u128::from(ShortClosedCountedThisBlock::<T>::get(netuid)))
    }

    /// The open-interest amount the cap counts for `netuid` now, before any new open: the
    /// open shorts' protected opening principal plus their `L`, plus pending short covers
    /// (counted only for the open-interest cap, never for interest-rate utilisation), plus
    /// what shorts closed earlier in this block counted.
    #[must_use]
    pub fn short_cap_counted(netuid: NetUid) -> u128 {
        Self::short_utilisation_counted(netuid).saturating_add(u128::from(
            pallet_subtensor::Pallet::<T>::pending_short_covers(netuid),
        ))
    }

    /// The open-interest amount the cap counts for `netuid` with one more open:
    /// [`Self::short_cap_counted`] plus this open's protected principal and `L`.
    pub(crate) fn short_interest_counted(netuid: NetUid, principal: u64, lifted_tao: u64) -> u128 {
        Self::short_cap_counted(netuid)
            .saturating_add(u128::from(principal))
            .saturating_add(u128::from(lifted_tao))
    }

    /// Accrues `pos` to the debt sums `sums` of its subnet and burns the interest its
    /// collateral pays ([`Self::burn_short_interest`]). Then writes the books down to what
    /// custody holds, if the payment left dust the chain removed. Returns `(interest_paid,
    /// flush_weight)`: the interest in rao TAO and any basket-flush weight from a
    /// root-stake draw.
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
    ) -> (u64, Weight) {
        let root_backed = Self::is_root_backed(netuid, who);
        if root_backed {
            Self::follow_root_stake(netuid, who, pos);
        }
        let before = *pos;
        let amount = pos.accrue_to(sums);
        if amount == 0 {
            return (0, Weight::zero());
        }
        let rate_bps = before.rate_bps(
            Self::short_rate_bps(netuid, lending, &ShortParamsStore::<T>::get()),
            lending.rate_cap_bps,
            Self::short_interest_price(netuid),
        );
        // A root-backed short pays from its locked root stake; the rest from custody.
        let (tao, flush_weight) = if root_backed {
            Self::burn_root_interest(netuid, who, pos, amount)
        } else {
            (Self::burn_short_interest(custody, amount), Weight::zero())
        };
        Self::deposit_event(Event::InterestCharged {
            who: who.clone(),
            netuid,
            tao,
            rate_bps,
        });
        Self::write_down_books(netuid, who, pos, custody);
        (tao, flush_weight)
    }

    /// Pays `amount` rao of interest out of `custody`: the TAO is burned. It leaves the
    /// collateral and total issuance, and no account and no pool is credited: the pool of
    /// the subnet is not touched, and no trade is made. The debt of the short is not
    /// lowered by it. Returns the TAO burned. It cannot fail.
    fn burn_short_interest(custody: &T::AccountId, amount: u64) -> u64 {
        Self::burn(custody, amount)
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

    /// Only a tracked opening debit can earn a maturing cover. No stake
    /// position is created for the alpha burned or returned by the swap.
    pub(crate) fn record_cover(netuid: NetUid, who: &T::AccountId, proceeds: u64, paid: u64) {
        if let Some(opened) = crate::ShortFlowOpened::<T>::get(netuid, who) {
            pallet_subtensor::Pallet::<T>::flow_cover(netuid, paid, proceeds, opened);
        }
    }

    /// Removes every record of a short that ended (a close by its holder or by the chain,
    /// a default or a dissolution settlement): the position, its scheduled charge, its
    /// expiry entry, the holder's entry and the count, and takes it off the subnet's books.
    /// `residual` is the part of a minted short's `q` that was not bought back and could
    /// not be burned from the subnet's alpha reserve; it moves to `ResidualAlpha`. Moves
    /// no funds: root stake still locked as the short's collateral becomes free stake.
    pub(crate) fn retire(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &Position<BlockNumberFor<T>>,
        residual: u64,
    ) {
        Self::release_root_collateral(netuid, who);
        Positions::<T>::remove(netuid, who);
        crate::ShortFlowOpened::<T>::remove(netuid, who);
        Self::drop_position_records(Side::Short, netuid, who, pos.charge_by, pos.opened_at);
        let outstanding = SyntheticOutstanding::<T>::get(netuid).saturating_sub(pos.q);
        Self::set_book::<SyntheticOutstanding<T>>(netuid, outstanding);
        // Settle averages stay continuous for the trading subnet; only cleanup clears them.
        Self::drop_idle_debt_index(netuid);
        Self::release_short_share(netuid, pos.proceeds, pos.opening_tao(), pos.lifted_tao);
        if residual > 0 {
            ResidualAlpha::<T>::mutate(netuid, |total| *total = total.saturating_add(residual));
        }
    }

    /// Burns residual minted short alpha from `SubnetAlphaIn` after a chain settlement
    /// that could not buy all of `q` back. Uses the swap minimum reserve as the floor so
    /// the pool keeps quoting. Returns how much was burned; the caller writes the rest to
    /// `ResidualAlpha`. A zero residual (and every lift-funded short) is a no-op.
    pub(crate) fn burn_minted_residual(netuid: NetUid, residual: u64) -> u64 {
        if residual == 0 {
            return 0;
        }
        let keep_at_least = AlphaBalance::from(T::MinimumReserve::get().get());
        pallet_subtensor::Pallet::<T>::lending_burn_alpha_from_reserve(
            netuid,
            AlphaBalance::from(residual),
            keep_at_least,
        )
        .to_u64()
    }

    /// Removes the records a position of either side shares with the other: its scheduled
    /// charge, its expiry entry, the holder's entry and the count.
    pub(crate) fn drop_position_records(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        charge_by: BlockNumberFor<T>,
        opened_at: BlockNumberFor<T>,
    ) {
        Self::unschedule_charge(side, netuid, who, charge_by);
        Self::unschedule_end(side, netuid, who, opened_at);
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
        charge_by: BlockNumberFor<T>,
        opened_at: BlockNumberFor<T>,
    ) -> DispatchResult {
        let (last_block, opens_count) = crate::OpensInBlock::<T>::get();
        let current_opens = if last_block == opened_at {
            opens_count
        } else {
            0
        };
        ensure!(
            current_opens < crate::MAX_OPENS_PER_BLOCK,
            Error::<T>::TooManyPositions
        );
        HolderPositions::<T>::try_append(who, (side, netuid))
            .map_err(|()| Error::<T>::TooManyPositions)?;
        Self::schedule_charge(side, netuid, who, charge_by);
        Self::schedule_end(side, netuid, who, opened_at);
        TotalPositions::<T>::mutate(|count| *count = count.saturating_add(1));
        crate::OpensInBlock::<T>::put((opened_at, current_opens.saturating_add(1)));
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
        let fee = u128::from(pallet_subtensor_swap::Pallet::<T>::effective_fee_rate(
            netuid,
        ));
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
    /// in `custody`, with no swap fee, burns it (a minted short) or puts it back into the
    /// pool's reserve (a lift-funded short), and empties custody into the pool. The lifted
    /// TAO of a lift-funded short is not in `funds`: it goes into the pool with the rest.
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
        kind: ShortKind,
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
            let buy = match kind {
                ShortKind::Mint => pallet_subtensor::Pallet::<T>::lending_buy_and_burn,
                ShortKind::Lift => pallet_subtensor::Pallet::<T>::lending_buy_and_return,
            };
            let burned = buy(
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

    /// Burns pool TAO that a short restored above what it removed at open.
    ///
    /// `restored` is the net TAO this close put into [`SubnetTAO`] (buy-back reserve in,
    /// plus lifted TAO returned for a lift-funded short, plus any leftover custody sent
    /// via [`Self::into_pool`]). Swap fees are never part of `restored`: the lending
    /// adapter settles the block-author share with `settle_tao_fee_to_author` and that
    /// path is left untouched; those fees do not enter SubnetTAO. `removed` is what the
    /// open took out of the pool: sale proceeds `P` for a minted short, or lift `L` plus
    /// `P` for a lift-funded short. When `restored > removed`, only that excess is burned
    /// — never reserves that were already in the pool before this short. The holder's
    /// cost and refund do not change. Caps at the live reserve as a book-safety bound.
    /// Uses saturating subtraction so the burn never exceeds the true excess (rounds in
    /// the pool's favour). Returns the TAO burned. It cannot fail.
    pub(crate) fn burn_squeeze_gain(
        netuid: NetUid,
        subnet: &T::AccountId,
        restored: u64,
        removed: u64,
    ) -> u64 {
        let gain = crate::math::restoration_excess(restored, removed)
            .min(SubnetTAO::<T>::get(netuid).to_u64());
        if gain == 0 {
            return 0;
        }
        let burned = Self::burn(subnet, gain);
        pallet_subtensor::Pallet::<T>::lending_withdraw_tao(netuid, TaoBalance::from(burned))
            .to_u64()
    }

    /// Burns excess restored TAO via [`Self::burn_squeeze_gain`] and emits
    /// [`Event::ShortSqueezeBurned`] when any TAO was burned. Shared by holder close,
    /// chain fill, and default / force-settle so those paths cannot drift. Returns the
    /// TAO burned.
    pub(crate) fn apply_squeeze_burn(
        netuid: NetUid,
        who: &T::AccountId,
        subnet: &T::AccountId,
        restored: u64,
        removed: u64,
    ) -> u64 {
        let tao = Self::burn_squeeze_gain(netuid, subnet, restored, removed);
        if tao > 0 {
            Self::deposit_event(Event::ShortSqueezeBurned {
                who: who.clone(),
                netuid,
                tao,
            });
        }
        tao
    }

    /// The admission checks of an open: shorting is on and the subnet is not being dissolved.
    /// Root already excludes a subnet with no pool from the start-of-block records. Before
    /// start_call there is no emission step for the settlement average, so a short must not
    /// open there.
    pub(crate) fn ensure_open_allowed(netuid: NetUid) -> DispatchResult {
        ensure!(IsShortingEnabled::<T>::get(), Error::<T>::ShortingDisabled);
        ensure!(
            !Self::is_dissolving(netuid),
            Error::<T>::DissolutionInProgress
        );
        ensure!(!netuid.is_root(), Error::<T>::SubnetNotInEmission);
        Self::ensure_dynamic_subnet(netuid)?;
        ensure!(
            pallet_subtensor::FirstEmissionBlockNumber::<T>::get(netuid).is_some(),
            Error::<T>::SubnetNotInEmission
        );
        Ok(())
    }

    /// Checks 5 to 8 of an open, and the funding and sale they read: the size, the supply
    /// cap (a minted open) or the lift (a lift-funded open), the sale and its slippage
    /// bound, the minimum size and the open-interest cap, in that order. A lift-funded open
    /// lifts `L = floor(q * T / R)` TAO with its `q` alpha from the live pool, so the lift
    /// does not move the price, and is refused if either amount is zero or empties the
    /// pool. It mints nothing, so the supply cap does not apply. The checks are the same for
    /// both kinds and read `q` and the proceeds, never `L`. The sale is executed here; the
    /// caller's storage layer rolls it back if this or a later check fails. The proceeds
    /// and `L` stay on the subnet account.
    ///
    /// The minimum size and the cover read `pool` (start of the block). The open-interest
    /// cap is one coherent check: it counts each short's protected opening principal
    /// `max(P, floor(q * slow price))` plus its lift `L` (open shorts, shorts closed earlier
    /// in this block, and this open) against the **smaller** of (a) the start-of-block pool
    /// TAO, left unchanged, and (b) the actual live pool TAO after the funding and sale.
    /// `P` and `L` leave the live pool once and are not also subtracted from the start
    /// snapshot. A same-block dump cannot loosen the cap; a same-block inflow cannot raise
    /// it past the start snapshot.
    pub(crate) fn fund_and_check(
        netuid: NetUid,
        kind: ShortKind,
        q: u64,
        min_tao_out: u64,
        short: &ShortParams,
        lending: &LendingParams,
        pool: &Pool,
    ) -> Result<Sale, DispatchError> {
        ensure!(q > 0, Error::<T>::InvalidAmount);
        let (lifted_tao, proceeds) = match kind {
            ShortKind::Mint => {
                let issued = pallet_subtensor::Pallet::<T>::get_alpha_issuance(netuid).to_u64();
                ensure!(
                    issued
                        .checked_add(q)
                        .is_some_and(|total| total <= ALPHA_SUPPLY_CAP),
                    Error::<T>::AlphaSupplyCap
                );
                let proceeds = pallet_subtensor::Pallet::<T>::lending_mint_and_sell(
                    netuid,
                    AlphaBalance::from(q),
                )?;
                (0, proceeds.to_u64())
            }
            ShortKind::Lift => {
                let pool_tao = SubnetTAO::<T>::get(netuid).to_u64();
                let pool_alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
                let lifted_tao = short_lifted_tao(q, pool_tao, pool_alpha)
                    .filter(|lifted| *lifted > 0 && *lifted < pool_tao && q < pool_alpha)
                    .ok_or(Error::<T>::InvalidAmount)?;
                let proceeds = pallet_subtensor::Pallet::<T>::lending_lift_and_sell(
                    netuid,
                    AlphaBalance::from(q),
                    TaoBalance::from(lifted_tao),
                )?;
                (lifted_tao, proceeds.to_u64())
            }
        };
        ensure!(proceeds >= min_tao_out, Error::<T>::SlippageExceeded);
        let notional = value_floor(q, pool.spot);
        ensure!(
            notional >= lending.min_notional,
            Error::<T>::BelowMinNotional
        );
        // The interest base, frozen at the open: the proceeds, floored at the alpha sold
        // valued at the slow cover price of the start of the block (Jacob, 2026-12-14).
        let interest_base =
            short_interest_base(q, proceeds, Self::interest_floor_price(netuid, pool.spot));
        // Denominator: min(start-of-block unchanged, live SubnetTAO after the op).
        // P+L already left the live pool once; do not subtract them from the start snapshot.
        // Numerator: protected principal + L.
        let live_after = SubnetTAO::<T>::get(netuid).to_u64();
        let pool_tao_after = pool.tao.min(live_after);
        let counted = Self::short_interest_counted(netuid, interest_base, lifted_tao);
        ensure!(
            within_share(counted, pool_tao_after, short.max_short_share_bps),
            Error::<T>::ShortInterestCapExceeded
        );
        // Cover uses max(start-of-block spot, slow price); minimum size still uses spot.
        let cover_spot = Self::cover_spot(netuid, pool.spot);
        Ok(Sale {
            lifted_tao,
            proceeds,
            notional,
            cover: short_cover(q, proceeds, cover_spot, short.cover_bps),
            interest_base,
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
        with_storage_layer(|| {
            Self::open_short_in_layer(who, netuid, q, collateral, min_tao_out, None)
        })
    }

    /// `open_short_with_root_stake`: the checks and the position of `open_short`, with the
    /// collateral locked out of the root stake of `who` on `hotkey` (`root_collateral`)
    /// instead of moved from its free balance into custody. The collateral must not be
    /// zero. One storage layer, as `open_short`.
    pub(crate) fn do_open_short_with_root_stake(
        who: &T::AccountId,
        netuid: NetUid,
        q: u64,
        collateral: u64,
        min_tao_out: u64,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        ensure!(collateral > 0, Error::<T>::InvalidAmount);
        with_storage_layer(|| {
            Self::open_short_in_layer(who, netuid, q, collateral, min_tao_out, Some(hotkey))
        })
    }

    fn open_short_in_layer(
        who: &T::AccountId,
        netuid: NetUid,
        q: u64,
        collateral: u64,
        min_tao_out: u64,
        root_hotkey: Option<&T::AccountId>,
    ) -> DispatchResult {
        Self::ensure_open_allowed(netuid)?;
        ensure!(
            !Positions::<T>::contains_key(netuid, who),
            Error::<T>::PositionExists
        );
        ensure!(
            HolderPositions::<T>::decode_len(who).unwrap_or(0)
                < crate::MaxPositionsPerHolderStore::<T>::get() as usize,
            Error::<T>::TooManyPositions
        );
        // The pool of the start of this block. There is none in the block in which the
        // first switch was turned on: shorts open from the next block.
        let pool = Self::block_start_pool(netuid).ok_or(Error::<T>::ShortingDisabled)?;
        let short = ShortParamsStore::<T>::get();
        let lending = LendingParamsStore::<T>::get();
        let kind = crate::ShortFunding::<T>::get();
        let sale = Self::fund_and_check(netuid, kind, q, min_tao_out, &short, &lending, &pool)?;
        let held = collateral
            .checked_add(sale.proceeds)
            .ok_or(Error::<T>::Overflow)?;
        ensure!(
            sale.cover.is_some_and(|cover| held >= cover),
            Error::<T>::CoverageNotMet
        );
        match root_hotkey {
            Some(hotkey) => pallet_subtensor::Pallet::<T>::lending_ensure_root_stake_covers(
                who,
                hotkey,
                AlphaBalance::from(collateral),
            )?,
            None => ensure!(
                CurrencyOf::<T>::reducible_balance(who, Preservation::Preserve, Fortitude::Polite)
                    .to_u64()
                    >= collateral,
                Error::<T>::InsufficientBalance
            ),
        }

        // Commit. Custody is funded with the larger amount first, so neither transfer can
        // leave it below the existential deposit: the cover makes their sum far larger. The
        // proceeds and the lifted TAO leave the subnet account in one transfer. Root-stake
        // collateral does not enter custody.
        let from_subnet = sale
            .proceeds
            .checked_add(sale.lifted_tao)
            .ok_or(Error::<T>::Overflow)?;
        let now = frame_system::Pallet::<T>::block_number();
        let custody = Self::custody_of(who, netuid, now);
        let fund_collateral = || -> DispatchResult {
            if collateral > 0 && root_hotkey.is_none() {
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
            if from_subnet > 0 {
                pallet_subtensor::Pallet::<T>::transfer_tao_from_subnet(
                    netuid,
                    &custody,
                    TaoBalance::from(from_subnet),
                )?;
            }
            Ok(())
        };
        if collateral >= from_subnet {
            fund_collateral()?;
            fund_proceeds()?;
        } else {
            fund_proceeds()?;
            fund_collateral()?;
        }

        let charge_by = Self::next_charge_by(now, lending.charge_interval_blocks);
        let seen = Self::open_debt_index(netuid, now, &lending).sums;
        let pos = Position::open(
            kind,
            q,
            sale.lifted_tao,
            sale.proceeds,
            sale.interest_base,
            collateral,
            now,
            charge_by,
            seen,
        );
        Positions::<T>::insert(netuid, who, pos);
        if pallet_subtensor::FlowNet::<T>::contains_key(netuid) {
            crate::ShortFlowOpened::<T>::insert(
                netuid,
                who,
                pallet_subtensor::Pallet::<T>::flow_clock(),
            );
        }
        Self::add_position_records(Side::Short, netuid, who, charge_by, now)?;
        if let Some(hotkey) = root_hotkey {
            Self::lock_root_collateral(netuid, who, hotkey, collateral)?;
        }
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
        ShortCapPrincipalTotal::<T>::insert(
            netuid,
            ShortCapPrincipalTotal::<T>::get(netuid)
                .checked_add(sale.interest_base)
                .ok_or(Error::<T>::Overflow)?,
        );
        if sale.lifted_tao > 0 {
            ShortLiftTotal::<T>::insert(
                netuid,
                ShortLiftTotal::<T>::get(netuid)
                    .checked_add(sale.lifted_tao)
                    .ok_or(Error::<T>::Overflow)?,
            );
        }
        if kind == ShortKind::Lift {
            Self::deposit_event(Event::ShortLifted {
                who: who.clone(),
                netuid,
                lifted_tao: sale.lifted_tao,
                lifted_alpha: q,
            });
        }
        Self::deposit_event(Event::PositionOpened {
            who: who.clone(),
            netuid,
            q,
            proceeds: sale.proceeds,
            collateral,
        });
        Ok(())
    }

    /// The full close of a short, by its holder (`close_short`) or by the chain at an end
    /// that can fill: settles the accrued interest, buys exactly `q` back for at most
    /// `max_tao_in`, burns it (a minted short) or puts it and the lifted TAO back into the
    /// pool's reserves (a lift-funded short, after the buy, so the buy meets the pool its
    /// sale left), refunds the rest of custody and removes the position. It is all or
    /// nothing, and it is paid from custody only: the proceeds and the collateral. Interest
    /// the collateral could not pay is forgiven. The interest is paid before the checks on
    /// the buy-back, so the whole close is one storage layer: a refused close leaves
    /// nothing behind. An end that cannot fill force-settles via [`Self::default_short`]
    /// instead.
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
        let opening_proceeds = pos.proceeds;
        let now = frame_system::Pallet::<T>::block_number();
        let lending = LendingParamsStore::<T>::get();
        let custody = Self::custody_of(who, netuid, pos.opened_at);
        let sums = Self::debt_sums(netuid, now, &lending);
        let (mut interest, mut flush_weight) =
            Self::settle_interest(netuid, who, &mut pos, &custody, &sums, &lending);
        // Only new positions agreed to the minimum term. Charge the
        // unserved blocks at the base APR, never the squeeze premium.
        if by == CloseBy::Holder && crate::ShortFlowOpened::<T>::contains_key(netuid, who) {
            let age = now
                .saturated_into::<u64>()
                .saturating_sub(pos.opened_at.saturated_into::<u64>());
            let remaining = pallet_subtensor::FlowShortMinHold::<T>::get().saturating_sub(age);
            let rate_bps = Self::base_rate_bps(netuid, &lending).min(lending.rate_cap_bps);
            let due = crate::math::mul_div_ceil(
                u128::from(pos.opening_tao()),
                u128::from(rate_bps).saturating_mul(u128::from(remaining)),
                crate::math::RATE_DEN,
            )
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(u64::MAX);
            if due > 0 {
                let tao = if Self::is_root_backed(netuid, who) {
                    let (burned, w) = Self::burn_root_interest(netuid, who, &mut pos, due);
                    flush_weight = flush_weight.saturating_add(w);
                    burned
                } else {
                    Self::burn_short_interest(&custody, due)
                };
                ensure!(tao == due, Error::<T>::CloseInsolvent);
                Self::write_down_books(netuid, who, &mut pos, &custody);
                interest = interest.saturating_add(tao);
                Self::deposit_event(Event::InterestCharged {
                    who: who.clone(),
                    netuid,
                    tao,
                    rate_bps,
                });
            }
        }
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
        // The lifted TAO of a lift-funded short goes to the subnet account with `cost`.
        let to_subnet = cost
            .checked_add(pos.lifted_tao)
            .ok_or(Error::<T>::Overflow)?;
        // A root-backed short moves into custody only the locked stake the payment needs.
        // `retire` releases the rest of the lock as free stake.
        let (_, materialize_flush) = Self::materialize_root_collateral(
            netuid,
            who,
            &custody,
            to_subnet.saturating_sub(Self::balance(&custody)),
        );
        flush_weight = flush_weight.saturating_add(materialize_flush);
        let (paid, refund) = Self::pay_out(&custody, Some(&subnet), to_subnet, who);
        ensure!(paid == to_subnet, Error::<T>::CloseInsolvent);
        // Measure SubnetTAO before the buy-back (and before a lift's L is deposited) so a
        // holder's close can burn only the net TAO this short actually put back.
        let pool_tao_before_buy = SubnetTAO::<T>::get(netuid).to_u64();
        let buy = match pos.kind {
            ShortKind::Mint => pallet_subtensor::Pallet::<T>::lending_buy_and_burn_deposited,
            ShortKind::Lift => pallet_subtensor::Pallet::<T>::lending_buy_and_return_deposited,
        };
        let (bought, paid_in) = buy(
            netuid,
            TaoBalance::from(cost),
            AlphaBalance::from(pos.q),
            by.fee().is_free(),
        )?;
        // One swap. It must return at least `q`. Alpha above `q` stays in the pool.
        Self::ensure_buy_back_filled(pos.q, bought.to_u64())?;
        Self::record_cover(netuid, who, opening_proceeds, paid_in.to_u64());
        if pos.kind == ShortKind::Lift {
            pallet_subtensor::Pallet::<T>::lending_deposit_tao(
                netuid,
                TaoBalance::from(pos.lifted_tao),
            );
            Self::deposit_event(Event::ShortLiftReturned {
                who: who.clone(),
                netuid,
                lifted_tao: pos.lifted_tao,
                alpha_returned: pos.q,
            });
        }
        match by {
            // Voluntary close: burn only this short's excess after fees.
            //
            // Removed at open: `P` (Mint) or `L + P` (Lift) from SubnetTAO.
            // Returned at close: SubnetTAO delta from the buy-back (cost less all swap
            // fees; fee settlement stays in the lending adapter) plus `L` deposited for
            // Lift. Burn `max(0, returned − removed)` only — prior pool reserves are not
            // touched. There is no partial voluntary close. Defaults and force settles
            // use the same helper with their own restored / removed inputs.
            CloseBy::Holder => {
                let returned = SubnetTAO::<T>::get(netuid)
                    .to_u64()
                    .saturating_sub(pool_tao_before_buy);
                let removed = pos.proceeds.saturating_add(pos.lifted_tao);
                Self::apply_squeeze_burn(netuid, who, &subnet, returned, removed);
            }
            // Chain end that fills: fee-free anti-squeeze of update 39. Burn `cost − P`
            // through the same helper (restored = cost, removed = P). Force settles and
            // defaults never reach this arm — they go through [`Self::default_short`].
            CloseBy::Chain => {
                Self::apply_squeeze_burn(netuid, who, &subnet, cost, pos.proceeds);
            }
        }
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
            flush_weight,
        })
    }
}
