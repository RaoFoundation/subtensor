//! Validator-directed beta basket rebalancing (`swap_basket`): the money-moving path only.
//! Read-only views (`get_basket_trading_status`, budget arithmetic) live in `basket_views.rs`.

use super::basket_flush::MAX_BASKET_ROWS;
use super::*;
use crate::weights::WeightInfo;
use frame_support::storage::{TransactionOutcome, with_transaction};
use frame_support::weights::Weight;
use safe_math::*;
use sp_core::Get;
use sp_runtime::DispatchError;
use sp_runtime::traits::Zero;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};
use subtensor_swap_interface::{Order, SwapHandler};

/// Basis-point denominator for [`crate::BasketTradeMaxSlippageBps`].
const BPS_DENOMINATOR: u64 = 10_000;

/// Scale of the AMM `price_limit` argument (TAO per alpha × 10⁹), see `order_swap.rs`.
const PRICE_LIMIT_SCALE: u64 = 1_000_000_000;

/// Which side of the TAO middle a trade leg is on.
#[derive(Clone, Copy)]
enum Leg {
    /// Origin alpha -> TAO. Price bound is a floor.
    Sell,
    /// TAO -> destination alpha. Price bound is a ceiling.
    Buy,
}

/// Outcome of one executed basket trade, used for the event and the post-dispatch weight.
struct BasketTradeOutcome {
    /// TAO that passed through the middle of the swap.
    tao_mid: u64,
    /// Alpha (or TAO for a root destination) credited to the destination holding.
    alpha_bought: u64,
    /// Escrow holding rows valued: the pre-trade sweep, plus the destination row when the
    /// trade opens it.
    holdings: u64,
}

/// Cached price-band inputs shared by transaction validation and multi-leg execution.
struct BasketPriceState {
    max_slippage_bps: u16,
    price_reference: BasketTradePriceReference,
    moving_prices: Vec<(NetUid, U64F64)>,
}

/// Cached guarded valuation, invariant config, and deferred writes for a single trade or
/// multi-leg rebalance. Only the origin and destination marks can change during one leg, so
/// later legs do not need another full basket sweep or repeated invariant reads/scans.
struct BasketTradeState {
    rows: Vec<(NetUid, u64)>,
    guarded_nav: u64,
    now: u64,
    refill_blocks: u64,
    price: BasketPriceState,
    min_trade_tao: Option<u64>,
    turnover_cap: Option<u64>,
    trade_bucket: Option<(u64, u64)>,
    liquidity_cap: Option<u64>,
    available_subnets: Option<u64>,
    concentration_cap: Option<u64>,
    opened_new_rows: u64,
}

struct BasketTradeFailure {
    attempted: u32,
    error: DispatchError,
}

impl From<DispatchError> for BasketTradeFailure {
    fn from(error: DispatchError) -> Self {
        Self {
            attempted: 1,
            error,
        }
    }
}

impl BasketTradeState {
    fn guarded_value(&self, netuid: NetUid) -> u64 {
        self.rows
            .iter()
            .find(|(row, _)| *row == netuid)
            .map(|(_, value)| *value)
            .unwrap_or(0)
    }

    fn contains(&self, netuid: NetUid) -> bool {
        self.rows.iter().any(|(row, _)| *row == netuid)
    }

    fn set_guarded_value(&mut self, netuid: NetUid, value: u64, exists: bool) {
        if let Some(index) = self.rows.iter().position(|(row, _)| *row == netuid) {
            if exists {
                if let Some((_, current)) = self.rows.get_mut(index) {
                    *current = value;
                }
            } else {
                self.rows.remove(index);
            }
        } else if exists {
            self.rows.push((netuid, value));
        }
    }
}

impl<T: Config> Pallet<T> {
    /// Validator-directed basket rebalance: sell `amount` of the fund's `origin_netuid`
    /// holding for TAO and buy `destination_netuid` with it. Either side may be root
    /// (netuid 0), the fund's TAO cash slot. Fund shares, rates, and watermarks are
    /// untouched: only the composition of the escrow holdings changes.
    ///
    /// Guardrails (see the storage docs on [`crate::BasketDailyTurnoverCap`]):
    /// * each AMM leg must fill fully within [`crate::BasketTradeMaxSlippageBps`] of the
    ///   reference selected by [`crate::BasketTradePriceReferenceMode`] — the strictest of
    ///   the slow EMA, fast EMA, and spot by default, or spot only after governance opts in
    ///   ([`Self::basket_trade_price_limit`]);
    /// * the TAO through the middle is taken from the fund's turnover bucket, sized from
    ///   the fund's guarded NAV ([`Self::guarded_basket_holding_value`]);
    /// * the destination holding may not end above [`crate::BasketLiquidityCap`] of the
    ///   destination pool's alpha reserve, and destination *flow* in one refill
    ///   window is capped the same way (selling the holding does not restore
    ///   headroom);
    /// * the destination holding may not end above [`crate::BasketConcentrationCap`] of
    ///   the fund's guarded NAV;
    /// * both origin and destination (when not root) must have `SubtokenEnabled`;
    /// * the origin (when not root) must fit the fund's inflation-matched sell
    ///   allowance — TAO banked while holding live alpha as subnet inflation accrued
    ///   (`BasketSellAllowanceExceeded`).
    ///
    /// AMM fees are charged like any user swap; the block-author fee is settled through the
    /// same helpers `stake_into_subnet` / `unstake_from_subnet` use.
    ///
    /// `min_amount_out` is the caller's own floor on what the buy leg credits (destination
    /// alpha, or TAO when the destination is root); `0` means none. It sits on top of the
    /// protocol band, which is unchanged.
    pub fn do_swap_basket(
        coldkey: T::AccountId,
        hotkey: T::AccountId,
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        amount: u64,
        min_amount_out: u64,
    ) -> Result<Weight, DispatchError> {
        Self::do_swap_basket_tracked(
            coldkey,
            hotkey,
            origin_netuid,
            destination_netuid,
            amount,
            min_amount_out,
        )
        .map_err(|(_, err)| err)
    }

