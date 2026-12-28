//! Per-block pool liquidity tax (Jacob, 2026-12-16).
//!
//! Each block, every non-root subnet loses the same fraction of both
//! [`crate::SubnetTAO`] and [`crate::SubnetAlphaIn`], so the pool price does not
//! change. The fraction compounds to [`crate::PoolLiquidityTaxBps`] per year
//! (default 0 = off; root sets it via `AdminUtils::sudo_set_pool_liquidity_tax_bps`,
//! max [`MAX_POOL_LIQUIDITY_TAX_BPS`] = 5_000). TAO is destroyed via
//! [`Pallet::recycle_or_burn_tao`] (Balances issuance always falls;
//! [`crate::TotalIssuance`] only under recycle mode) and leaves
//! [`crate::TotalStake`]; alpha leaves issuance via [`Pallet::recycle_subnet_alpha`].
//! Nothing is paid to anyone. Reserves never fall below [`POOL_LIQUIDITY_TAX_FLOOR`]
//! (the production swap minimum).
//!
//! [`crate::PoolLiquidityTaxExemption`] (default 0) leaves the first part of every pool
//! untaxed and spreads the same total burn over the TAO above it. Losing depth costs a
//! shallow pool more than a deep one: the price impact of a trade of size `q` grows
//! like `q / tao`, so burning one TAO adds about `q / tao^2` to it. A pool pays
//! `m * (1 - exemption / tao)` a year, where `m` is the rate that keeps the network total
//! equal to the flat tax. The effective rate rises smoothly with depth, with no step at
//! the exemption, and price stays unchanged in every pool.
//!
//! Rounding: the per-block fraction is computed from
//! `f = 1 - (1 - r)^(1/BLOCKS_PER_YEAR)` in Q64 and rounded **up** by one ULP so
//! the year is not short of the target. Per-reserve burns round **down**, then
//! the larger side is scaled down so `burn_tao * alpha == burn_alpha * tao`,
//! which keeps the spot price unchanged.

use frame_support::{
    dispatch::DispatchResult,
    ensure,
    traits::{
        fungible::Inspect,
        tokens::{Fortitude, Preservation},
    },
    weights::Weight,
};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::*;
use crate::staking::lending::BLOCKS_PER_YEAR;

/// Default annual tax: 0 (off). Root enables it with `sudo_set_pool_liquidity_tax_bps`.
pub const DEFAULT_POOL_LIQUIDITY_TAX_BPS: u16 = 0;

/// Maximum annual tax: 50% (5_000 bps). Cap stays below 10_000 so the Q64 rate
/// never hits the `r_q64 >= one` full-drain branch (Jacob 2026-12-16).
pub const MAX_POOL_LIQUIDITY_TAX_BPS: u16 = 5_000;

/// Reserve floor matching production `SwapMinimumReserve` (1e6 rao).
pub const POOL_LIQUIDITY_TAX_FLOOR: u64 = 1_000_000;

impl<T: Config> Pallet<T> {
    /// Annual tax in bps (default [`DEFAULT_POOL_LIQUIDITY_TAX_BPS`]).
    pub fn get_pool_liquidity_tax_bps() -> u16 {
        PoolLiquidityTaxBps::<T>::get()
    }

    /// Sets the annual tax in bps. `bps > `[`MAX_POOL_LIQUIDITY_TAX_BPS`] is refused.
    pub fn set_pool_liquidity_tax_bps(bps: u16) -> DispatchResult {
        ensure!(
            bps <= MAX_POOL_LIQUIDITY_TAX_BPS,
            Error::<T>::InvalidPoolLiquidityTaxBps
        );
        PoolLiquidityTaxBps::<T>::put(bps);
        Self::deposit_event(Event::PoolLiquidityTaxBpsSet { bps });
        Ok(())
    }

    /// Per-block burn fraction for an annual rate of `bps` / 10_000 in Q64:
    /// `f = 1 - (1 - r)^(1/BLOCKS_PER_YEAR)`, rounded up by one ULP.
    pub fn pool_liquidity_tax_fraction_q64(bps: u16) -> u128 {
        if bps == 0 {
            return 0;
        }
        let bps = u128::from(bps.min(MAX_POOL_LIQUIDITY_TAX_BPS));
        let one = 1u128.wrapping_shl(64);
        let r_q64 = bps.wrapping_shl(64).checked_div(10_000u128).unwrap_or(0);
        if r_q64 >= one {
            return one;
        }
        let ln_keep = ln_one_minus_q64(r_q64);
        let ln_per = div_q64_toward_neg(ln_keep, BLOCKS_PER_YEAR);
        neg_expm1_q64(ln_per).saturating_add(1)
    }

