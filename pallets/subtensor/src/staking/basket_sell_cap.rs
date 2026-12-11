//! Per-fund inflation-matched basket sell allowance.
//!
//! Root baskets may only extract TAO from a subnet up to each fund's share of that
//! subnet's cumulative inflation TAO (`SubnetTaoInEmission` + `SubnetExcessTao`
//! accrued over every coinbase block, stored in [`crate::SubnetCumulativeTaoEmission`]).
//! The cumulative counter starts at 0 for every subnet and grows only from forward
//! inflation — it is never seeded from [`crate::SubnetTAO`].
//!
//! Each fund's share is its non-decreasing [`crate::BasketSellBasis`] over
//! [`crate::BasketSellBasisTotal`]. Sales do not shrink the basis: using live holdings
//! as the share would let one fund sell, shrink its weight, and raise everyone else's
//! allowance so total extraction can exceed cumulative injection. Basis is seeded once
//! at upgrade from escrow holdings; hot paths never scan all funds.
//!
//! When [`crate::BasketSellBasisTotal`] is still zero for a subnet (pre-migration test
//! fixtures that install holdings without going through the seed), the cap is not yet
//! active and allowance is treated as unlimited.
//!
//! Dissolution conversions are exempt so a subnet teardown cannot stall. Claims and
//! deferred dividend sells clamp to the remaining allowance; unsold claim alpha is
//! reserved for that staker (see [`crate::BasketCapDeferredAlpha`]) so a capped claim
//! cannot re-drain uncapped holdings like root cash.

use super::*;
use frame_support::{dispatch::DispatchResult, ensure};
use sp_runtime::traits::Zero;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

impl<T: Config> Pallet<T> {
    /// TAO this fund may still extract by selling `netuid` alpha.
    ///
    /// `floor(cumulative_inflation * fund_basis / total_basis) - extracted`, or zero when
    /// the fund has no basis. When the subnet has no basis total yet the cap is inactive
    /// and this returns the maximum (`u64::MAX`).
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
        let mut basis = BasketSellBasis::<T>::get(hotkey, netuid);
        let mut total = BasketSellBasisTotal::<T>::get(netuid);
        if count_pending_as_basis {
            let pending = PendingBasketDeposits::<T>::get(hotkey, netuid).to_u64();
            basis = basis.saturating_add(pending);
            total = total.saturating_add(pending);
        }
        // Cap inactive until at least one fund has a durable basis on this subnet
        // (upgrade seed or a live dividend/buy path). Avoids unbounded hot-path scans.
        if total == 0 {
            return TaoBalance::from(u64::MAX);
        }
        if basis == 0 {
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

    /// Escrow alpha on `netuid` available to share-based claims (excludes alpha reserved
    /// for allowance-capped claimants).
    pub fn basket_claimable_escrow_alpha(hotkey: &T::AccountId, netuid: NetUid) -> u64 {
        let escrow = Self::get_beta_escrow_account_id();
        let held =
            Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, &escrow, netuid).to_u64();
        held.saturating_sub(BasketCapDeferredAlphaTotal::<T>::get(hotkey, netuid).to_u64())
    }

    /// Reserve `alpha` of escrowed `netuid` holding for `coldkey` after an allowance-capped
    /// claim. The alpha stays in escrow but is excluded from other stakers' share claims.
    pub fn reserve_basket_cap_deferred_alpha(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        alpha: u64,
    ) {
        if netuid.is_root() || alpha == 0 {
            return;
        }
        BasketCapDeferredAlpha::<T>::mutate(hotkey, (coldkey, netuid), |deferred| {
            *deferred = deferred.saturating_add(alpha.into());
        });
        BasketCapDeferredAlphaTotal::<T>::mutate(hotkey, netuid, |total| {
            *total = total.saturating_add(alpha.into());
        });
    }

    fn clear_basket_cap_deferred_alpha(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) {
        if alpha.is_zero() {
            return;
        }
        BasketCapDeferredAlpha::<T>::mutate(hotkey, (coldkey, netuid), |deferred| {
            *deferred = deferred.saturating_sub(alpha);
            if deferred.is_zero() {
                BasketCapDeferredAlpha::<T>::remove(hotkey, (coldkey, netuid));
            }
        });
        BasketCapDeferredAlphaTotal::<T>::mutate(hotkey, netuid, |total| {
            *total = total.saturating_sub(alpha);
            if total.is_zero() {
                BasketCapDeferredAlphaTotal::<T>::remove(hotkey, netuid);
            }
        });
    }