    /// [`Self::do_swap_basket`] that also reports the weight of the work a failed trade
    /// did — its pre-checks, or the flush and the valuation sweep before the legs rolled
    /// back — so the dispatcher charges that instead of the declared 256-row envelope.
    pub fn do_swap_basket_tracked(
        coldkey: T::AccountId,
        hotkey: T::AccountId,
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        amount: u64,
        min_amount_out: u64,
    ) -> Result<Weight, (Weight, DispatchError)> {
        let precheck = Self::swap_basket_precheck_weight();
        Self::check_swap_basket(&coldkey, &hotkey, origin_netuid, destination_netuid, amount)
            .map_err(|err| (precheck, err.into()))?;

        // Settle at live NAV or snapshot deferred alpha rights before changing composition.
        let (flush_work, _, completed) = Self::flush_basket_deposits_for_hotkey(&hotkey);
        let flush_weight = Self::basket_flush_weight(flush_work);
        if !completed {
            return Err((
                precheck.saturating_add(flush_weight),
                Error::<T>::BasketDepositPending.into(),
            ));
        }

        let escrow = Self::get_beta_escrow_account_id();
        let held =
            Self::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &escrow, origin_netuid)
                .to_u64();
        // A trade that fails after this point swept the fund once (the pre-trade
        // valuation) and may have run a leg before rolling back; charge a whole trade over
        // the rows the fund has, which bounds both. The row count is read on the failure
        // path only (after the rollback it is the pre-trade count), so a successful trade
        // does no work its benchmarked weight does not cover.
        let failed_weight = || {
            let rows = Self::get_basket_holdings(&hotkey).len() as u64;
            Self::swap_basket_weight(rows.max(1))
                .saturating_add(flush_weight)
                .saturating_add(precheck)
        };
        if amount > held {
            return Err((failed_weight(), Error::<T>::NotEnoughStakeToWithdraw.into()));
        }

        let (outcome, rows_opened_noted) = with_transaction(|| {
            match Self::try_swap_basket(
                &hotkey,
                &escrow,
                origin_netuid,
                destination_netuid,
                amount,
                min_amount_out,
            ) {
                Ok(outcome) => TransactionOutcome::Commit(Ok(outcome)),
                Err(err) => TransactionOutcome::Rollback(Err(err)),
            }
        })
        .map_err(|err| (failed_weight(), err))?;

        Self::deposit_event(Event::BasketSwapped {
            hotkey,
            origin_netuid,
            destination_netuid,
            alpha_sold: amount.into(),
            tao_mid: outcome.tao_mid.into(),
            alpha_bought: outcome.alpha_bought.into(),
        });