    /// Applies the tax to every non-root subnet. Returns the weight used.
    pub fn apply_pool_liquidity_tax() -> Weight {
        let bps = Self::get_pool_liquidity_tax_bps();
        let mut weight = T::DbWeight::get().reads(1);
        if bps == 0 {
            return weight;
        }
        let f_q64 = Self::pool_liquidity_tax_fraction_q64(bps);
        if f_q64 == 0 {
            return weight;
        }
        let floor = POOL_LIQUIDITY_TAX_FLOOR;
        let current_block = Self::get_current_block_as_u64();
        let netuids = Self::get_all_subnet_netuids();
        // The netuid list and the exemption.
        weight.saturating_accrue(T::DbWeight::get().reads(2));
        let exemption = PoolLiquidityTaxExemption::<T>::get();
        let marginal_q64 = if exemption == 0 {
            f_q64
        } else {
            weight.saturating_accrue(T::DbWeight::get().reads(netuids.len() as u64));
            marginal_fraction_q64(
                f_q64,
                Self::pool_liquidity_tax_fraction_q64(MAX_POOL_LIQUIDITY_TAX_BPS),
                exemption,
                netuids
                    .iter()
                    .filter(|netuid| !netuid.is_root())
                    .map(|&netuid| SubnetTAO::<T>::get(netuid).to_u64()),
            )
        };
        for netuid in netuids {
            // SubnetTAO + SubnetAlphaIn reads happen inside; count the mechanism/root skip
            // cheaply here.
            weight.saturating_accrue(T::DbWeight::get().reads(1));
            if netuid.is_root() {
                continue;
            }
            if let Some((tao, alpha)) =
                Self::tax_subnet_pool(netuid, marginal_q64, exemption, floor)
            {
                // Account + reserves + issuance/stake + alpha-out/asset + pending accumulator.
                weight.saturating_accrue(T::DbWeight::get().reads_writes(7, 7));
                PendingPoolLiquidityTax::<T>::mutate(netuid, |slot| match slot {
                    Some((_, acc_tao, acc_alpha)) => {
                        *acc_tao = acc_tao.saturating_add(tao);
                        *acc_alpha = acc_alpha.saturating_add(alpha);
                    }
                    None => {
                        *slot = Some((current_block, tao, alpha));
                    }
                });
            } else {
                weight.saturating_accrue(T::DbWeight::get().reads(2));
            }
        }
        weight
    }

    /// Emits a single summary `PoolLiquidityTaxed` event for `netuid` covering
    /// `start_block..=end_block` and clears its pending accumulator, if non-zero.
    pub(crate) fn flush_pending_pool_liquidity_tax(netuid: NetUid, end_block: u64) {
        if let Some((start_block, tao_burned, alpha_burned)) =
            PendingPoolLiquidityTax::<T>::take(netuid)
            && (!tao_burned.is_zero() || !alpha_burned.is_zero())
        {
            Self::deposit_event(Event::PoolLiquidityTaxed {
                netuid,
                start_block,
                end_block,
                tao_burned,
                alpha_burned,
            });
        }
    }

    /// Burns a matched fraction of the reserves of `netuid`: `marginal_q64` of the TAO above
    /// `exemption`, and the same share of the alpha. Returns amounts burned.
    fn tax_subnet_pool(
        netuid: NetUid,
        marginal_q64: u128,
        exemption: u64,
        floor: u64,
    ) -> Option<(TaoBalance, AlphaBalance)> {
        let tao = SubnetTAO::<T>::get(netuid).to_u64();
        let alpha = SubnetAlphaIn::<T>::get(netuid).to_u64();
        if tao <= floor || alpha <= floor {
            return None;
        }
        let f_q64 = effective_fraction_q64(marginal_q64, tao, exemption);
        let (mut burn_tao, mut burn_alpha) = matched_burns(tao, alpha, f_q64, floor);
        if burn_tao == 0 || burn_alpha == 0 {
            return None;
        }
        let account = Self::get_subnet_account_id(netuid)?;
        let max_preserving = <T as Config>::Currency::reducible_balance(
            &account,
            Preservation::Preserve,
            Fortitude::Polite,
        )
        .to_u64();
        if burn_tao > max_preserving {
            burn_tao = max_preserving;
            burn_alpha = match_alpha_to_tao(tao, alpha, burn_tao).min(alpha.saturating_sub(floor));
        }
        if burn_tao == 0 || burn_alpha == 0 {
            return None;
        }
        let tao_bal = TaoBalance::from(burn_tao);
        let alpha_bal = AlphaBalance::from(burn_alpha);

        Self::recycle_or_burn_tao(&account, tao_bal).ok()?;
        Self::decrease_provided_tao_reserve(netuid, tao_bal);
        TotalStake::<T>::mutate(|total| *total = total.saturating_sub(tao_bal));

        Self::decrease_provided_alpha_reserve(netuid, alpha_bal);
        SubnetAlphaOut::<T>::mutate(netuid, |total| {
            *total = total.saturating_add(alpha_bal);
        });
        Self::recycle_subnet_alpha(netuid, alpha_bal);

        Some((tao_bal, alpha_bal))
    }
}

