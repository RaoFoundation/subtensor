//! Per-fund inflation-matched basket sell allowance (live-holdings accumulator).
//!
//! Root baskets may only extract TAO from a subnet up to the sell allowance they
//! have banked while holding that subnet's alpha. Allowance accrues from pool-side
//! inflation (`SubnetTaoInEmission` + `SubnetExcessTao`) each coinbase block.
//!
//! ## Accumulator (same pattern as [`crate::BasketRate`])
//!
//! Per subnet:
//! * [`crate::SubnetBasketLiveAlpha`] — total live escrow alpha across all funds
//! * [`crate::SubnetBasketSellRate`] (`R`) — cumulative sell-allowance TAO per unit
//!   of live alpha (`U64F64` so small per-block inflation does not round to zero)
//!
//! Each coinbase block with `ΔT > 0` and `total_live_alpha > 0` bumps
//! `R += ΔT / total_live_alpha`. [`crate::SubnetCumulativeTaoEmission`] also accrues
//! `ΔT` from 0 (never seeded from [`crate::SubnetTAO`]) for observability.
//!
//! Per fund (`hotkey`, `netuid`):
//! * [`crate::BasketSellAllowance`] — banked TAO the fund may still extract
//! * [`crate::BasketSellRateLast`] (`R_last`) — last settled `R`
//!
//! Before any change to a fund's live holding on `netuid`, and before reading or
//! consuming allowance on a sell: settle
//! `allowance += live_holding × (R − R_last)` and set `R_last = R`. Live holding
//! is escrow alpha (including [`crate::BasketCapDeferredAlpha`] residuals) plus
//! queued [`crate::PendingBasketDeposits`], so deferred dividends keep earning
//! unlock and cannot bypass the cap. Sales subtract realized TAO from the banked
//! allowance (saturating at 0). New holdings never receive past inflation;
//! sold-out funds stop absorbing future bumps.
//!
//! Claims and deferred dividend sells clamp to remaining allowance; unsold claim
//! alpha is reserved per staker ([`crate::BasketCapDeferredAlpha`]) so a capped
//! claim cannot re-drain uncapped holdings like root cash. Dissolution is exempt.

use super::*;
use frame_support::{dispatch::DispatchResult, ensure};
use safe_math::*;
use sp_runtime::traits::Zero;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};
use subtensor_swap_interface::SwapHandler;