        let noted_weight = if rows_opened_noted {
            Self::basket_rows_opened_weight()
        } else {
            Weight::zero()
        };
        Ok(Self::swap_basket_weight(outcome.holdings)
            .saturating_add(flush_weight)
            .saturating_add(noted_weight))
    }

    /// Multi-leg basket rebalance with one pending-deposit flush and one initial NAV sweep.
    /// Trade legs are atomic with one another; the flush intentionally precedes their
    /// transaction so it remains settled when a leg fails, as it does for `swap_basket`.
    pub fn do_swap_basket_many_tracked(
        coldkey: T::AccountId,
        hotkey: T::AccountId,
        legs: &[(NetUid, NetUid, AlphaBalance, u64)],
    ) -> Result<Weight, (Weight, DispatchError)> {
        if legs.is_empty() {
            return Err((Weight::zero(), Error::<T>::BasketSwapBatchEmpty.into()));
        }

        let precheck = Self::swap_basket_precheck_weight();
        // Run all checks on leg 0 to preserve exact error precedence; once it passes, the
        // trading/frozen/migration/ownership/root-membership invariants hold for later legs.
        if let Some((origin, destination, amount, _)) = legs.first() {
            Self::check_swap_basket(&coldkey, &hotkey, *origin, *destination, amount.to_u64())
                .map_err(|error| (precheck, error.into()))?;
        }
        for (index, (origin, destination, amount, _)) in legs.iter().enumerate().skip(1) {
            Self::check_swap_basket_leg(*origin, *destination, amount.to_u64()).map_err(
                |error| {
                    (
                        precheck.saturating_mul((index as u64).saturating_add(1)),
                        error.into(),
                    )
                },
            )?;
        }

        let (flush_work, _, completed) = Self::flush_basket_deposits_for_hotkey(&hotkey);
        let flush_weight = Self::basket_flush_weight(flush_work);
        if !completed {
            return Err((
                precheck
                    .saturating_mul(legs.len() as u64)
                    .saturating_add(flush_weight),
                Error::<T>::BasketDepositPending.into(),
            ));
        }
        let escrow = Self::get_beta_escrow_account_id();
        let mut state = Self::basket_trade_state(&hotkey).map_err(|error| {
            let rows = Self::get_basket_holdings(&hotkey).len() as u64;
            (
                Self::swap_basket_many_weight(rows.max(1), 1).saturating_add(flush_weight),
                error,
            )
        })?;
        let initial_rows = state.rows.len() as u64;

        let (outcomes, noted) = with_transaction(|| {
            let mut outcomes = Vec::with_capacity(legs.len());
            for (index, (origin, destination, amount, min_amount_out)) in legs.iter().enumerate() {
                match Self::try_swap_basket_with_state(
                    &hotkey,
                    &escrow,
                    *origin,
                    *destination,
                    amount.to_u64(),
                    *min_amount_out,
                    &mut state,
                ) {
                    Ok(outcome) => outcomes.push((*origin, *destination, amount.to_u64(), outcome)),
                    Err(error) => {
                        return TransactionOutcome::Rollback(Err(BasketTradeFailure {
                            attempted: u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX),
                            error,
                        }));
                    }
                }
            }
            let noted = if Self::flush_basket_trade_state(&hotkey, &state) {
                state.opened_new_rows
            } else {
                0
            };
            TransactionOutcome::Commit(Ok((outcomes, noted)))
        })
        .map_err(|failure| {
            (
                Self::swap_basket_many_weight(initial_rows.max(1), failure.attempted)
                    .saturating_add(flush_weight),
                failure.error,
            )
        })?;

        for (origin_netuid, destination_netuid, alpha_sold, outcome) in outcomes {
            Self::deposit_event(Event::BasketSwapped {
                hotkey: hotkey.clone(),
                origin_netuid,
                destination_netuid,
                alpha_sold: alpha_sold.into(),
                tao_mid: outcome.tao_mid.into(),
                alpha_bought: outcome.alpha_bought.into(),
            });
        }

        Ok(
            Self::swap_basket_many_weight(initial_rows.max(1), legs.len() as u32)
                .saturating_add(flush_weight)
                .saturating_add(Self::basket_rows_opened_weight().saturating_mul(noted)),
        )
    }

    /// The read-only preconditions of `swap_basket`: gates, ownership, subnet existence
    /// and subtoken flags. Nothing is written before they pass, so a trade refused here is
    /// charged [`Self::swap_basket_precheck_weight`] only.
    pub(crate) fn check_swap_basket(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        amount: u64,
    ) -> Result<(), Error<T>> {
        ensure!(
            BasketTradingEnabled::<T>::get(),
            Error::<T>::BasketTradingDisabled
        );
        ensure!(
            !BasketTradingFrozen::<T>::contains_key(hotkey),
            Error::<T>::BasketTradingFrozen
        );
        Self::ensure_beta_basket_seed_idle()?;
        ensure!(
            origin_netuid != destination_netuid,
            Error::<T>::BasketSameSubnet
        );
        ensure!(
            Self::coldkey_owns_hotkey(coldkey, hotkey),
            Error::<T>::NonAssociatedColdKey
        );
        ensure!(
            Self::is_hotkey_registered_on_network(NetUid::ROOT, hotkey),
            Error::<T>::HotKeyNotRegisteredInSubNet
        );
        Self::check_swap_basket_subnet_and_amount(origin_netuid, destination_netuid, amount)
    }

    /// Per-leg preconditions for legs `1..` of `swap_basket_many`, after leg 0's
    /// [`Self::check_swap_basket`] already validated all batch-invariant gates.
    fn check_swap_basket_leg(
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        amount: u64,
    ) -> Result<(), Error<T>> {
        ensure!(
            origin_netuid != destination_netuid,
            Error::<T>::BasketSameSubnet
        );
        Self::check_swap_basket_subnet_and_amount(origin_netuid, destination_netuid, amount)
    }

    fn check_swap_basket_subnet_and_amount(
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        amount: u64,
    ) -> Result<(), Error<T>> {
        ensure!(
            origin_netuid.is_root() || Self::if_subnet_exist(origin_netuid),
            Error::<T>::SubnetNotExists
        );
        ensure!(
            destination_netuid.is_root() || Self::if_subnet_exist(destination_netuid),
            Error::<T>::SubnetNotExists
        );
        if !origin_netuid.is_root() {
            Self::ensure_subtoken_enabled(origin_netuid)?;
        }
        if !destination_netuid.is_root() {
            Self::ensure_subtoken_enabled(destination_netuid)?;
        }
        ensure!(amount > 0, Error::<T>::AmountTooLow);
        Ok(())
    }

    /// Reads [`Self::check_swap_basket`] performs at most: the trading flag, the freeze
    /// row, the seed state, the owner, root membership, two `NetworksAdded`, two
    /// `SubtokenEnabled` lookups, plus the escrow holding read that follows.
    pub fn swap_basket_precheck_weight() -> Weight {
        T::DbWeight::get().reads(10)
    }

    /// Conservative weight charged by transaction validation for one basket leg. Validation
    /// repeats the read-only dispatch prechecks and simulates the sell against a rollback
    /// overlay. A benchmarked one-row trade bounds that work without inventing a separate
    /// unmeasured weight, plus the minimum-trade and three configured-control reads.
    pub fn swap_basket_validation_weight() -> Weight {
        Self::swap_basket_precheck_weight()
            .saturating_add(<T as crate::pallet::Config>::WeightInfo::swap_basket(1))
            .saturating_add(T::DbWeight::get().reads(4))
    }

    /// Reject an uneconomic basket leg during transaction validation, before it can enter the
    /// pool and pay an inclusion fee. The quote uses the same fee mode and guarded price floor
    /// as the dispatch sell leg, but asks the swap engine to roll all state back.
    pub(crate) fn ensure_basket_trade_economic(
        origin_netuid: NetUid,
        amount: u64,
    ) -> Result<(), Error<T>> {
        ensure!(amount > 0, Error::<T>::AmountTooLow);
        let price_state = BasketPriceState {
            max_slippage_bps: BasketTradeMaxSlippageBps::<T>::get(),
            price_reference: BasketTradePriceReferenceMode::<T>::get(),
            moving_prices: Vec::new(),
        };

        let tao_mid = if origin_netuid.is_root() || SubnetMechanism::<T>::get(origin_netuid) != 1 {
            amount
        } else {
            let floor = Self::basket_trade_price_limit(origin_netuid, Leg::Sell, &price_state)
                .map_err(|_| Error::<T>::SlippageTooHigh)?;
            let order = GetTaoForAlpha::<T>::with_amount(amount);
            let out = T::SwapInterface::swap(origin_netuid.into(), order, floor, false, true)
                .map_err(|_| Error::<T>::SlippageTooHigh)?;
            let consumed = out.amount_paid_in.saturating_add(out.fee_paid);
            ensure!(consumed.to_u64() == amount, Error::<T>::SlippageTooHigh);
            ensure!(!out.amount_paid_out.is_zero(), Error::<T>::AmountTooLow);
            out.amount_paid_out.to_u64()
        };

        ensure!(
            tao_mid >= Self::minimum_basket_trade_tao(),
            Error::<T>::AmountTooLow
        );
        Ok(())
    }

    fn minimum_basket_trade_tao() -> u64 {
        DefaultMinStake::<T>::get()
            .to_u64()
            .max(crate::BasketMinTradeTao::<T>::get())
    }

    /// Transactional body of [`Self::do_swap_basket`]; any error rolls the whole trade back.
    fn try_swap_basket(
        hotkey: &T::AccountId,
        escrow: &T::AccountId,
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        amount: u64,
        min_amount_out: u64,
    ) -> Result<(BasketTradeOutcome, bool), DispatchError> {
        let mut state = Self::basket_trade_state(hotkey)?;
        let outcome = Self::try_swap_basket_with_state(
            hotkey,
            escrow,
            origin_netuid,
            destination_netuid,
            amount,
            min_amount_out,
            &mut state,
        )?;
        let rows_opened_noted = Self::flush_basket_trade_state(hotkey, &state);
        Ok((outcome, rows_opened_noted))
    }

    fn flush_basket_trade_state(hotkey: &T::AccountId, state: &BasketTradeState) -> bool {
        if let Some(bucket) = state.trade_bucket {
            BasketTradeBucket::<T>::insert(hotkey, bucket);
        }
        state.opened_new_rows > 0 && Self::note_basket_rows_opened(hotkey)
    }

    fn moving_price(netuid: NetUid, moving_prices: &[(NetUid, U64F64)]) -> U64F64 {
        moving_prices
            .iter()
            .find(|(row, _)| *row == netuid)
            .map(|(_, price)| *price)
            .unwrap_or_else(|| Self::get_moving_alpha_price(netuid))
    }

    /// Load the guarded value of every holding once for a single trade or multi-leg call.
    fn basket_trade_state(hotkey: &T::AccountId) -> Result<BasketTradeState, DispatchError> {
        // Every holding is valued twice: at its realizable quote (the NAV the fund could
        // pay out, used for bookkeeping) and at its guarded mark (the same, capped at the
        // slow-EMA value of the alpha — the figure the turnover budget and the
        // concentration cap are measured against, see [`Self::guarded_basket_holding_value`]).
        let before = Self::try_valued_basket_holdings(hotkey)?;
        // Read each EMA once for the existing guarded valuation, then reuse it for the
        // legacy price limit and post-trade marks.
        let mut guarded_before = Vec::with_capacity(before.len());
        let mut moving_prices = Vec::with_capacity(before.len());
        let mut guarded_nav = 0u64;
        for (netuid, alpha, realizable) in before {
            let moving_price = Self::get_moving_alpha_price(netuid);
            let guarded = Self::guarded_basket_holding_value_with_moving_price(
                netuid,
                alpha.to_u64(),
                realizable,
                moving_price,
            );
            guarded_nav = guarded_nav.saturating_add(guarded);
            guarded_before.push((netuid, guarded));
            moving_prices.push((netuid, moving_price));
        }
        Ok(BasketTradeState {
            rows: guarded_before,
            guarded_nav,
            now: Self::get_current_block_as_u64(),
            refill_blocks: BasketTradeRefillBlocks::<T>::get().max(1),
            price: BasketPriceState {
                max_slippage_bps: BasketTradeMaxSlippageBps::<T>::get(),
                price_reference: BasketTradePriceReferenceMode::<T>::get(),
                moving_prices,
            },
            min_trade_tao: None,
            turnover_cap: None,
            trade_bucket: None,
            liquidity_cap: None,
            available_subnets: None,
            concentration_cap: None,
            opened_new_rows: 0,
        })
    }

    /// Execute one leg against a cached guarded valuation, then update only the two marks
    /// whose pools or holdings changed.
    fn try_swap_basket_with_state(
        hotkey: &T::AccountId,
        escrow: &T::AccountId,
        origin_netuid: NetUid,
        destination_netuid: NetUid,
        amount: u64,
        min_amount_out: u64,
        state: &mut BasketTradeState,
    ) -> Result<BasketTradeOutcome, DispatchError> {
        let guarded_nav_before = state.guarded_nav;
        let guarded_origin_before = state.guarded_value(origin_netuid);
        let guarded_destination_before = state.guarded_value(destination_netuid);
        let destination_is_new = !state.contains(destination_netuid);
        let holdings_before = state.rows.len() as u64;

        // --- 1. Sell leg: origin holding -> free TAO on the origin pot.
        // Inflation-matched sell allowance is checked inside the sell (estimated) and
        // recorded from the actual TAO taken out of the pool.
        let tao_mid: u64 =
            Self::sell_basket_leg(hotkey, escrow, origin_netuid, amount.into(), &state.price)?;
        let min_trade_tao = *state
            .min_trade_tao
            .get_or_insert_with(Self::minimum_basket_trade_tao);
        ensure!(tao_mid >= min_trade_tao, Error::<T>::AmountTooLow);

        // --- 2. Turnover budget, charged on the TAO through the middle and sized from the
        // guarded (un-pumpable) NAV.
        Self::consume_basket_trade_budget(hotkey, guarded_nav_before, tao_mid, state)?;

        // --- 3. Move the cash from the origin pot to the destination pot.
        let destination_account =
            Self::get_subnet_account_id(destination_netuid).ok_or(Error::<T>::SubnetNotExists)?;
        Self::transfer_tao_from_subnet(origin_netuid, &destination_account, tao_mid.into())?;

        // --- 4. Buy leg: TAO -> destination holding.
        let alpha_bought = Self::buy_basket_leg(
            hotkey,
            escrow,
            destination_netuid,
            tao_mid.into(),
            &state.price,
        )?;

        // --- 4a. Caller's floor on the credited amount (fees already settled in the leg).
        // The unit follows the destination: alpha, or rao of TAO for the root cash slot.
        ensure!(
            alpha_bought.to_u64() >= min_amount_out,
            Error::<T>::BasketMinOutNotMet
        );

        // --- 4a'. A buy on a subnet the fund did not hold opens a row that a single-hotkey
        // claim declared earlier in this transaction did not count. Defer and deduplicate the
        // storage write until the trade batch commits. The root cash slot is exempt: every
        // claim reserves it.
        if destination_is_new && !destination_netuid.is_root() {
            state.opened_new_rows = state.opened_new_rows.saturating_add(1);
        }

        // --- 4b. Liquidity rule: the fund may not hold more of the destination than
        // `BasketLiquidityCap` of the pool's alpha reserve, and may not *buy*
        // more than that share in one refill window (the standing holding resets
        // on unwind; the flow counter does not).
        let destination_held = if destination_netuid.is_root() {
            None
        } else {
            let held = Self::get_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey,
                escrow,
                destination_netuid,
            )
            .to_u64();
            let reserve = SubnetAlphaIn::<T>::get(destination_netuid).to_u64();
            let cap = *state
                .liquidity_cap
                .get_or_insert_with(|| BasketLiquidityCap::<T>::get() as u64);
            Self::ensure_within_liquidity_cap(held, reserve, cap)?;
            Self::consume_basket_liquidity_flow(
                hotkey,
                destination_netuid,
                alpha_bought.to_u64(),
                reserve,
                cap,
                state,
            )?;
            Some(held)
        };

        // --- 5. Shape rule on the post-trade fund. The trade moved only the origin and
        // destination pools (root is 1:1), so every other row's mark is unchanged and the
        // full re-valuation collapses to re-quoting those two holdings. The destination is
        // measured at its realizable value (a pump there only makes the check stricter);
        // the fund it is measured against is the guarded NAV, which a same-block pump of
        // any held pool cannot inflate.
        let (origin_exists, _, origin_after) =
            Self::basket_holding_marks(hotkey, escrow, origin_netuid, None, state)?;
        let (destination_exists, destination_value, destination_after) =
            Self::basket_holding_marks(
                hotkey,
                escrow,
                destination_netuid,
                destination_held,
                state,
            )?;
        let guarded_nav_after: u64 = guarded_nav_before
            .saturating_sub(guarded_origin_before)
            .saturating_sub(guarded_destination_before)
            .saturating_add(origin_after)
            .saturating_add(destination_after);
        Self::ensure_within_concentration_cap(destination_value, guarded_nav_after, state)?;

        state.set_guarded_value(origin_netuid, origin_after, origin_exists);
        state.set_guarded_value(destination_netuid, destination_after, destination_exists);
        state.guarded_nav = guarded_nav_after;

        Ok(BasketTradeOutcome {
            tao_mid,
            alpha_bought: alpha_bought.to_u64(),
            holdings: holdings_before.saturating_add(u64::from(destination_is_new)),
        })
    }

    /// The fund's current holding on `netuid` at both marks: `(realizable, guarded)`, priced
    /// like a row of [`Self::try_valued_basket_holdings`] (terminal garbage is zero) and
    /// then capped by [`Self::guarded_basket_holding_value`].
    fn basket_holding_marks(
        hotkey: &T::AccountId,
        escrow: &T::AccountId,
        netuid: NetUid,
        held: Option<u64>,
        state: &BasketTradeState,
    ) -> Result<(bool, u64, u64), DispatchError> {
        let held = held.unwrap_or_else(|| {
            Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, escrow, netuid).to_u64()
        });
        let realizable = Self::try_realizable_tao_for_alpha(netuid, held)?.unwrap_or(0);
        Ok((
            held != 0,
            realizable,
            if netuid.is_root() {
                realizable
            } else {
                Self::guarded_basket_holding_value_with_moving_price(
                    netuid,
                    held,
                    realizable,
                    Self::moving_price(netuid, &state.price.moving_prices),
                )
            },
        ))
    }

    /// The guarded mark of `alpha` on `netuid` given its `realizable` quote:
    /// `min(realizable, alpha × slow EMA)`. Root cash is TAO 1:1 and passes through.
    ///
    /// The realizable quote is bounded only by the pool's TAO reserve, and a pumper grows
    /// that reserve by whatever TAO they deposit — so for one block a held thin pool can be
    /// marked at roughly the pump size, inflating the NAV the turnover budget and the
    /// concentration cap are measured against (a refused oversize buy becomes admitted).
    /// The slow EMA cannot be moved inside a block, so capping the mark at the EMA value
    /// of the alpha makes both guards un-pumpable. The cap is one-sided on purpose: a pool
    /// trading above its monthly EMA — or above parity, where the slow EMA clamps at 1.0 —
    /// is under-marked, which only tightens the guards (smaller budget, stricter cap).
    pub(crate) fn guarded_basket_holding_value(netuid: NetUid, alpha: u64, realizable: u64) -> u64 {
        Self::guarded_basket_holding_value_with_moving_price(
            netuid,
            alpha,
            realizable,
            Self::get_moving_alpha_price(netuid),
        )
    }

    fn guarded_basket_holding_value_with_moving_price(
        netuid: NetUid,
        alpha: u64,
        realizable: u64,
        moving_price: U64F64,
    ) -> u64 {
        if netuid.is_root() {
            return realizable;
        }
        let ema_value: u64 = moving_price
            .saturating_mul(U64F64::saturating_from_num(alpha))
            .saturating_to_num::<u64>();
        realizable.min(ema_value)
    }

    /// Sell `alpha` of the fund's `netuid` holding for TAO, leaving the TAO on the subnet's
    /// pot for the caller to move on. Root is the fund's cash slot: TAO 1:1, no pool. A
    /// dynamic subnet must fill fully at or above the price floor.
    fn sell_basket_leg(
        hotkey: &T::AccountId,
        escrow: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
        price_state: &BasketPriceState,
    ) -> Result<u64, DispatchError> {
        // Only alpha that really left the holding may be sold (or, on root, moved on): a
        // short debit would otherwise still be swapped for TAO in full, letting the fund sell
        // alpha it never held.
        if netuid.is_root() {
            let removed = Self::debit_root_slot(hotkey, escrow, alpha.to_u64().into());
            ensure!(
                removed.to_u64() == alpha.to_u64(),
                Error::<T>::NotEnoughStakeToWithdraw
            );
            return Ok(alpha.to_u64());
        }
        Self::ensure_basket_sell_within_allowance(hotkey, netuid, alpha)?;
        // Settle + shrink live total before the escrow debit so the last accrual uses
        // the pre-sale holding and total_live_alpha stays in sync.
        Self::note_basket_holding_decrease(hotkey, netuid, alpha.to_u64());
        let alpha_removed =
            Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(hotkey, escrow, netuid, alpha);
        ensure!(alpha_removed == alpha, Error::<T>::NotEnoughStakeToWithdraw);
        let floor = Self::basket_trade_price_limit(netuid, Leg::Sell, price_state)?;
        let out = Self::swap_alpha_for_tao(netuid, alpha, floor, false)?;
        let consumed = out.amount_paid_in.saturating_add(out.fee_paid);
        ensure!(consumed == alpha, Error::<T>::SlippageTooHigh);
        ensure!(!out.amount_paid_out.is_zero(), Error::<T>::AmountTooLow);

        let fee_outflow = Self::settle_alpha_fee_to_author(netuid, out.fee_to_block_author)?;
        Self::flow_sell(netuid, out.amount_paid_out);
        Self::record_protocol_outflow(netuid, out.amount_paid_out.saturating_add(fee_outflow));
        // Count TAO the fund received from the pool against its banked sell allowance.
        Self::record_basket_extraction(hotkey, netuid, out.amount_paid_out);
        Ok(out.amount_paid_out.to_u64())
    }

    /// Buy alpha on `netuid` with `tao` already sitting on the subnet's pot and credit it to
    /// the fund's holding. Root is the fund's cash slot: TAO 1:1, no pool. A dynamic subnet
    /// must fill fully at or below the price ceiling.
    fn buy_basket_leg(
        hotkey: &T::AccountId,
        escrow: &T::AccountId,
        netuid: NetUid,
        tao: TaoBalance,
        price_state: &BasketPriceState,
    ) -> Result<AlphaBalance, DispatchError> {
        if netuid.is_root() {
            Self::credit_root_slot(hotkey, escrow, tao);
            return Ok(tao.to_u64().into());
        }
        let ceiling = Self::basket_trade_price_limit(netuid, Leg::Buy, price_state)?;
        let out = Self::swap_tao_for_alpha(netuid, tao, ceiling, false)?;
        let consumed = out.amount_paid_in.saturating_add(out.fee_paid);
        ensure!(consumed == tao, Error::<T>::SlippageTooHigh);
        ensure!(!out.amount_paid_out.is_zero(), Error::<T>::AmountTooLow);

        Self::settle_tao_fee_to_author(netuid, out.fee_to_block_author)?;
        // Same basis as `stake_into_subnet`: what entered the pool, fee excluded.
        Self::flow_buy(netuid, out.amount_paid_in);
        Self::record_protocol_inflow(netuid, out.amount_paid_in);
        // Settle against the pre-buy holding, then grow live total before the credit so
        // newly bought alpha does not absorb past inflation.
        Self::note_basket_holding_increase(hotkey, netuid, out.amount_paid_out.to_u64());
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
            hotkey,
            escrow,
            netuid,
            out.amount_paid_out,
        );
        Ok(out.amount_paid_out)
    }

    /// AMM `price_limit` (TAO per alpha × 10⁹) for one trade leg, shifted against the trade
    /// by [`crate::BasketTradeMaxSlippageBps`] (up for a buy ceiling, down for a sell floor).
    ///
    /// [`crate::BasketTradePriceReferenceMode`] selects the reference:
    /// * `SpotOnly` (governance opt-in): current spot for both legs. The slow and fast EMAs
    ///   are not read or required, so a subnet with a valid spot remains tradeable before its
    ///   moving prices exist and after a spot move leaves its EMAs behind.
    /// * `StrictestEmaAndSpot` (default): sell floor from `max(slow EMA, fast EMA, spot)` and
    ///   buy ceiling from `min(slow EMA, fast EMA, spot)`. This retains the legacy anchors
    ///   against same-block and held price manipulation, but refuses a trade when either EMA
    ///   is missing or zero.
    ///
    /// Governance can tune the band with `AdminUtils::sudo_set_basket_trade_max_slippage_bps`
    /// and select either mode with `AdminUtils::sudo_set_basket_trade_price_reference`.
    /// A zero or missing spot is refused in both modes. When spot has already crossed the
    /// bound, refusing here keeps the caller-facing error `SlippageTooHigh` rather than the
    /// engine's `PriceLimitExceeded`.
    fn basket_trade_price_limit(
        netuid: NetUid,
        leg: Leg,
        price_state: &BasketPriceState,
    ) -> Result<TaoBalance, DispatchError> {
        let spot: U64F64 = T::SwapInterface::current_alpha_price(netuid.into());
        ensure!(
            spot > U64F64::saturating_from_num(0),
            Error::<T>::SlippageTooHigh
        );
        let reference = match price_state.price_reference {
            BasketTradePriceReference::SpotOnly => spot,
            BasketTradePriceReference::StrictestEmaAndSpot => {
                let slow = Self::moving_price(netuid, &price_state.moving_prices);
                ensure!(
                    slow > U64F64::saturating_from_num(0),
                    Error::<T>::SlippageTooHigh
                );
                let fast: U64F64 =
                    SubnetFastMovingPrice::<T>::get(netuid).ok_or(Error::<T>::SlippageTooHigh)?;
                ensure!(
                    fast > U64F64::saturating_from_num(0),
                    Error::<T>::SlippageTooHigh
                );
                match leg {
                    Leg::Buy => slow.min(fast).min(spot),
                    Leg::Sell => slow.max(fast).max(spot),
                }
            }
        };
        let band = u64::from(price_state.max_slippage_bps);
        let bps = match leg {
            Leg::Buy => BPS_DENOMINATOR.saturating_add(band),
            Leg::Sell => BPS_DENOMINATOR.saturating_sub(band),
        };
        let bound: U64F64 = reference
            .saturating_mul(U64F64::saturating_from_num(bps))
            .safe_div(U64F64::saturating_from_num(BPS_DENOMINATOR));
        let already_past = match leg {
            Leg::Buy => spot > bound,
            Leg::Sell => spot < bound,
        };
        ensure!(!already_past, Error::<T>::SlippageTooHigh);

        let limit = bound.saturating_mul(U64F64::saturating_from_num(PRICE_LIMIT_SCALE));
        Ok(limit.saturating_to_num::<u64>().into())
    }

    /// Test-only access to the leg bound in integer TAO per alpha, scaled by 10⁹.
    #[cfg(test)]
    pub(crate) fn basket_trade_price_limit_for_test(
        netuid: NetUid,
        buy: bool,
    ) -> Result<u64, DispatchError> {
        let price_state = BasketPriceState {
            max_slippage_bps: BasketTradeMaxSlippageBps::<T>::get(),
            price_reference: BasketTradePriceReferenceMode::<T>::get(),
            moving_prices: Vec::new(),
        };
        Self::basket_trade_price_limit(netuid, if buy { Leg::Buy } else { Leg::Sell }, &price_state)
            .map(|limit| limit.to_u64())
    }

    /// Take `tao_mid` out of the fund's turnover bucket after refilling it for the blocks
    /// elapsed (capacity `nav_before × BasketDailyTurnoverCap / u16::MAX` with `nav_before`
    /// the guarded NAV, full refill over [`crate::BasketTradeRefillBlocks`]).
    ///
    /// Updates `state.trade_bucket` in memory; the caller flushes it once after all legs
    /// succeed inside the transaction so rollback semantics remain unchanged.
    fn consume_basket_trade_budget(
        hotkey: &T::AccountId,
        nav_before: u64,
        tao_mid: u64,
        state: &mut BasketTradeState,
    ) -> DispatchResult {
        let now = state.now;
        let turnover_cap = *state
            .turnover_cap
            .get_or_insert_with(|| BasketDailyTurnoverCap::<T>::get() as u64);
        let budget = Self::basket_trade_budget_tao_with_cap(nav_before, turnover_cap);
        let bucket = state
            .trade_bucket
            .or_else(|| BasketTradeBucket::<T>::get(hotkey));
        let available = Self::basket_trade_bucket_level(bucket, now, budget, state.refill_blocks);
        let remaining = available
            .checked_sub(tao_mid)
            .ok_or(Error::<T>::BasketTurnoverBudgetExceeded)?;
        state.trade_bucket = Some((remaining, now));
        Ok(())
    }

    /// Cumulative destination flow in the current refill window. Decays linearly
    /// to zero over [`crate::BasketTradeRefillBlocks`]. Missing row is zero.
    fn basket_liquidity_used_at(
        hotkey: &T::AccountId,
        netuid: NetUid,
        now: u64,
        state: &BasketTradeState,
    ) -> u64 {
        match BasketLiquidityUsed::<T>::get(hotkey, netuid) {
            None => 0,
            Some((used, last_block)) => {
                let refill_blocks = state.refill_blocks;
                let elapsed = now.saturating_sub(last_block);
                if elapsed >= refill_blocks {
                    0
                } else {
                    let remaining = refill_blocks.saturating_sub(elapsed);
                    Self::mul_div_u64(used, remaining, refill_blocks)
                }
            }
        }
    }

    /// Charge `alpha_bought` against the destination's refill-window flow cap
    /// (same share of `SubnetAlphaIn` as the standing liquidity cap). Root is
    /// exempt. This is what stops accumulate/unwind wash: selling the holding
    /// does not restore flow headroom.
    fn consume_basket_liquidity_flow(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha_bought: u64,
        reserve: u64,
        cap: u64,
        state: &BasketTradeState,
    ) -> DispatchResult {
        let now = state.now;
        let used = Self::basket_liquidity_used_at(hotkey, netuid, now, state);
        let new_used = used.saturating_add(alpha_bought);
        ensure!(
            Self::share_within_cap(new_used, reserve, cap),
            Error::<T>::BasketLiquidityCapExceeded
        );
        BasketLiquidityUsed::<T>::insert(hotkey, netuid, (new_used, now));
        Ok(())
    }

    /// Post-buy liquidity check: the fund's holding on `netuid` may not exceed
    /// [`crate::BasketLiquidityCap`] of the pool's alpha reserve. Root is the fund's cash
    /// slot with no pool and is exempt. Realizable value (the concentration cap's measure)
    /// is bounded by the pool's TAO reserve, so it cannot see a fund accumulating a thin
    /// pool's supply while counterparties sell into its price support; this rule can.
    fn ensure_within_liquidity_cap(held: u64, reserve: u64, cap: u64) -> DispatchResult {
        ensure!(
            Self::share_within_cap(held, reserve, cap),
            Error::<T>::BasketLiquidityCapExceeded
        );
        Ok(())
    }

    /// The basket concentration cap ([`crate::BasketConcentrationCap`], u16-normalized) when
    /// it is enforceable with `available` subnets, else `None`. A cap of 1/16 needs at least
    /// 16 destinations to be satisfiable, so the rule is skipped while the chain has fewer
    /// (young chains, tests).
    #[cfg(test)]
    pub(crate) fn binding_basket_concentration_cap(available: u64) -> Option<u64> {
        Self::binding_basket_concentration_cap_for(
            available,
            BasketConcentrationCap::<T>::get() as u64,
        )
    }

    fn binding_basket_concentration_cap_for(available: u64, cap: u64) -> Option<u64> {
        let min_dests_for_cap = (u16::MAX as u64).div_ceil(cap.max(1));
        (available >= min_dests_for_cap).then_some(cap)
    }

    /// `part / whole <= cap / u16::MAX`, computed in u128 so chain-scale TAO values cannot
    /// overflow. `whole == 0` (empty fund) trivially passes.
    pub(crate) fn share_within_cap(part: u64, whole: u64, cap: u64) -> bool {
        u128::from(part).saturating_mul(u128::from(u16::MAX))
            <= u128::from(cap).saturating_mul(u128::from(whole))
    }

    /// Post-trade concentration check: the destination holding's realizable value may not
    /// exceed [`crate::BasketConcentrationCap`] of the fund's guarded NAV.
    fn ensure_within_concentration_cap(
        destination_value: u64,
        nav: u64,
        state: &mut BasketTradeState,
    ) -> DispatchResult {
        let available = *state
            .available_subnets
            .get_or_insert_with(|| Self::get_all_subnet_netuids().len() as u64);
        let cap = *state
            .concentration_cap
            .get_or_insert_with(|| BasketConcentrationCap::<T>::get() as u64);
        if let Some(cap) = Self::binding_basket_concentration_cap_for(available, cap) {
            ensure!(
                Self::share_within_cap(destination_value, nav, cap),
                Error::<T>::BasketConcentrationCapExceeded
            );
        }
        Ok(())
    }

    /// Weight of one basket trade over `num_holdings` escrow rows: two AMM legs with fee
    /// settlement plus the pre-trade realizable-NAV sweep and the two post-trade re-quotes
    /// (origin and destination), as benchmarked.
    ///
    /// Plus one `BasketLiquidityUsed` get/insert on a non-root destination. The existing
    /// benchmark includes the minimum-trade lookup and more EMA reads than the now-cached
    /// execution path; its allowance also covers the once-per-dispatch band, reference, and
    /// refill reads. Legacy mode still reads each leg's fast EMA, as the benchmark does.
    /// Do not invent CPU time here — CI's reference `bench-patch` updates
    /// [`WeightInfo::swap_basket`](crate::weights::WeightInfo::swap_basket).
    pub fn swap_basket_weight(num_holdings: u64) -> Weight {
        <T as crate::pallet::Config>::WeightInfo::swap_basket(
            u32::try_from(num_holdings).unwrap_or(u32::MAX),
        )
        .saturating_add(T::DbWeight::get().reads_writes(2, 1))
    }

    /// Weight of a multi-leg call: one full basket trade envelope followed by one
    /// single-row envelope per additional leg. Later legs use the cached valuation and
    /// only re-quote their origin and destination, so this safely overprices their work.
    pub fn swap_basket_many_weight(num_holdings: u64, num_legs: u32) -> Weight {
        <T as crate::pallet::Config>::WeightInfo::swap_basket_many(
            u32::try_from(num_holdings).unwrap_or(u32::MAX),
            num_legs,
        )
        .saturating_add(
            T::DbWeight::get()
                .reads_writes(u64::from(num_legs).saturating_mul(2), u64::from(num_legs)),
        )
    }

    /// Record that each leg can write when its buy opens a fund row
    /// ([`Pallet::note_basket_rows_opened`]).
    fn basket_rows_opened_weight_for_legs(num_legs: u32) -> Weight {
        Self::basket_rows_opened_weight().saturating_mul(u64::from(num_legs))
    }

    /// Pre-dispatch envelope for [`Pallet::swap_basket_many`]: one capped initial sweep,
    /// one conservative per-leg allowance, one shared pending-deposit flush, and one
    /// opened-row record for each leg.
    pub fn swap_basket_many_declared_weight(num_legs: u32) -> Weight {
        Self::swap_basket_many_weight(MAX_BASKET_ROWS, num_legs)
            .saturating_add(Self::basket_flush_weight_bound())
            .saturating_add(Self::basket_rows_opened_weight_for_legs(num_legs))
    }

    pub fn swap_basket_many_declared_weight_for(hotkey: &T::AccountId, num_legs: u32) -> Weight {
        Self::swap_basket_many_weight(MAX_BASKET_ROWS, num_legs)
            .saturating_add(Self::root_pending_dividend_weight_for(hotkey, true))
            .saturating_add(Self::basket_rows_opened_weight_for_legs(num_legs))
    }

    /// Worst-case pre-dispatch weight of `swap_basket`: the capped trade plus aggregate
    /// pending-dividend settlement and the opened-row record. Runtime calls use the
    /// hotkey-specific variant below and refund to actual post-dispatch work.
    pub fn swap_basket_declared_weight() -> Weight {
        Self::swap_basket_weight(MAX_BASKET_ROWS)
            .saturating_add(Self::basket_flush_weight_bound())
            .saturating_add(Self::basket_rows_opened_weight())
    }

    pub fn swap_basket_declared_weight_for(hotkey: &T::AccountId) -> Weight {
        Self::swap_basket_weight(MAX_BASKET_ROWS)
            .saturating_add(Self::root_pending_dividend_weight_for(hotkey, true))
            .saturating_add(Self::basket_rows_opened_weight())
    }
}
