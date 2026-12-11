//! Per-fund inflation-matched basket sell allowance.
//!
//! Root baskets may only extract TAO from a subnet up to each fund's share of that
//! subnet's cumulative inflation TAO (`SubnetTaoInEmission` + `SubnetExcessTao`
//! accrued over every coinbase block, stored in [`crate::SubnetCumulativeTaoEmission`]).
//!
//! Each fund's share is its non-decreasing [`crate::BasketSellBasis`] over
//! [`crate::BasketSellBasisTotal`]. Sales do not shrink the basis: using live holdings
//! as the share would let one fund sell, shrink its weight, and raise everyone else's
//! allowance so total extraction can exceed cumulative injection.
//!
//! Dissolution conversions are exempt so a subnet teardown cannot stall. Claims and
//! deferred dividend sells clamp to the remaining allowance and leave unsold
//! entitlement claimable later.

use super::*;
use frame_support::{dispatch::DispatchResult, ensure};
use safe_math::*;
use sp_runtime::traits::Zero;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

impl<T: Config> Pallet<T> {
    /// If this subnet has no durable sell basis yet, seed each fund's basis from its
    /// current escrow holding (same choice as [`crate::migrations::migrate_seed_basket_sell_cap`]).
    /// When that seeds at least one fund and cumulative inflation is still zero, also seed
    /// cumulative from [`crate::SubnetTAO`] so established pools are not frozen. New subnets
    /// that receive dividends through the flush path grow basis without hitting this, so their
    /// cumulative stays inflation-only.
    fn ensure_basket_sell_cap_seeded(netuid: NetUid) {
        if netuid.is_root() || BasketSellBasisTotal::<T>::get(netuid) > 0 {
            return;
        }
        let escrow = Self::get_beta_escrow_account_id();
        let mut seeded = false;
        for (hotkey, _) in BasketShares::<T>::iter() {
            let alpha =
                Self::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &escrow, netuid).to_u64();
            if alpha == 0 {
                continue;
            }
            Self::increase_basket_sell_basis(&hotkey, netuid, alpha);
            seeded = true;
        }
        if seeded && SubnetCumulativeTaoEmission::<T>::get(netuid).is_zero() {
            let pool = SubnetTAO::<T>::get(netuid);
            if !pool.is_zero() {
                SubnetCumulativeTaoEmission::<T>::insert(netuid, pool);
            }
        }
    }

    /// TAO this fund may still extract by selling `netuid` alpha.
    ///
    /// `floor(cumulative_inflation * fund_basis / total_basis) - extracted`, or zero when
    /// the fund has no basis or the subnet has no basis total yet.
    pub fn remaining_basket_sell_allowance_tao(
        hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> TaoBalance {
        Self::remaining_basket_sell_allowance_tao_inner(hotkey, netuid, false)
    }

    fn remaining_basket_sell_allowance_tao_inner(
        hotkey: &T::AccountId,
        netuid: NetUid,
        count_pending_as_basis: bool,
    ) -> TaoBalance {
        if netuid.is_root() {
            return TaoBalance::from(u64::MAX);
        }
        Self::ensure_basket_sell_cap_seeded(netuid);
        let mut basis = BasketSellBasis::<T>::get(hotkey, netuid);
        let mut total = BasketSellBasisTotal::<T>::get(netuid);
        if count_pending_as_basis {
            let pending = PendingBasketDeposits::<T>::get(hotkey, netuid).to_u64();
            basis = basis.saturating_add(pending);
            total = total.saturating_add(pending);
        }
        if basis == 0 || total == 0 {
            return TaoBalance::ZERO;
        }
        let cumulative = SubnetCumulativeTaoEmission::<T>::get(netuid).to_u64();
        let entitled = Self::mul_div_u64(cumulative, basis, total);
        let extracted = BasketExtractedTao::<T>::get(hotkey, netuid).to_u64();
        TaoBalance::from(entitled.saturating_sub(extracted))
    }

    /// Grow the fund's non-decreasing sell basis on `netuid` by `alpha` (dividends
    /// credited into the holding, alpha bought via `swap_basket`, or deposit buys via
    /// `stake_into_basket`).
    pub fn increase_basket_sell_basis(hotkey: &T::AccountId, netuid: NetUid, alpha: u64) {
        if netuid.is_root() || alpha == 0 {
            return;
        }
        BasketSellBasis::<T>::mutate(hotkey, netuid, |basis| {
            *basis = basis.saturating_add(alpha);
        });
        BasketSellBasisTotal::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(alpha);
        });
    }

    /// Record TAO this fund extracted from `netuid` by selling basket alpha.
    pub fn record_basket_extraction(hotkey: &T::AccountId, netuid: NetUid, tao: TaoBalance) {
        if netuid.is_root() || tao.is_zero() {
            return;
        }
        BasketExtractedTao::<T>::mutate(hotkey, netuid, |extracted| {
            *extracted = extracted.saturating_add(tao);
        });
    }

    /// Accrue one coinbase block's pool-side TAO emission into the cumulative counter.
    pub fn accrue_subnet_cumulative_tao_emission(netuid: NetUid, tao: TaoBalance) {
        if netuid.is_root() || tao.is_zero() {
            return;
        }
        SubnetCumulativeTaoEmission::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(tao);
        });
    }

    /// Largest alpha amount whose estimated sale TAO fits in `tao_budget` on `netuid`.
    ///
    /// Uses spot price as a linear upper bound (concave sells realize less TAO per alpha
    /// than spot × alpha, so this may slightly over-allow; the post-sale record tracks
    /// actual TAO extracted). Returns zero when the budget is zero or spot is zero.
    pub fn max_alpha_for_tao_budget(netuid: NetUid, tao_budget: TaoBalance) -> u64 {
        let budget = tao_budget.to_u64();
        if budget == 0 || netuid.is_root() {
            return 0;
        }
        let price =
            U64F64::saturating_from_num(T::SwapInterface::current_alpha_price(netuid.into()));
        if price <= U64F64::saturating_from_num(0) {
            return 0;
        }
        U64F64::saturating_from_num(budget)
            .safe_div(price)
            .saturating_to_num::<u64>()
    }

    /// Cap `alpha` so its estimated sale fits the fund's remaining sell allowance.
    ///
    /// When `count_pending_as_basis` is true, pending dividend alpha on this subnet is
    /// treated as part of the fund's basis for the allowance math (deferred claims sell
    /// pending before it is flushed into the escrow holding).
    pub fn clamp_alpha_to_basket_sell_allowance(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: u64,
    ) -> u64 {
        Self::clamp_alpha_to_basket_sell_allowance_inner(hotkey, netuid, alpha, false)
    }

    /// Like [`Self::clamp_alpha_to_basket_sell_allowance`], counting pending deposits as basis.
    pub fn clamp_alpha_to_basket_sell_allowance_with_pending(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: u64,
    ) -> u64 {
        Self::clamp_alpha_to_basket_sell_allowance_inner(hotkey, netuid, alpha, true)
    }

    fn clamp_alpha_to_basket_sell_allowance_inner(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: u64,
        count_pending_as_basis: bool,
    ) -> u64 {
        if alpha == 0 || netuid.is_root() {
            return alpha;
        }
        let allowance =
            Self::remaining_basket_sell_allowance_tao_inner(hotkey, netuid, count_pending_as_basis);
        if allowance.is_zero() {
            return 0;
        }
        if let Ok(Some(cost)) = Self::try_realizable_tao_for_alpha(netuid, alpha)
            && cost <= allowance.to_u64()
        {
            return alpha;
        }
        let max_alpha = Self::max_alpha_for_tao_budget(netuid, allowance);
        alpha.min(max_alpha)
    }

    /// Refuse a `swap_basket` sell when the requested alpha's estimated TAO exceeds the
    /// fund's remaining allowance on that subnet.
    pub fn ensure_basket_sell_within_allowance(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> DispatchResult {
        if netuid.is_root() || alpha.is_zero() {
            return Ok(());
        }
        let allowance = Self::remaining_basket_sell_allowance_tao(hotkey, netuid);
        // No realizable quote (zero spot / terminal pool): do not map that to an
        // allowance error — the sell path raises SlippageTooHigh / liquidity errors.
        let Some(estimated) = Self::try_realizable_tao_for_alpha(netuid, alpha.to_u64())? else {
            return Ok(());
        };
        ensure!(
            estimated <= allowance.to_u64(),
            Error::<T>::BasketSellAllowanceExceeded
        );
        Ok(())
    }
}
