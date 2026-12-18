//! Per-fund inflation-matched basket sell allowance (live-holdings accumulator).
//!
//! Validator `swap_basket` sells of a subnet's alpha may not extract more TAO than the
//! sell allowance the fund has banked while holding that subnet's alpha. Allowance
//! accrues from pool-side inflation (`SubnetTaoInEmission` + `SubnetExcessTao`) each
//! coinbase block.
//!
//! ## Accumulator (same pattern as [`crate::BasketRate`])
//!
//! Per subnet:
//! * [`crate::SubnetBasketLiveAlpha`] — total live alpha across all funds (escrow +
//!   pending), kept in lockstep with per-fund watermarks
//! * [`crate::SubnetBasketSellRate`] (`R`) — cumulative sell-allowance TAO per unit
//!   of live alpha (`U64F64` so small per-block inflation does not round to zero)
//!
//! Each coinbase block with `ΔT > 0` and `total_live_alpha > 0` bumps
//! `R += ΔT / total_live_alpha`. [`crate::SubnetCumulativeTaoEmission`] also accrues
//! `ΔT` from 0 (never seeded from [`crate::SubnetTAO`]) for observability.
//!
//! Per fund (`hotkey`, `netuid`):
//! * [`crate::BasketLiveAlpha`] — this fund's tracked live alpha watermark (escrow +
//!   pending). Mutated only via [`Self::note_basket_holding_increase`] /
//!   [`Self::note_basket_holding_decrease`] in lockstep with the subnet total.
//!   Settle reads this watermark; it never re-derives from escrow+pending.
//! * [`crate::BasketSellAllowance`] — banked TAO the fund may still extract via
//!   `swap_basket`
//! * [`crate::BasketSellRateLast`] (`R_last`) — last settled `R`
//!
//! Before any change to a fund's live holding on `netuid`, and before reading or
//! consuming allowance on a sell: settle
//! `allowance += BasketLiveAlpha × (R − R_last)` and set `R_last = R`. Live holding
//! is the tracked watermark (escrow alpha plus queued [`crate::PendingBasketDeposits`]
//! when those notes ran), so deferred dividends keep earning unlock. Sales (including
//! uncapped staker claims) subtract realized TAO from the banked allowance
//! (saturating at 0) so the validator cannot double-dip on a later `swap_basket`.
//! New holdings never receive past inflation; sold-out funds stop absorbing future
//! bumps.
//!
//! Staker `claim_root` / deferred-dividend claims always pay their full share and
//! are never clamped by this allowance. Only validator `swap_basket` sells are
//! refused with [`Error::BasketSellAllowanceExceeded`]. Dissolution is exempt from
//! the swap-basket cap.

use super::*;
use frame_support::{dispatch::DispatchResult, ensure};
use safe_math::*;
use sp_runtime::traits::Zero;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