    /// Sell this staker's allowance-capped reserved alpha that now fits the fund's
    /// remaining sell allowance. Pays root stake to `coldkey`. Returns `(tao_paid, rows)`.
    pub fn settle_basket_cap_deferred_alpha(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
    ) -> Result<(TaoBalance, u32), DispatchError> {
        let escrow = Self::get_beta_escrow_account_id();
        let pending: sp_std::vec::Vec<_> = BasketCapDeferredAlpha::<T>::iter_prefix(hotkey)
            .filter(|((ck, _), alpha)| ck == coldkey && !alpha.is_zero())
            .collect();
        let mut paid = TaoBalance::ZERO;
        let mut rows = 0u32;
        for ((_, netuid), deferred) in pending {
            let mut take = deferred.to_u64();
            take = Self::clamp_alpha_to_basket_sell_allowance(hotkey, netuid, take);
            if take == 0 {
                continue;
            }
            let take_alpha = AlphaBalance::from(take);
            Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey, &escrow, netuid, take_alpha,
            );
            Self::clear_basket_cap_deferred_alpha(hotkey, coldkey, netuid, take_alpha);
            let tao = Self::sell_basket_alpha_for_root_tao(netuid, take_alpha)?;
            Self::record_basket_extraction(hotkey, netuid, tao);
            SubnetRootSellTao::<T>::mutate(netuid, |total| {
                *total = total.saturating_add(tao);
            });
            if !tao.is_zero() {
                let tao_u64 = tao.to_u64();
                Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                    hotkey,
                    coldkey,
                    NetUid::ROOT,
                    tao_u64.into(),
                );
                Self::credit_root_reserves(tao);
                Self::touch_root_stake_age(coldkey, hotkey);
                if let Err(error) = Self::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                    hotkey, coldkey, tao_u64,
                ) {
                    return Err(error);
                }
                paid = paid.saturating_add(tao);
            }
            rows = rows.saturating_add(1);
        }
        Ok((paid, rows))
    }

    /// On subnet dissolution, pay every reserved residual on `netuid` to its coldkey
    /// without the sell-cap (teardown must not stall), then clear the reservations.
    pub fn release_basket_cap_deferred_on_dissolve(hotkey: &T::AccountId, netuid: NetUid) {
        if netuid.is_root() {
            return;
        }
        let escrow = Self::get_beta_escrow_account_id();
        let pending: sp_std::vec::Vec<_> = BasketCapDeferredAlpha::<T>::iter_prefix(hotkey)
            .filter(|((_, n), alpha)| *n == netuid && !alpha.is_zero())
            .collect();
        for ((coldkey, _), deferred) in pending {
            let take = deferred;
            Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(hotkey, &escrow, netuid, take);
            Self::clear_basket_cap_deferred_alpha(hotkey, &coldkey, netuid, take);
            match Self::sell_basket_alpha_for_root_tao(netuid, take) {
                Ok(tao) if !tao.is_zero() => {
                    let tao_u64 = tao.to_u64();
                    Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                        hotkey,
                        &coldkey,
                        NetUid::ROOT,
                        tao_u64.into(),
                    );
                    Self::credit_root_reserves(tao);
                    let _ = Self::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                        hotkey, &coldkey, tao_u64,
                    );
                }
                Ok(_) => {}
                Err(err)
                    if T::SwapInterface::classify_failure(&err)
                        == subtensor_swap_interface::SwapFailureKind::TerminalLiquidity =>
                {
                    Self::burn_subnet_alpha(netuid, take);
                }
                Err(err) => {
                    log::error!(
                        "dissolve deferred cap residual failed hot={hotkey:?} net={netuid:?}: {err:?}"
                    );
                    // Put the alpha back so the generic convert path can still see it.
                    Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                        hotkey, &escrow, netuid, take,
                    );
                    Self::reserve_basket_cap_deferred_alpha(
                        hotkey,
                        &coldkey,
                        netuid,
                        take.to_u64(),
                    );
                }
            }
        }
    }

    /// Cap `alpha` so a realizable sale fits the fund's remaining sell allowance.
    ///
    /// Prefers the swap quote ([`Self::try_realizable_tao_for_alpha`]). When the full amount
    /// exceeds the allowance, binary-searches the largest alpha whose quote is ≤ allowance
    /// so extraction cannot exceed the remaining budget.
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
        // Unlimited (cap inactive): no clamp.
        if allowance == TaoBalance::from(u64::MAX) {
            return alpha;
        }
        let budget = allowance.to_u64();
        match Self::try_realizable_tao_for_alpha(netuid, alpha) {
            Ok(Some(cost)) if cost <= budget => return alpha,
            Ok(None) => return 0, // unpriceable / zero spot
            Err(_) => return 0,
            Ok(Some(_)) => {} // cost > budget: search below
        }
        // Binary search the largest alpha whose realizable TAO fits the budget.
        let mut lo = 0u64;
        let mut hi = alpha;
        while lo + 1 < hi {
            let mid = lo.saturating_add(hi.saturating_sub(lo) / 2);
            match Self::try_realizable_tao_for_alpha(netuid, mid) {
                Ok(Some(cost)) if cost <= budget => lo = mid,
                _ => hi = mid,
            }
        }
        lo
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
        if allowance == TaoBalance::from(u64::MAX) {
            return Ok(());
        }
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