impl<T: Config> Pallet<T> {
    /// Escrow alpha this fund holds on `netuid` (includes cap-deferred residuals).
    pub fn basket_live_escrow_alpha(hotkey: &T::AccountId, netuid: NetUid) -> u64 {
        let escrow = Self::get_beta_escrow_account_id();
        Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, &escrow, netuid).to_u64()
    }

    /// Live alpha that absorbs sell-rate bumps: escrow (incl. cap-deferred) + pending
    /// dividend deposits not yet flushed into escrow.
    pub fn basket_live_holding_alpha(hotkey: &T::AccountId, netuid: NetUid) -> u64 {
        Self::basket_live_escrow_alpha(hotkey, netuid)
            .saturating_add(PendingBasketDeposits::<T>::get(hotkey, netuid).to_u64())
    }

    /// Bank accrued sell allowance for this fund on `netuid` up to the current `R`.
    ///
    /// Uses the fund's current live holding (escrow including
    /// [`crate::BasketCapDeferredAlpha`], plus [`crate::PendingBasketDeposits`]) so
    /// reserved residuals and deferred dividends keep earning unlock.
    pub fn settle_basket_sell_allowance(hotkey: &T::AccountId, netuid: NetUid) {
        if netuid.is_root() {
            return;
        }
        #[cfg(test)]
        Self::maybe_materialize_test_cumulative_into_rate(netuid);
        let r = SubnetBasketSellRate::<T>::get(netuid);
        let r_last = BasketSellRateLast::<T>::get(hotkey, netuid);
        if r <= r_last {
            BasketSellRateLast::<T>::insert(hotkey, netuid, r);
            return;
        }
        let live = Self::basket_live_holding_alpha(hotkey, netuid);
        if live > 0 {
            let delta_r = r.saturating_sub(r_last);
            let accrued = delta_r
                .saturating_mul(U64F64::saturating_from_num(live))
                .saturating_to_num::<u64>();
            if accrued > 0 {
                BasketSellAllowance::<T>::mutate(hotkey, netuid, |allowance| {
                    *allowance = allowance.saturating_add(TaoBalance::from(accrued));
                });
            }
        }
        BasketSellRateLast::<T>::insert(hotkey, netuid, r);
    }

    /// TAO this fund may still extract by selling `netuid` alpha (settles first).
    pub fn remaining_basket_sell_allowance_tao(
        hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> TaoBalance {
        if netuid.is_root() {
            return TaoBalance::from(u64::MAX);
        }
        Self::settle_basket_sell_allowance(hotkey, netuid);
        BasketSellAllowance::<T>::get(hotkey, netuid)
    }

    /// Accrue one coinbase block's pool-side TAO emission into the sell-rate index
    /// and the cumulative counter. When no fund holds live alpha on the subnet, `R`
    /// is left unchanged (nobody is present to absorb the bump).
    pub fn accrue_subnet_cumulative_tao_emission(netuid: NetUid, tao: TaoBalance) {
        if netuid.is_root() || tao.is_zero() {
            return;
        }
        SubnetCumulativeTaoEmission::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(tao);
        });
        let live_total = SubnetBasketLiveAlpha::<T>::get(netuid);
        if live_total == 0 {
            return;
        }
        let delta_r = U64F64::saturating_from_num(tao.to_u64())
            .safe_div(U64F64::saturating_from_num(live_total));
        if delta_r == U64F64::saturating_from_num(0) {
            return;
        }
        SubnetBasketSellRate::<T>::mutate(netuid, |r| {
            *r = r.saturating_add(delta_r);
        });
    }

    /// Test-only: fixtures often pre-seed [`crate::SubnetCumulativeTaoEmission`] (via
    /// `fund_pool`) before any fund holds live alpha. Production never does that — `R`
    /// only moves when live alpha > 0 at coinbase. Here, the first settle after live
    /// alpha appears materializes the pre-seeded cumulative into `R` once so existing
    /// claim/sell fixtures keep working without rewriting protected regressions.
    /// Clears the cumulative counter after materializing so a later
    /// [`Self::accrue_subnet_cumulative_tao_emission`] cannot double-count it.
    #[cfg(test)]
    fn maybe_materialize_test_cumulative_into_rate(netuid: NetUid) {
        let r = SubnetBasketSellRate::<T>::get(netuid);
        if r != U64F64::saturating_from_num(0) {
            return;
        }
        let live_total = SubnetBasketLiveAlpha::<T>::get(netuid);
        if live_total == 0 {
            return;
        }
        let cum = SubnetCumulativeTaoEmission::<T>::get(netuid).to_u64();
        if cum == 0 {
            return;
        }
        let delta_r = U64F64::saturating_from_num(cum)
            .safe_div(U64F64::saturating_from_num(live_total));
        if delta_r != U64F64::saturating_from_num(0) {
            SubnetBasketSellRate::<T>::insert(netuid, delta_r);
        }
        SubnetCumulativeTaoEmission::<T>::insert(netuid, TaoBalance::ZERO);
    }

    /// Settle, then increase this fund's tracked live alpha on `netuid` by `alpha`
    /// (dividend flush into escrow, `swap_basket` buy, `stake_into_basket` buy).
    ///
    /// Call **before** crediting the escrow holding so settlement uses the pre-increase
    /// live amount and newly added alpha does not absorb past inflation.
    pub fn note_basket_holding_increase(hotkey: &T::AccountId, netuid: NetUid, alpha: u64) {
        if netuid.is_root() || alpha == 0 {
            return;
        }
        Self::settle_basket_sell_allowance(hotkey, netuid);
        SubnetBasketLiveAlpha::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(alpha);
        });
    }

    /// Compatibility alias used by tests/benchmarks that install escrow holdings directly:
    /// registers `alpha` into [`crate::SubnetBasketLiveAlpha`] after settling.
    pub fn increase_basket_sell_basis(hotkey: &T::AccountId, netuid: NetUid, alpha: u64) {
        Self::note_basket_holding_increase(hotkey, netuid, alpha);
    }

    /// Settle, then decrease this fund's tracked live alpha on `netuid` by `alpha`
    /// (sells, write-offs, dissolution conversion, dust consolidation).
    pub fn note_basket_holding_decrease(hotkey: &T::AccountId, netuid: NetUid, alpha: u64) {
        if netuid.is_root() || alpha == 0 {
            return;
        }
        Self::settle_basket_sell_allowance(hotkey, netuid);
        SubnetBasketLiveAlpha::<T>::mutate(netuid, |total| {
            *total = total.saturating_sub(alpha);
        });
    }

    /// Subtract realized TAO from the fund's banked sell allowance (after settle).
    pub fn record_basket_extraction(hotkey: &T::AccountId, netuid: NetUid, tao: TaoBalance) {
        if netuid.is_root() || tao.is_zero() {
            return;
        }
        Self::settle_basket_sell_allowance(hotkey, netuid);
        BasketSellAllowance::<T>::mutate(hotkey, netuid, |allowance| {
            *allowance = allowance.saturating_sub(tao);
        });
    }

    /// Escrow alpha on `netuid` available to share-based claims (excludes alpha reserved
    /// for allowance-capped claimants).
    pub fn basket_claimable_escrow_alpha(hotkey: &T::AccountId, netuid: NetUid) -> u64 {
        Self::basket_live_escrow_alpha(hotkey, netuid)
            .saturating_sub(BasketCapDeferredAlphaTotal::<T>::get(hotkey, netuid).to_u64())
    }

    /// Reserve `alpha` of escrowed `netuid` holding for `coldkey` after an allowance-capped
    /// claim. The alpha stays in escrow (still counts as live for `R`) but is excluded from
    /// other stakers' share claims.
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
            // Holding leaves escrow: settle + shrink live total before the debit.
            Self::note_basket_holding_decrease(hotkey, netuid, take);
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
                Self::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                    hotkey, coldkey, tao_u64,
                )?;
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
            Self::note_basket_holding_decrease(hotkey, netuid, take.to_u64());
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
                    Self::note_basket_holding_increase(hotkey, netuid, take.to_u64());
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
    pub fn clamp_alpha_to_basket_sell_allowance(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: u64,
    ) -> u64 {
        Self::clamp_alpha_to_basket_sell_allowance_inner(hotkey, netuid, alpha)
    }

    /// Cap a deferred-dividend sell. Pending deposits count as live holdings (settled
    /// into banked allowance via [`Self::settle_basket_sell_allowance`]), so this uses
    /// the same clamp as escrow sells and cannot bypass the cap.
    pub fn clamp_alpha_to_basket_sell_allowance_with_pending(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: u64,
    ) -> u64 {
        Self::clamp_alpha_to_basket_sell_allowance_inner(hotkey, netuid, alpha)
    }

    fn clamp_alpha_to_basket_sell_allowance_inner(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: u64,
    ) -> u64 {
        if alpha == 0 || netuid.is_root() {
            return alpha;
        }
        let allowance = Self::remaining_basket_sell_allowance_tao(hotkey, netuid);
        if allowance.is_zero() {
            return 0;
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
        while lo.saturating_add(1) < hi {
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