/// Per-block fraction of the TAO above `exemption` that burns as much in total as `f_q64`
/// of every reserve: `f * sum(tao) / sum(tao - exemption)`.
///
/// At most `max_q64`. When so few pools exceed the exemption that this limit binds, less than the flat total is burned. Zero when no pool
/// exceeds it.
pub(crate) fn marginal_fraction_q64(
    f_q64: u128,
    max_q64: u128,
    exemption: u64,
    reserves: impl Iterator<Item = u64>,
) -> u128 {
    let (total, taxable) = reserves.fold((0u128, 0u128), |(total, taxable), tao| {
        (
            total.saturating_add(u128::from(tao)),
            taxable.saturating_add(u128::from(tao.saturating_sub(exemption))),
        )
    });
    U256::from(f_q64)
        .saturating_mul(U256::from(total))
        .checked_div(U256::from(taxable))
        .unwrap_or_default()
        .min(U256::from(max_q64))
        .low_u128()
}

/// Fraction of the whole reserve that equals `marginal_q64` of the part above `exemption`.
pub(crate) fn effective_fraction_q64(marginal_q64: u128, tao: u64, exemption: u64) -> u128 {
    if exemption == 0 {
        return marginal_q64;
    }
    U256::from(marginal_q64)
        .saturating_mul(U256::from(tao.saturating_sub(exemption)))
        .checked_div(U256::from(tao))
        .unwrap_or_default()
        .low_u128()
}

/// Burns of `tao` and `alpha` at fraction `f_q64`, each leaving at least `floor`,
/// scaled so `burn_tao * alpha == burn_alpha * tao`.
pub(crate) fn matched_burns(tao: u64, alpha: u64, f_q64: u128, floor: u64) -> (u64, u64) {
    let max_tao = tao.saturating_sub(floor);
    let max_alpha = alpha.saturating_sub(floor);
    let want_tao = mul_q64_floor(tao, f_q64).min(max_tao);
    let want_alpha = mul_q64_floor(alpha, f_q64).min(max_alpha);
    if want_tao == 0 || want_alpha == 0 {
        return (0, 0);
    }
    let t = U256::from(tao);
    let a = U256::from(alpha);
    let bt = U256::from(want_tao);
    let ba = U256::from(want_alpha);
    if bt.saturating_mul(a) <= ba.saturating_mul(t) {
        let matched_alpha = match_alpha_to_tao(tao, alpha, want_tao).min(max_alpha);
        (want_tao, matched_alpha)
    } else {
        let matched_tao = match_tao_to_alpha(tao, alpha, want_alpha).min(max_tao);
        (matched_tao, want_alpha)
    }
}

pub(crate) fn match_alpha_to_tao(tao: u64, alpha: u64, burn_tao: u64) -> u64 {
    if tao == 0 {
        return 0;
    }
    let num = U256::from(alpha).saturating_mul(U256::from(burn_tao));
    num.checked_div(U256::from(tao))
        .unwrap_or(U256::zero())
        .low_u128()
        .min(u128::from(u64::MAX)) as u64
}

fn match_tao_to_alpha(tao: u64, alpha: u64, burn_alpha: u64) -> u64 {
    if alpha == 0 {
        return 0;
    }
    let num = U256::from(tao).saturating_mul(U256::from(burn_alpha));
    num.checked_div(U256::from(alpha))
        .unwrap_or(U256::zero())
        .low_u128()
        .min(u128::from(u64::MAX)) as u64
}

fn mul_q64_floor(amount: u64, f_q64: u128) -> u64 {
    let product = U256::from(amount).saturating_mul(U256::from(f_q64));
    shr64(product).low_u128().min(u128::from(u64::MAX)) as u64
}

/// Logical right-shift by 64 on `U256` (clippy forbids `>>` on the call site).
#[inline]
#[allow(clippy::arithmetic_side_effects)]
fn shr64(x: U256) -> U256 {
    x >> 64
}

fn ln_one_minus_q64(r_q64: u128) -> i128 {
    if r_q64 == 0 {
        return 0;
    }
    let one = 1u128.wrapping_shl(64);
    if r_q64 >= one {
        return i128::MIN.saturating_div(2);
    }
    let mut term = r_q64;
    let mut sum = 0u128;
    for k in 1u128..=24 {
        sum = sum.saturating_add(term.checked_div(k).unwrap_or(0));
        term = shr64(U256::from(term).saturating_mul(U256::from(r_q64))).low_u128();
        if term == 0 {
            break;
        }
    }
    0i128.saturating_sub(i128::try_from(sum).unwrap_or(i128::MAX))
}

fn div_q64_toward_neg(x: i128, n: u128) -> i128 {
    if n == 0 {
        return x;
    }
    let n = i128::try_from(n).unwrap_or(i128::MAX);
    let q = x.checked_div(n).unwrap_or(0);
    let rem = x.checked_rem(n).unwrap_or(0);
    if rem != 0 && x < 0 {
        q.saturating_sub(1)
    } else {
        q
    }
}

fn neg_expm1_q64(x: i128) -> u128 {
    if x >= 0 {
        return 0;
    }
    let one_q = 1i128.wrapping_shl(64);
    let mut term = one_q;
    let mut sum = term;
    for k in 1i128..=24 {
        let denom = one_q.saturating_mul(k);
        term = term.saturating_mul(x).checked_div(denom).unwrap_or(0);
        sum = sum.saturating_add(term);
        if term == 0 {
            break;
        }
    }
    u128::try_from(one_q.saturating_sub(sum).max(0)).unwrap_or(0)
}