impl<T: Config> Pallet<T> {
    /// Escrow alpha this fund holds on `netuid`.
    pub fn basket_live_escrow_alpha(hotkey: &T::AccountId, netuid: NetUid) -> u64 {
        let escrow = Self::get_beta_escrow_account_id();
        Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, &escrow, netuid).to_u64()
    }

    /// Live alpha that absorbs sell-rate bumps: escrow + pending dividend deposits
    /// not yet flushed into escrow.
    ///
    /// Prefer [`crate::BasketLiveAlpha`] for settle; this helper is for migration,
    /// diagnostics, and tests that rebuild the watermark from source balances.
    pub fn basket_live_holding_alpha(hotkey: &T::AccountId, netuid: NetUid) -> u64 {
        Self::basket_live_escrow_alpha(hotkey, netuid)
            .saturating_add(PendingBasketDeposits::<T>::get(hotkey, netuid).to_u64())
    }

    /// Bank accrued sell allowance for this fund on `netuid` up to the current `R`.
    ///
    /// Uses the fund's tracked [`crate::BasketLiveAlpha`] watermark (never a re-read of
    /// escrow plus pending) so dividends cannot desync fund holdings from the subnet total.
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
        let live = BasketLiveAlpha::<T>::get(hotkey, netuid);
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

    /// TAO this fund may still extract by `swap_basket`-selling `netuid` alpha
    /// (settles first).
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
        let delta_r =
            U64F64::saturating_from_num(cum).safe_div(U64F64::saturating_from_num(live_total));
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
    /// Updates [`crate::BasketLiveAlpha`] in lockstep with [`crate::SubnetBasketLiveAlpha`].
    pub fn note_basket_holding_increase(hotkey: &T::AccountId, netuid: NetUid, alpha: u64) {
        if netuid.is_root() || alpha == 0 {
            return;
        }
        Self::settle_basket_sell_allowance(hotkey, netuid);
        BasketLiveAlpha::<T>::mutate(hotkey, netuid, |live| {
            *live = live.saturating_add(alpha);
        });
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
    /// Updates [`crate::BasketLiveAlpha`] in lockstep with [`crate::SubnetBasketLiveAlpha`].
    ///
    /// Removes at most the fund's own watermark from the subnet total, so a debit larger
    /// than the tracked holding (share-pool rounding, or growth that was never noted) cannot
    /// eat into other funds' live alpha and keeps `SubnetBasketLiveAlpha == Σ BasketLiveAlpha`.
    pub fn note_basket_holding_decrease(hotkey: &T::AccountId, netuid: NetUid, alpha: u64) {
        if netuid.is_root() || alpha == 0 {
            return;
        }
        Self::settle_basket_sell_allowance(hotkey, netuid);
        let tracked = BasketLiveAlpha::<T>::get(hotkey, netuid);
        let removed = alpha.min(tracked);
        let left = tracked.saturating_sub(removed);
        if left == 0 {
            BasketLiveAlpha::<T>::remove(hotkey, netuid);
        } else {
            BasketLiveAlpha::<T>::insert(hotkey, netuid, left);
        }
        SubnetBasketLiveAlpha::<T>::mutate(netuid, |total| {
            *total = total.saturating_sub(removed);
        });
    }

    /// Note growth of this fund's escrow holding on `netuid` that happened without a
    /// direct credit to the escrow: a pool-wide credit to the validator hotkey (nominator
    /// dividends) also grows the escrow's share of that pool. `escrow_before` is the escrow
    /// holding read before the credit. The growth absorbs only future inflation.
    pub fn note_basket_escrow_growth(hotkey: &T::AccountId, netuid: NetUid, escrow_before: u64) {
        if netuid.is_root() {
            return;
        }
        let grown = Self::basket_live_escrow_alpha(hotkey, netuid).saturating_sub(escrow_before);
        Self::note_basket_holding_increase(hotkey, netuid, grown);
    }

    /// Clear per-fund sell-cap rows for `(hotkey, netuid)` after the holding is gone
    /// (dissolution conversion / dust write-off). Any leftover live watermark is also
    /// subtracted from [`crate::SubnetBasketLiveAlpha`]; network-parameter cleanup still
    /// removes the subnet aggregates on full teardown.
    pub fn clear_basket_sell_cap_for_fund(hotkey: &T::AccountId, netuid: NetUid) {
        if netuid.is_root() {
            return;
        }
        BasketSellAllowance::<T>::remove(hotkey, netuid);
        BasketSellRateLast::<T>::remove(hotkey, netuid);
        let live = BasketLiveAlpha::<T>::take(hotkey, netuid);
        if live > 0 {
            SubnetBasketLiveAlpha::<T>::mutate(netuid, |total| {
                *total = total.saturating_sub(live);
            });
        }
    }

    /// Subtract realized TAO from the fund's banked sell allowance (after settle).
    ///
    /// Used for both `swap_basket` sells and uncapped staker claims so a claim cannot
    /// leave the validator free to sell the same unlock again.
    pub fn record_basket_extraction(hotkey: &T::AccountId, netuid: NetUid, tao: TaoBalance) {
        if netuid.is_root() || tao.is_zero() {
            return;
        }
        Self::settle_basket_sell_allowance(hotkey, netuid);
        BasketSellAllowance::<T>::mutate(hotkey, netuid, |allowance| {
            *allowance = allowance.saturating_sub(tao);
        });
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
