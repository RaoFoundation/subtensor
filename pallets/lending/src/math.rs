//! The numeric core: named rounding helpers, the cover of a short and of a long, the caps, the
//! interest rate, the sums that interest accrues on, and the charge grid. Every function is
//! pure and total; every amount is in rao.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_core::{U256, U512};
use sp_runtime::{Rounding, helpers_128bit::multiply_by_rational_with_rounding};
use substrate_fixed::types::U64F64;
use subtensor_macros::freeze_struct;

/// A price: rao TAO per rao alpha.
pub type Price = U64F64;

/// One TAO (or one alpha) in rao.
pub const RAO: u64 = 1_000_000_000;

/// Basis-point denominator.
pub const BPS: u128 = 10_000;

/// One in `U64F64` bits.
pub const Q64: u128 = 1 << 64;

/// The alpha supply cap: 21,000,000 alpha.
pub const ALPHA_SUPPLY_CAP: u64 = 21_000_000 * RAO;

/// Blocks per year at 12 s.
pub const BLOCKS_PER_YEAR: u128 = pallet_subtensor::staking::lending::BLOCKS_PER_YEAR;

/// Denominator of the accrual. The debt sums count bps times a price in 64.64 bits, one term
/// per block, so one rao of interest is `2^64 * 10,000 * blocks per year` of `q * sum`.
pub const ACCRUAL_DEN: u128 = Q64 * BPS * BLOCKS_PER_YEAR;

/// Denominator of the accrual of a long. The rate sums count bps, one term per block, so one
/// rao of interest is `10,000 * blocks per year` of `L * sum`.
pub const RATE_DEN: u128 = BPS * BLOCKS_PER_YEAR;

/// `floor(a * b / c)` with a 256-bit product; `None` if `c == 0` or the result exceeds `u128`.
#[must_use]
pub fn mul_div_floor(a: u128, b: u128, c: u128) -> Option<u128> {
    multiply_by_rational_with_rounding(a, b, c, Rounding::Down)
}

/// `ceil(a * b / c)` with a 256-bit product; `None` if `c == 0` or the result exceeds `u128`.
#[must_use]
pub fn mul_div_ceil(a: u128, b: u128, c: u128) -> Option<u128> {
    multiply_by_rational_with_rounding(a, b, c, Rounding::Up)
}

/// Narrows an amount to rao in `u64`; an overflowed (`None`) or oversized amount saturates.
#[must_use]
pub fn saturate_u64(amount: Option<u128>) -> u64 {
    amount.map_or(u64::MAX, |value| u64::try_from(value).unwrap_or(u64::MAX))
}

/// The value of `q` alpha at `price`: `floor(q * price)`, saturating at `u64::MAX`. This is the
/// debt value of a short at the spot price, the notional its minimum size reads, and what it
/// owes at the deregistration price.
#[must_use]
pub fn value_floor(q: u64, price: Price) -> u64 {
    saturate_u64(mul_div_floor(u128::from(q), price.to_bits(), Q64))
}

/// The cover of a short: `ceil(max(P, floor(q * spot)) * cover_bps / 10,000)`, with `spot` the
/// pool price read before the short's own sale. The position is covered at its open when
/// `C + P >= cover`. It reads the position alone.
///
/// `None` is a cover that does not fit `u64`: no holdings reach it.
#[must_use]
pub fn short_cover(q: u64, proceeds: u64, spot: Price, cover_bps: u32) -> Option<u64> {
    let value = u128::from(value_floor(q, spot).max(proceeds));
    u64::try_from(mul_div_ceil(value, u128::from(cover_bps), BPS)?).ok()
}

/// The alpha count the dump cover of a long asks for:
/// `ceil(X * (1 - (1 - l)^(1 / w_alpha)) * bps / 10,000)` with `l = L / T`.
///
/// `supply` is `X`, the alpha that can ever reach the pool. `pool_tao` is `T`, the pool TAO
/// before the lift, and `lifted_tao` is `L`. `shrink` is `(1 - l)^(w_tao / w_alpha)`, from
/// the pool's own weights, so `(1 - l) * shrink = (1 - l)^(1 / w_alpha)`: on an even pool
/// `shrink = 1 - l` and the factor is `2l - l^2`.
///
/// This is the alpha that makes the pool whole when the lifted TAO never comes back: the
/// pool's invariant `T^w_tao * R^w_alpha` falls by the factor `1 - l` at the lift, and adding
/// this much alpha to a pool that holds `X` of it brings the invariant back. A pool with less
/// alpha in it needs less.
///
/// The factor is rounded up, in the pool's favour. `None` if the lift is not less than the
/// pool, or the amount does not fit `u64`.
#[must_use]
pub fn dump_cover_alpha(
    supply: u128,
    pool_tao: u64,
    lifted_tao: u64,
    shrink: Price,
    bps: u32,
) -> Option<u64> {
    let left = pool_tao.checked_sub(lifted_tao).filter(|left| *left > 0)?;
    // `(1 - l)^(1 / w_alpha)` in 64 fractional bits, rounded down. One unit off `shrink`
    // covers the last bit of the pool's own power function.
    let shrink_bits = shrink.to_bits().min(Q64).saturating_sub(1);
    let kept = mul_div_floor(u128::from(left), shrink_bits, u128::from(pool_tao))?;
    let factor = Q64.saturating_sub(kept);
    let cover = mul_div_wide(
        U256::from(supply).saturating_mul(U256::from(bps)),
        U256::from(factor),
        U256::from(Q64).saturating_mul(U256::from(BPS)),
    )
    .saturating_add(U256::one());
    u64::try_from(cover).ok()
}

/// The most interest a long with `lifted_tao` can owe over `blocks` blocks: every block at
/// `cap_bps`. Rounded up; `None` if it does not fit `u64`.
#[must_use]
pub fn interest_at_cap(lifted_tao: u64, cap_bps: u32, blocks: u32) -> Option<u64> {
    let rate = u128::from(cap_bps).checked_mul(u128::from(blocks))?;
    u64::try_from(mul_div_ceil(u128::from(lifted_tao), rate, RATE_DEN)?).ok()
}

/// A supply of alpha grown by the most the shorts can mint on top of it: `supply / shrink`,
/// rounded up, with `shrink = (1 / (1 + s))^(w_tao / w_alpha)` and `s` the short open-interest
/// cap as a share. `None` if `shrink` is zero or the result does not fit `u128`.
#[must_use]
pub fn with_short_mints(supply: u128, shrink: Price) -> Option<u128> {
    mul_div_ceil(supply, Q64, shrink.to_bits().min(Q64).saturating_sub(1))
}

/// The share of `pot` that `alpha` gets when the pot is split over `total_alpha` by alpha:
/// `floor(pot * alpha / total_alpha)`. Zero for a split over no alpha.
#[must_use]
pub fn pro_rata_floor(pot: u64, alpha: u64, total_alpha: u128) -> u64 {
    saturate_u64(mul_div_floor(u128::from(pot), u128::from(alpha), total_alpha).or(Some(0)))
        .min(pot)
}

/// The TAO one alpha gets when `pot` is split over `total_alpha`, as a price. Zero for a
/// split over no alpha.
#[must_use]
pub fn pot_price(pot: u64, total_alpha: u128) -> Price {
    Price::from_bits(
        u128::from(pot)
            .saturating_mul(Q64)
            .checked_div(total_alpha)
            .unwrap_or(0),
    )
}

/// The alpha a lift of `lifted_tao` takes with it out of a pool of `pool_tao` and
/// `pool_alpha`: `floor(L * R / T)`, the pool's own ratio, so the price does not move.
/// `None` for a pool with no TAO.
#[must_use]
pub fn lifted_alpha(lifted_tao: u64, pool_tao: u64, pool_alpha: u64) -> Option<u64> {
    u64::try_from(mul_div_floor(
        u128::from(lifted_tao),
        u128::from(pool_alpha),
        u128::from(pool_tao),
    )?)
    .ok()
}

/// Whether `total` is within `bps` of `of`: `total * 10,000 <= bps * of`. The open-interest
/// cap of the shorts and the lift cap of the longs, exact in integers.
#[must_use]
pub fn within_share(total: u128, of: u64, bps: u32) -> bool {
    total.saturating_mul(BPS) <= u128::from(bps).saturating_mul(u128::from(of))
}

/// The base rate of a subnet whose stakers earn `yield_bps` a year:
/// `min(max(apr, y + m), cap)`.
#[must_use]
pub fn base_rate_bps(apr_bps: u32, yield_margin_bps: u32, cap_bps: u32, yield_bps: u32) -> u32 {
    apr_bps
        .max(yield_bps.saturating_add(yield_margin_bps))
        .min(cap_bps)
}

/// The yearly rate in bps of a position with debt `num = floor(q * spot)` over holdings
/// `den = C + P`: `min(cap, base * max(1, num / den))`, with the product floored.
///
/// A position whose holdings cover its debt (`num <= den`) pays the base rate, so no debt
/// (also with no holdings) pays the base rate. Debt against no holdings pays the cap. With
/// `base <= cap` the result is in `base..=cap`.
#[must_use]
pub fn rate_bps(base_bps: u32, cap_bps: u32, num: u128, den: u128) -> u32 {
    let base = u128::from(base_bps);
    let cap = u128::from(cap_bps);
    let rate = if num <= den {
        base
    } else {
        // `den == 0` or a product above `u128`: both above every cap.
        mul_div_floor(base, num, den).unwrap_or(cap)
    };
    u32::try_from(rate.max(base).min(cap)).unwrap_or(cap_bps)
}

/// The debt sums of a subnet: three running sums with one term per block, from which the
/// interest of any short over any span of blocks follows without work per block per short.
///
/// For block `b` with pool spot price `spot_b`, base rate `base_b` and rate cap `cap_b`:
///
/// - `base` adds `base_b * spot_b`;
/// - `stretched` adds `base_b * spot_b^2`;
/// - `capped` adds `cap_b * spot_b`.
///
/// Rates are in bps. `spot_b` is in 64.64 bits in `base` and `capped`, and its square is in
/// 128.128 bits in `stretched`. The sums saturate; they do not wrap.
#[freeze_struct("d44d012b36da12b0")]
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Default,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct DebtSums {
    /// Sum of `base_b * spot_b`: what one alpha of debt owes at the base rate.
    pub base: U256,
    /// Sum of `base_b * spot_b^2`: with `q / (C + P)`, what one alpha of debt owes at the
    /// rate `base * u` of a position whose debt is worth more than its holdings.
    pub stretched: U256,
    /// Sum of `cap_b * spot_b`: what one alpha of debt owes at the rate cap.
    pub capped: U256,
}

impl DebtSums {
    /// Adds `blocks` blocks at the spot price `spot`, the base rate `base_bps` and the rate
    /// cap `cap_bps`.
    pub fn step(&mut self, spot: Price, base_bps: u32, cap_bps: u32, blocks: u64) {
        let price = U256::from(spot.to_bits());
        let blocks = U256::from(blocks);
        let base = U256::from(base_bps).saturating_mul(blocks);
        let cap = U256::from(cap_bps).saturating_mul(blocks);
        self.base = self.base.saturating_add(base.saturating_mul(price));
        self.stretched = self
            .stretched
            .saturating_add(base.saturating_mul(price.saturating_mul(price)));
        self.capped = self.capped.saturating_add(cap.saturating_mul(price));
    }

    /// The sums added since `earlier`: the window between two accruals.
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Self {
        Self {
            base: self.base.saturating_sub(earlier.base),
            stretched: self.stretched.saturating_sub(earlier.stretched),
            capped: self.capped.saturating_sub(earlier.capped),
        }
    }

    /// Whether every sum is at least the same sum of `earlier`.
    #[must_use]
    pub fn covers(&self, earlier: &Self) -> bool {
        self.base >= earlier.base
            && self.stretched >= earlier.stretched
            && self.capped >= earlier.capped
    }
}

/// The rate sums of a subnet: two running sums with one term per block, from which the
/// interest of any long over any span of blocks follows without work per block per long.
///
/// For block `b` with base rate `base_b` and rate cap `cap_b`, in bps:
///
/// - `base` adds `base_b`;
/// - `cap` adds `cap_b`.
///
/// A long owes interest on its lifted TAO, a fixed amount, so its sums carry no price. The
/// sums saturate; they do not wrap.
#[freeze_struct("45bf70710596659f")]
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Default,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct RateSums {
    /// Sum of `base_b`: what one rao of lifted TAO owes at the base rate.
    pub base: u128,
    /// Sum of `cap_b`: what one rao of lifted TAO owes at the rate cap.
    pub cap: u128,
}

impl RateSums {
    /// Adds `blocks` blocks at the base rate `base_bps` and the rate cap `cap_bps`.
    pub fn step(&mut self, base_bps: u32, cap_bps: u32, blocks: u64) {
        let blocks = u128::from(blocks);
        self.base = self
            .base
            .saturating_add(u128::from(base_bps).saturating_mul(blocks));
        self.cap = self
            .cap
            .saturating_add(u128::from(cap_bps).saturating_mul(blocks));
    }

    /// The sums added since `earlier`: the window between two accruals.
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Self {
        Self {
            base: self.base.saturating_sub(earlier.base),
            cap: self.cap.saturating_sub(earlier.cap),
        }
    }

    /// Whether both sums are at least the same sum of `earlier`.
    #[must_use]
    pub fn covers(&self, earlier: &Self) -> bool {
        self.base >= earlier.base && self.cap >= earlier.cap
    }
}

/// `floor(a * b / d)` with a 512-bit product, saturating at `U256::MAX`; a zero `d` gives
/// `U256::MAX`.
#[must_use]
pub fn mul_div_wide(a: U256, b: U256, d: U256) -> U256 {
    if d.is_zero() {
        return U256::MAX;
    }
    let quotient = a.full_mul(b).checked_div(U512::from(d)).unwrap_or_default();
    U256::try_from(quotient).unwrap_or(U256::MAX)
}

/// Interest accrued over a window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Accrued {
    /// Whole rao owed, rounded down (saturating at `u64::MAX`).
    pub owed: u64,
    /// Fraction of a rao carried to the next accrual, in units of `1 / ACCRUAL_DEN`.
    pub remainder: u128,
}

/// The interest a short of `q` alpha with holdings `C + P` owes over `window`, the debt sums
/// added between two of its accruals. Its holdings do not change inside a window.
///
/// Per block the short owes `q * spot_b * rate_b / (10,000 * blocks per year)` with
/// `rate_b = min(cap_b, base_b * max(1, u_b))` and `u_b = q * spot_b / (C + P)`. Summed over
/// the window, the three branches of the rate are:
///
/// - at the base rate: `q * window.base`;
/// - at `base * u`: `q * q * window.stretched / (C + P)`;
/// - at the cap: `q * window.capped`.
///
/// The short owes `min(at the cap, max(at the base rate, at base * u))`. This is the sum of
/// the per-block amounts, to the rao, when the short is in one branch for the whole window:
/// in particular whenever its debt value stays at or below its holdings (`u <= 1`), which is
/// every block in which spot is at most `(C + P) / q`. A window that mixes branches is
/// charged on its averages: the debt value and the base rate of every block still count in
/// full, and the `max(1, u)` step and the cap are applied to the window as a whole, not
/// block by block. The result is never below the base-rate amount and never above the cap
/// amount of the window.
///
/// `remainder` is the value the previous accrual returned (below `ACCRUAL_DEN`), so a span
/// accrued in pieces in one branch gives the same total as the span accrued at once.
#[must_use]
pub fn accrue(q: u64, holdings: u128, window: &DebtSums, remainder: u128) -> Accrued {
    let q = U256::from(q);
    let at_base = q.saturating_mul(window.base);
    let at_cap = q.saturating_mul(window.capped);
    // Debt against no holdings pays the cap. `stretched` is in 128.128 bits: the divisor
    // brings it to the 64.64 bits of the other two.
    let stretched = if holdings == 0 {
        at_cap
    } else {
        mul_div_wide(
            q.saturating_mul(q),
            window.stretched,
            U256::from(holdings).saturating_mul(U256::from(Q64)),
        )
    };
    let total = at_base
        .max(stretched)
        .min(at_cap)
        .saturating_add(U256::from(remainder));
    let den = U256::from(ACCRUAL_DEN);
    let owed = total.checked_div(den).unwrap_or_default();
    let rest = total.checked_rem(den).unwrap_or_default();
    Accrued {
        owed: u64::try_from(owed).unwrap_or(u64::MAX),
        remainder: rest.low_u128(),
    }
}

/// The interest a short of `q` alpha owes over `window` at the rate cap in every block:
/// `q * window.capped`, the cap branch of [`accrue`]. This is the accrual of a short that
/// is past its maximum duration and could not be closed in full.
///
/// `remainder` is the value the previous accrual returned (below `ACCRUAL_DEN`).
#[must_use]
pub fn accrue_at_cap(q: u64, window: &DebtSums, remainder: u128) -> Accrued {
    let total = U256::from(q)
        .saturating_mul(window.capped)
        .saturating_add(U256::from(remainder));
    let den = U256::from(ACCRUAL_DEN);
    let owed = total.checked_div(den).unwrap_or_default();
    let rest = total.checked_rem(den).unwrap_or_default();
    Accrued {
        owed: u64::try_from(owed).unwrap_or(u64::MAX),
        remainder: rest.low_u128(),
    }
}

/// The interest, in rao TAO, a long with `lifted` TAO owes over `window`, the rate sums added
/// between two of its accruals. `sale` is the sale value of its collateral, read at this
/// accrual.
///
/// Per block the long owes `L * rate_b / (10,000 * blocks per year)` with
/// `rate_b = min(cap_b, base_b * max(1, u))` and `u = L / sale(A)`. The base rate and the cap
/// of every block count in full, from the sums. The utilisation is one number for the
/// window: `sale(A)` is a swap simulation of the long's own collateral, which the chain runs
/// at an accrual and not for every long in every block.
///
/// The three branches of the rate, summed over the window:
///
/// - at the base rate: `L * window.base`;
/// - at `base * u`: `L * window.base * L / sale(A)`;
/// - at the cap: `L * window.cap`.
///
/// The long owes `min(at the cap, max(at the base rate, at base * u))`. With `u <= 1` this
/// is the sum of the per-block amounts at the base rate, to the rao. A sale value of zero
/// pays the cap.
///
/// `remainder` is the value the previous accrual returned (below `RATE_DEN`), so a span
/// accrued in pieces at the base rate gives the same total as the span accrued at once.
#[must_use]
pub fn accrue_long(lifted: u64, sale: u64, window: &RateSums, remainder: u128) -> Accrued {
    let lifted_wide = U256::from(lifted);
    let at_base = lifted_wide.saturating_mul(U256::from(window.base));
    let at_cap = lifted_wide.saturating_mul(U256::from(window.cap));
    let stretched = if sale == 0 {
        at_cap
    } else {
        mul_div_wide(at_base, lifted_wide, U256::from(sale))
    };
    let total = at_base
        .max(stretched)
        .min(at_cap)
        .saturating_add(U256::from(remainder));
    let den = U256::from(RATE_DEN);
    let owed = total.checked_div(den).unwrap_or_default();
    let rest = total.checked_rem(den).unwrap_or_default();
    Accrued {
        owed: u64::try_from(owed).unwrap_or(u64::MAX),
        remainder: rest.low_u128(),
    }
}

/// The alpha that is worth `tao` at `price`: `ceil(tao / price)`. A dissolution settles the
/// interest of a long at the settlement price and not by a sale; this is the collateral that
/// interest stands for. `None` if the price is zero or the amount does not fit `u64`.
#[must_use]
pub fn alpha_for_tao(tao: u64, price: Price) -> Option<u64> {
    u64::try_from(mul_div_ceil(u128::from(tao), Q64, price.to_bits())?).ok()
}

/// The first charge block after `now` on the grid of a position opened at `opened_at` with
/// `interval` blocks: the smallest `opened_at + k * interval`, `k >= 1`, that is strictly
/// after `now`.
///
/// A charge that ran late therefore rejoins the grid at its next block instead of drifting by
/// its lateness, and a change of interval applies from the position's next charge. An
/// `interval` of zero is read as one block; the setter refuses such a value.
#[must_use]
pub fn next_charge_block(opened_at: u64, now: u64, interval: u32) -> u64 {
    let step = u64::from(interval.max(1));
    let periods = now.saturating_sub(opened_at).checked_div(step).unwrap_or(0);
    opened_at.saturating_add(periods.saturating_add(1).saturating_mul(step))
}

/// The smallest input for which `reaches` holds, for a predicate that is false below some
/// input and true from it on. Starts at `estimate`, brackets the threshold with doubling steps
/// and bisects, calling `reaches` at most `max_probes` times.
///
/// If the probes run out after an input that reaches was found, that input is returned: it
/// reaches, and is the smallest known. `None` if no input that reaches was found.
pub fn smallest_input(
    estimate: u64,
    mut reaches: impl FnMut(u64) -> bool,
    max_probes: u32,
) -> Option<u64> {
    let mut probes_left = max_probes;
    let mut probe = |input: u64| -> Option<bool> {
        probes_left = probes_left.checked_sub(1)?;
        Some(reaches(input))
    };
    let mut step = 1u64;
    // After bracketing: `reaches(high)` and not `reaches(low)`.
    let (mut low, mut high) = if probe(estimate)? {
        let mut high = estimate;
        loop {
            if high == 0 {
                return Some(0);
            }
            let candidate = high.saturating_sub(step);
            match probe(candidate) {
                Some(true) => {
                    high = candidate;
                    step = step.saturating_mul(2);
                }
                Some(false) => break (candidate, high),
                None => return Some(high),
            }
        }
    } else {
        let mut low = estimate;
        loop {
            let candidate = low.checked_add(step)?;
            if probe(candidate)? {
                break (low, candidate);
            }
            low = candidate;
            step = step.saturating_mul(2);
        }
    };
    while high.saturating_sub(low) > 1 {
        let mid = low.saturating_add(high.saturating_sub(low) >> 1);
        match probe(mid) {
            Some(true) => high = mid,
            Some(false) => low = mid,
            None => break,
        }
    }
    Some(high)
}

/// The smallest input in `low + 1..=high` for which `reaches` holds, to the precision the
/// probes give, for a predicate that is false below some input and true from it on. The
/// caller knows that `high` reaches and treats `low` as not reaching. Bisects, calling
/// `reaches` at most `max_probes` times.
///
/// The result always reaches. It is above the smallest such input by less than
/// `(high - low) / 2^max_probes`, rounded up to one.
pub fn bisect_smallest(
    mut low: u64,
    mut high: u64,
    mut reaches: impl FnMut(u64) -> bool,
    max_probes: u32,
) -> u64 {
    for _ in 0..max_probes {
        if high.saturating_sub(low) <= 1 {
            break;
        }
        let mid = low.saturating_add(high.saturating_sub(low) >> 1);
        if reaches(mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    high
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::arithmetic_side_effects,
        clippy::unwrap_used,
        clippy::indexing_slicing
    )]
    use super::*;

    const APR: u32 = 2_000;
    const CAP: u32 = 20_000;

    fn px(tao: u64, alpha: u64) -> Price {
        Price::from_bits(u128::from(tao) * Q64 / u128::from(alpha))
    }

    #[test]
    fn mul_div_uses_a_wide_product_and_reports_overflow() {
        assert_eq!(mul_div_floor(u128::MAX, 3, 3), Some(u128::MAX));
        assert_eq!(mul_div_floor(10, 10, 3), Some(33));
        assert_eq!(mul_div_ceil(10, 10, 3), Some(34));
        assert_eq!(mul_div_ceil(9, 10, 3), Some(30));
        assert_eq!(mul_div_floor(u128::MAX, 2, 1), None);
        assert_eq!(mul_div_ceil(1, 1, 0), None);
        assert_eq!(saturate_u64(None), u64::MAX);
        assert_eq!(saturate_u64(Some(u128::MAX)), u64::MAX);
        assert_eq!(saturate_u64(Some(7)), 7);
    }

    #[test]
    fn value_is_the_floor_of_q_times_price() {
        assert_eq!(value_floor(7, Price::from_bits(1 << 63)), 3);
        assert_eq!(value_floor(0, Price::from_bits(1 << 63)), 0);
        assert_eq!(value_floor(10, Price::from_bits(Q64 / 4)), 2);
        assert_eq!(value_floor(u64::MAX, Price::from_bits(2 * Q64)), u64::MAX);
        assert_eq!(value_floor(4_800 * RAO, px(1, 10)), 480 * RAO - 1);
    }

    #[test]
    fn short_cover_is_the_multiple_of_the_larger_of_proceeds_and_debt() {
        let spot = px(1, 480);
        let q = 4_800 * RAO;
        let debt = value_floor(q, spot);
        // Proceeds below the debt at the spot price: the debt is the value.
        assert_eq!(short_cover(q, 0, spot, 40_000), Some(4 * debt));
        assert_eq!(short_cover(q, debt, spot, 40_000), Some(4 * debt));
        assert_eq!(short_cover(q, debt, spot, 10_000), Some(debt));
        // Proceeds above it: the proceeds are.
        assert_eq!(short_cover(q, debt + 1, spot, 40_000), Some(4 * (debt + 1)));
        assert_eq!(short_cover(q, 3 * debt, spot, 40_000), Some(12 * debt));
        assert_eq!(short_cover(q, 7, Price::from_bits(0), 40_000), Some(28));
        assert_eq!(short_cover(0, 0, spot, 40_000), Some(0));
        // The debt term is linear in the price.
        let double = Price::from_bits(spot.to_bits() * 2);
        assert_eq!(
            short_cover(q, 0, double, 40_000),
            Some(4 * value_floor(q, double))
        );
    }

    #[test]
    fn short_cover_rounds_up_and_refuses_what_does_not_fit() {
        // A value of 3 rao at 1.25x is 3.75 rao: 4.
        let one = Price::from_bits(Q64);
        assert_eq!(short_cover(3, 0, one, 12_500), Some(4));
        assert_eq!(short_cover(0, 3, one, 12_500), Some(4));
        assert_eq!(short_cover(u64::MAX, 0, one, 10_000), Some(u64::MAX));
        assert_eq!(short_cover(u64::MAX, 0, one, 10_001), None);
        assert_eq!(short_cover(0, u64::MAX, one, 10_001), None);
    }

    #[test]
    fn within_share_is_exact_at_the_boundary() {
        // 1% of 1,000,000 is 10,000.
        assert!(within_share(10_000, 1_000_000, 100));
        assert!(!within_share(10_001, 1_000_000, 100));
        assert!(within_share(0, 0, 100));
        assert!(!within_share(1, 0, 10_000));
        assert!(within_share(u128::from(u64::MAX), u64::MAX, 10_000));
        assert!(!within_share(u128::MAX, u64::MAX, 10_000));
    }

    #[test]
    fn base_rate_is_apr_or_yield_plus_margin_under_the_cap() {
        assert_eq!(base_rate_bps(APR, 500, CAP, 0), APR);
        assert_eq!(base_rate_bps(APR, 500, CAP, 1_500), APR);
        assert_eq!(base_rate_bps(APR, 500, CAP, 1_501), 2_001);
        assert_eq!(base_rate_bps(APR, 500, CAP, 19_500), CAP);
        assert_eq!(base_rate_bps(APR, 500, CAP, u32::MAX), CAP);
        assert_eq!(base_rate_bps(APR, 0, CAP, 3_000), 3_000);
    }

    #[test]
    fn a_covered_position_pays_the_base_rate() {
        for (num, den) in [
            (0u128, 0u128),
            (0, 1),
            (1, 1),
            (1, 2),
            (1, u128::MAX),
            (u128::MAX, u128::MAX),
        ] {
            assert_eq!(rate_bps(APR, CAP, num, den), APR);
        }
    }

    #[test]
    fn above_u_of_one_the_rate_is_linear_in_u_up_to_the_cap() {
        assert_eq!(rate_bps(APR, CAP, 3, 2), 3_000);
        assert_eq!(rate_bps(APR, CAP, 2, 1), 4_000);
        assert_eq!(rate_bps(APR, CAP, 5, 1), 10_000);
        assert_eq!(rate_bps(APR, CAP, 1_001, 1_000), 2_002);
        assert_eq!(rate_bps(APR, CAP, 1_000_000_001, 1_000_000_000), APR);
        // Reached exactly, one under it, and past it.
        assert_eq!(rate_bps(APR, CAP, 10, 1), CAP);
        assert_eq!(rate_bps(APR, CAP, 19_999, 2_000), 19_999);
        assert_eq!(rate_bps(APR, CAP, 11, 1), CAP);
        // Debt against no holdings, and a product above u128, pay the cap.
        assert_eq!(rate_bps(APR, CAP, 1, 0), CAP);
        assert_eq!(rate_bps(APR, CAP, u128::MAX, 1), CAP);
        // A cap equal to the base rate is a flat rate.
        assert_eq!(rate_bps(APR, APR, 7, 3), APR);
    }

    #[test]
    fn the_rate_is_between_the_base_and_the_cap() {
        for (num, den) in [
            (0u128, 0u128),
            (0, 7),
            (1, 3),
            (9, 10),
            (1, 1),
            (3, 2),
            (50, 1),
            (1, 0),
            (u128::MAX, 3),
        ] {
            for (base, cap) in [(1u32, 1u32), (1, 1_000_000), (APR, APR), (APR, CAP)] {
                let rate = rate_bps(base, cap, num, den);
                assert!((base..=cap).contains(&rate), "{num}/{den} {base} {cap}");
            }
        }
    }

    /// The debt sums of `blocks` blocks at `spot`, the base rate `APR` and the cap `CAP`.
    fn flat(spot: Price, blocks: u64) -> DebtSums {
        let mut sums = DebtSums::default();
        sums.step(spot, APR, CAP, blocks);
        sums
    }

    /// The per-block rule, summed block by block in floating point: what the sums stand for.
    fn per_block(q: u64, holdings: u128, blocks: &[(f64, u32, u32)]) -> f64 {
        blocks
            .iter()
            .map(|(spot, base, cap)| {
                let debt = q as f64 * spot;
                let u = debt / holdings as f64;
                let rate = (f64::from(*base) * u.max(1.0)).min(f64::from(*cap));
                debt * rate / (10_000.0 * 2_628_000.0)
            })
            .sum()
    }

    fn sums_of(blocks: &[(f64, u32, u32)]) -> DebtSums {
        let mut sums = DebtSums::default();
        for (spot, base, cap) in blocks {
            sums.step(Price::from_num(*spot), *base, *cap, 1);
        }
        sums
    }

    #[test]
    fn one_year_at_twenty_percent() {
        let year = u64::try_from(BLOCKS_PER_YEAR).unwrap();
        // 100 alpha at 0.1 TAO is a debt of 10 TAO, covered four times.
        let spot = px(1, 10);
        let q = 100 * RAO;
        let holdings = u128::from(40 * RAO);
        let debt = value_floor(q, spot);
        let accrued = accrue(q, holdings, &flat(spot, year), 0);
        // 20% of the debt, to the rao the price's 64.64 bits allow.
        assert!(accrued.owed.abs_diff(debt / 5) <= 1, "{}", accrued.owed);
        // Holdings below the debt: the cap, 200% a year, is twice the debt.
        let capped = accrue(q, 1, &flat(spot, year), 0);
        assert!(capped.owed.abs_diff(2 * debt) <= 2, "{}", capped.owed);
    }

    #[test]
    fn nothing_accrues_on_no_debt_or_an_empty_window() {
        let spot = px(1, 10);
        assert_eq!(
            accrue(0, 40 * u128::from(RAO), &flat(spot, 360), 5),
            Accrued {
                owed: 0,
                remainder: 5
            }
        );
        assert_eq!(
            accrue(100 * RAO, 40 * u128::from(RAO), &DebtSums::default(), 5),
            Accrued {
                owed: 0,
                remainder: 5
            }
        );
        // A price of zero is a debt worth nothing.
        assert_eq!(
            accrue(100 * RAO, 0, &flat(Price::from_bits(0), 360), 0).owed,
            0
        );
    }

    #[test]
    fn the_sums_add_one_term_per_block_and_a_step_of_many_blocks_is_their_sum() {
        let spot = px(1, 10);
        let mut by_block = DebtSums::default();
        for _ in 0..1_800 {
            by_block.step(spot, APR, CAP, 1);
        }
        assert_eq!(by_block, flat(spot, 1_800));
        let bits = U256::from(spot.to_bits());
        assert_eq!(by_block.base, U256::from(APR) * bits * 1_800);
        assert_eq!(by_block.stretched, U256::from(APR) * bits * bits * 1_800);
        assert_eq!(by_block.capped, U256::from(CAP) * bits * 1_800);
        // The window between two readings is their difference, and never negative.
        let later = flat(spot, 2_000);
        assert_eq!(later.since(&by_block), flat(spot, 200));
        assert_eq!(by_block.since(&later), DebtSums::default());
        assert!(later.covers(&by_block) && !by_block.covers(&later));
    }

    #[test]
    fn the_remainder_carries_so_split_accrual_equals_one_accrual() {
        let spot = px(1, 10);
        let q = 100 * RAO;
        let holdings = u128::from(40 * RAO);
        let whole = accrue(q, holdings, &flat(spot, 1_800), 0);
        let one = flat(spot, 1);
        let mut owed = 0;
        let mut remainder = 0;
        for _ in 0..1_800 {
            let step = accrue(q, holdings, &one, remainder);
            assert!(step.owed == 761 || step.owed == 762);
            assert!(step.remainder < ACCRUAL_DEN);
            owed += step.owed;
            remainder = step.remainder;
        }
        assert_eq!(Accrued { owed, remainder }, whole);
    }

    #[test]
    fn a_window_in_one_branch_is_the_sum_of_its_blocks() {
        let q = 1_000 * RAO;
        // A price that moves every block, a base rate that changes, and three positions:
        // covered in every block, stretched in every block, and at the cap in every block.
        let blocks: Vec<(f64, u32, u32)> = (0..1_800u32)
            .map(|b| {
                let spot = 0.1 * (1.0 + 0.3 * (f64::from(b) / 97.0).sin());
                (spot, if b < 900 { APR } else { 2_600 }, CAP)
            })
            .collect();
        let sums = sums_of(&blocks);
        for holdings in [400 * RAO, 40 * RAO, RAO] {
            let holdings = u128::from(holdings);
            let u: Vec<f64> = blocks
                .iter()
                .map(|(spot, _, _)| q as f64 * spot / holdings as f64)
                .collect();
            let covered = u.iter().all(|u| *u <= 1.0);
            let stretched = blocks
                .iter()
                .zip(&u)
                .all(|((_, base, cap), u)| *u > 1.0 && f64::from(*base) * u < f64::from(*cap));
            let capped = blocks
                .iter()
                .zip(&u)
                .all(|((_, base, cap), u)| f64::from(*base) * u >= f64::from(*cap));
            assert!(covered || stretched || capped);
            let owed = accrue(q, holdings, &sums, 0).owed as f64;
            let model = per_block(q, holdings, &blocks);
            assert!(
                (owed - model).abs() <= model * 1e-9 + 2.0,
                "{owed} / {model}"
            );
        }
    }

    #[test]
    fn a_window_that_mixes_branches_is_between_the_base_and_the_cap_amounts() {
        let q = 1_000 * RAO;
        let holdings = u128::from(150 * RAO);
        // The price doubles for the second half: the debt is covered, then stretched.
        let blocks: Vec<(f64, u32, u32)> = (0..1_800u32)
            .map(|b| (if b < 900 { 0.1 } else { 0.2 }, APR, CAP))
            .collect();
        let sums = sums_of(&blocks);
        let owed = accrue(q, holdings, &sums, 0).owed;
        let at_base = accrue(q, u128::MAX, &sums, 0).owed;
        let at_cap = accrue(q, 0, &sums, 0).owed;
        assert!(at_base <= owed && owed <= at_cap);
        // Charged on the window's averages: the average `u` here is 10/9, so the window pays
        // 10/9 of its base-rate amount. Block by block the stretched half pays 4/3 of its
        // own, which is 11/9 of the base-rate amount: the window rule is the lower of the two.
        assert!(owed.abs_diff(at_base / 9 * 10) <= 10, "{owed} {at_base}");
        let model = per_block(q, holdings, &blocks);
        assert!((owed as f64) < model && (owed as f64) > model * 0.9);
    }

    #[test]
    fn extreme_inputs_saturate_instead_of_overflowing() {
        let mut sums = DebtSums::default();
        sums.step(Price::from_bits(u128::MAX), u32::MAX, u32::MAX, u64::MAX);
        sums.step(Price::from_bits(u128::MAX), u32::MAX, u32::MAX, u64::MAX);
        assert_eq!(sums.stretched, U256::MAX);
        for holdings in [0, 1, u128::MAX] {
            let top = accrue(u64::MAX, holdings, &sums, ACCRUAL_DEN - 1);
            assert_eq!(top.owed, u64::MAX);
            assert!(top.remainder < ACCRUAL_DEN);
        }
        assert_eq!(mul_div_wide(U256::MAX, U256::MAX, U256::one()), U256::MAX);
        assert_eq!(
            mul_div_wide(U256::MAX, U256::from(3), U256::from(3)),
            U256::MAX
        );
        assert_eq!(
            mul_div_wide(U256::from(10), U256::from(10), U256::from(3)),
            U256::from(33)
        );
        assert_eq!(
            mul_div_wide(U256::one(), U256::one(), U256::zero()),
            U256::MAX
        );
    }

    #[test]
    fn next_charge_is_on_the_grid_and_within_one_interval() {
        // Opened at 100, 360 blocks: the grid is 460, 820, 1180, ...
        assert_eq!(next_charge_block(100, 100, 360), 460);
        assert_eq!(next_charge_block(100, 460, 360), 820);
        // One block late, and several intervals late: back on the grid.
        assert_eq!(next_charge_block(100, 461, 360), 820);
        assert_eq!(next_charge_block(100, 819, 360), 820);
        assert_eq!(next_charge_block(100, 1_205, 360), 1_540);
        // A `now` before the open gives the first grid block.
        assert_eq!(next_charge_block(100, 50, 360), 460);
        for interval in [1u32, 7, 360, 1_800, 7_200] {
            for now in 100..100 + 3 * u64::from(interval) + 5 {
                let next = next_charge_block(100, now, interval);
                assert!(next > now && next <= now + u64::from(interval));
                assert_eq!((next - 100) % u64::from(interval), 0);
            }
        }
    }

    #[test]
    fn next_charge_follows_a_changed_interval_and_never_overflows() {
        // Charged at 1,181 under a new interval of 7: the grid is 100 + k * 7.
        let next = next_charge_block(100, 1_181, 7);
        assert_eq!(next, 1_185);
        assert_eq!(next_charge_block(100, 150, 0), 151);
        assert_eq!(next_charge_block(u64::MAX - 5, u64::MAX - 1, 360), u64::MAX);
        assert_eq!(next_charge_block(0, u64::MAX, u32::MAX), u64::MAX);
    }

    #[test]
    fn smallest_input_finds_the_threshold_from_any_estimate() {
        for threshold in [0u64, 1, 2, 7, 1_000, 123_456_789] {
            for estimate in [
                0u64,
                1,
                threshold.saturating_sub(3),
                threshold,
                threshold + 1,
                threshold + 40,
                threshold * 2 + 5,
            ] {
                let found = smallest_input(estimate, |input| input >= threshold, 200);
                assert_eq!(found, Some(threshold), "{threshold} from {estimate}");
            }
        }
    }

    #[test]
    fn smallest_input_respects_its_probe_budget() {
        let mut probes = 0u32;
        // An exact estimate costs two probes: it reaches, and one below does not.
        let found = smallest_input(
            500,
            |input| {
                probes += 1;
                input >= 500
            },
            16,
        );
        assert_eq!((found, probes), (Some(500), 2));
        // Out of probes above the threshold: the smallest input known to reach.
        let found = smallest_input(1_000_000, |input| input >= 3, 4);
        assert!(found.is_some_and(|input| (3..1_000_000).contains(&input)));
        // Out of probes below the threshold: no input found.
        assert_eq!(smallest_input(0, |input| input >= 1_000_000, 4), None);
        assert_eq!(smallest_input(5, |_| true, 0), None);
        // Nothing reaches: the search ends at the top of the range.
        assert_eq!(smallest_input(u64::MAX - 2, |_| false, 200), None);
    }

    #[test]
    fn bisect_smallest_reaches_and_is_as_precise_as_its_probes() {
        // Enough probes: the exact threshold.
        for threshold in [1u64, 2, 7, 1_000, 123_456_789, u64::MAX] {
            let found = bisect_smallest(0, u64::MAX, |input| input >= threshold, 64);
            assert_eq!(found, threshold);
        }
        // A threshold at the top or just above the bottom of the range.
        assert_eq!(bisect_smallest(0, 100, |input| input >= 100, 64), 100);
        assert_eq!(bisect_smallest(0, 100, |input| input >= 1, 64), 1);
        // Few probes: a result that reaches, above the threshold by less than the range
        // halved once per probe.
        let mut probes = 0u32;
        let found = bisect_smallest(
            0,
            1 << 40,
            |input| {
                probes += 1;
                input >= 777_777
            },
            16,
        );
        assert_eq!(probes, 16);
        assert!(found >= 777_777 && found - 777_777 < (1 << 24));
        // No probe: the top of the range, which the caller knows reaches.
        assert_eq!(bisect_smallest(3, 9, |_| false, 0), 9);
        // An empty range needs no probe.
        assert_eq!(bisect_smallest(8, 9, |_| panic!("no probe"), 16), 9);
    }

    #[test]
    fn lifted_alpha_rounds_down() {
        // The pool's own ratio, rounded down.
        assert_eq!(lifted_alpha(100, 50_000, 500_000), Some(1_000));
        assert_eq!(lifted_alpha(1, 3, 2), Some(0));
        assert_eq!(lifted_alpha(7, 3, 2), Some(4));
        assert_eq!(lifted_alpha(0, 3, 2), Some(0));
        // A pool with no TAO has no ratio, and an amount that does not fit is refused.
        assert_eq!(lifted_alpha(5, 0, 2), None);
        assert_eq!(lifted_alpha(u64::MAX, 1, 2), None);
    }

    #[test]
    fn rate_sums_add_each_block_and_subtract_to_a_window() {
        let mut sums = RateSums::default();
        sums.step(2_000, 20_000, 3);
        sums.step(4_500, 20_000, 2);
        assert_eq!(
            sums,
            RateSums {
                base: 2_000 * 3 + 4_500 * 2,
                cap: 20_000 * 5,
            }
        );
        let earlier = RateSums {
            base: 6_000,
            cap: 60_000,
        };
        assert_eq!(
            sums.since(&earlier),
            RateSums {
                base: 9_000,
                cap: 40_000,
            }
        );
        assert!(sums.covers(&earlier) && !earlier.covers(&sums));
        // Stepping no block adds nothing, and the sums saturate.
        let before = sums;
        sums.step(2_000, 20_000, 0);
        assert_eq!(sums, before);
        let mut top = RateSums {
            base: u128::MAX - 1,
            cap: u128::MAX - 1,
        };
        top.step(u32::MAX, u32::MAX, u64::MAX);
        assert_eq!((top.base, top.cap), (u128::MAX, u128::MAX));
        assert_eq!(earlier.since(&before), RateSums::default());
    }

    /// The rate sums of `blocks` blocks at one base rate and cap.
    fn rates(base_bps: u32, cap_bps: u32, blocks: u64) -> RateSums {
        let mut sums = RateSums::default();
        sums.step(base_bps, cap_bps, blocks);
        sums
    }

    #[test]
    fn a_long_pays_the_base_rate_while_its_collateral_sells_for_more_than_it_owes() {
        // 100 TAO at 20% for 1,800 blocks.
        let lifted = 100 * RAO;
        let window = rates(APR, CAP, 1_800);
        let owed = (u128::from(lifted) * 2_000 * 1_800 / RATE_DEN) as u64;
        assert_eq!(owed, 13_698_630);
        for sale in [u64::MAX, 400 * RAO, 101 * RAO] {
            assert_eq!(accrue_long(lifted, sale, &window, 0).owed, owed);
        }
        // An empty window owes nothing, and so does no lifted TAO.
        assert_eq!(
            accrue_long(lifted, RAO, &RateSums::default(), 0),
            Accrued {
                owed: 0,
                remainder: 0
            }
        );
        assert_eq!(accrue_long(0, RAO, &window, 0).owed, 0);
    }

    #[test]
    fn a_long_span_accrued_in_pieces_is_the_span_accrued_at_once() {
        let lifted = 123_456_789_123;
        let whole = accrue_long(lifted, u64::MAX, &rates(APR, CAP, 5_000), 0);
        let mut total = 0u64;
        let mut remainder = 0u128;
        for blocks in [1u64, 7, 1_799, 2_193, 1_000] {
            let step = accrue_long(lifted, u64::MAX, &rates(APR, CAP, blocks), remainder);
            assert!(step.remainder < RATE_DEN);
            total += step.owed;
            remainder = step.remainder;
        }
        assert_eq!((total, remainder), (whole.owed, whole.remainder));
    }

    #[test]
    fn the_rate_of_a_long_rises_with_its_utilisation_up_to_the_cap() {
        let lifted = 100 * RAO;
        let window = rates(APR, CAP, 1_800);
        let at_base = accrue_long(lifted, u64::MAX, &window, 0).owed;
        let at_cap = (u128::from(lifted) * u128::from(CAP) * 1_800 / RATE_DEN) as u64;
        // The collateral sells for half of what the long owes: about twice the base rate.
        let double = accrue_long(lifted, 50 * RAO, &window, 0).owed;
        let ratio = double as f64 / at_base as f64;
        assert!((ratio - 2.0).abs() < 1e-3, "{ratio}");
        // Far below water, and with a sale value of zero: the cap, and no more.
        assert_eq!(accrue_long(lifted, RAO, &window, 0).owed, at_cap);
        assert_eq!(accrue_long(lifted, 0, &window, 0).owed, at_cap);
        // The amount never falls below the base-rate amount nor rises above the cap amount.
        for sale in [0u64, 1, RAO, 10 * RAO, 99 * RAO, 100 * RAO, 1_000 * RAO] {
            let owed = accrue_long(lifted, sale, &window, 0).owed;
            assert!((at_base..=at_cap).contains(&owed), "sale {sale}");
        }
        // The largest amounts do not overflow.
        let top = accrue_long(
            u64::MAX,
            1,
            &RateSums {
                base: u128::MAX,
                cap: u128::MAX,
            },
            RATE_DEN - 1,
        );
        assert_eq!(top.owed, u64::MAX);
        assert!(top.remainder < RATE_DEN);
    }

    #[test]
    fn the_dump_cover_is_the_alpha_that_makes_the_pool_whole() {
        let price = |value: f64| Price::from_num(value);
        // An even pool: `shrink = 1 - l`, and the factor is `2l - l^2`. A lift of 100 TAO
        // out of 50,000 on a supply of 2,000,000 alpha: `l = 0.002`, factor 0.003996.
        let (supply, pool, lift) = (2_000_000 * u128::from(RAO), 50_000 * RAO, 100 * RAO);
        let cover = dump_cover_alpha(supply, pool, lift, price(0.998), 10_000).unwrap();
        let exact = 2_000_000.0 * (2.0 * 0.002 - 0.002 * 0.002) * RAO as f64;
        assert!((cover as f64 - exact).abs() < exact * 1e-9, "{cover}");
        // The pool is whole. The lift took the share `l` of both reserves, so the product
        // of the reserves fell to `(1 - l)^2` of itself. A pool that holds all the supply
        // but the cover gets the product back when the cover is added to it:
        // `(X - cover) / X <= (1 - l)^2`. In whole TAO, so the products fit.
        let whole = |cover: u64| (supply - u128::from(cover)) * 50_000 * 50_000;
        assert!(whole(cover) <= supply * 49_900 * 49_900);
        // And it is the least such amount, to the precision of the price.
        assert!(whole(cover - 1_000) > supply * 49_900 * 49_900);
        // The cover scales with its parameter, and zero bps asks for the rounding unit.
        let double = dump_cover_alpha(supply, pool, lift, price(0.998), 20_000).unwrap();
        assert!(double.abs_diff(2 * cover) <= 2);
        assert_eq!(
            dump_cover_alpha(supply, pool, lift, price(0.998), 0),
            Some(1)
        );
        // A weighted pool: alpha weight 0.4, `(1 - l)^(1 / 0.4)`. `shrink` is
        // `(1 - l)^(0.6 / 0.4)`.
        let shrink = 0.998f64.powf(1.5);
        let weighted = dump_cover_alpha(supply, pool, lift, price(shrink), 10_000).unwrap();
        let exact = 2_000_000.0 * (1.0 - 0.998f64.powf(2.5)) * RAO as f64;
        assert!((weighted as f64 - exact).abs() < exact * 1e-6, "{weighted}");
        assert!(weighted > cover);
        // It grows faster than the lift on one pool, so two lifts need more than one of
        // their sum.
        let half = dump_cover_alpha(supply, pool, lift / 2, price(0.999), 10_000).unwrap();
        let second = dump_cover_alpha(
            supply,
            pool - lift / 2,
            lift / 2,
            price(1.0 - 50.0 / 49_950.0),
            10_000,
        )
        .unwrap();
        assert!(half + second >= cover);
        // A lift of the whole pool or more has no cover, and neither has an amount that
        // does not fit.
        assert_eq!(
            dump_cover_alpha(supply, pool, pool, price(0.0), 10_000),
            None
        );
        assert_eq!(
            dump_cover_alpha(supply, pool, pool + 1, price(0.5), 10_000),
            None
        );
        assert_eq!(
            dump_cover_alpha(u128::MAX, pool, lift, price(0.5), 100_000),
            None
        );
    }

    #[test]
    fn the_interest_at_the_cap_and_the_supply_with_short_mints_round_up() {
        // 100 TAO at 200% for 50,400 blocks: 3.8356.. TAO.
        let interest = interest_at_cap(100 * RAO, 20_000, 50_400).unwrap();
        assert_eq!(interest, 3_835_616_439);
        assert_eq!(interest_at_cap(1, 1, 1), Some(1));
        assert_eq!(interest_at_cap(0, 20_000, 50_400), Some(0));
        assert_eq!(interest_at_cap(u64::MAX, u32::MAX, u32::MAX), None);
        // A short cap of 1% on an even pool: the shorts can add 1% of the supply.
        let grown = with_short_mints(1_000_000, Price::from_num(1.0 / 1.01)).unwrap();
        assert!((1_010_000..=1_010_001).contains(&grown), "{grown}");
        // No short cap, no growth beyond the rounding.
        let same = with_short_mints(1_000_000, Price::from_num(1)).unwrap();
        assert!((1_000_000..=1_000_001).contains(&same), "{same}");
        assert_eq!(with_short_mints(1_000_000, Price::from_num(0)), None);
    }

    #[test]
    fn a_pot_share_is_the_pot_by_alpha_rounded_down() {
        // 49,900 TAO over 904,000 alpha: 5,000 alpha get 275.99.. TAO.
        let (pot, total) = (49_900 * RAO, 904_000 * u128::from(RAO));
        let share = pro_rata_floor(pot, 5_000 * RAO, total);
        assert_eq!(share, 275_995_575_221);
        // Rounded down: `0 <= pot * alpha - share * total < total`.
        let exact = u128::from(pot) * u128::from(5_000 * RAO);
        assert!(exact >= u128::from(share) * total);
        assert!(exact - u128::from(share) * total < total);
        // Shares of parts add up to no more than the share of the whole, and all the alpha
        // gets all the pot.
        let parts: u64 = [1_234 * RAO, 3_000 * RAO, 766 * RAO]
            .iter()
            .map(|alpha| pro_rata_floor(pot, *alpha, total))
            .sum();
        assert!(parts <= share && share - parts <= 2);
        assert_eq!(pro_rata_floor(pot, 904_000 * RAO, total), pot);
        // No alpha gets nothing, and a split over no alpha pays nothing.
        assert_eq!(pro_rata_floor(pot, 0, total), 0);
        assert_eq!(pro_rata_floor(pot, 5, 0), 0);
        // Never more than the pot.
        assert_eq!(pro_rata_floor(pot, u64::MAX, 1), pot);
        // The price of the split: the TAO one alpha gets.
        let price = pot_price(pot, total);
        assert!(share - value_floor(5_000 * RAO, price) <= 1);
        // The alpha a share stands for is the alpha that got it, to the rounding of the
        // share: one rao of TAO is about eighteen rao of alpha here.
        let alpha = alpha_for_tao(share, price).unwrap();
        assert!(alpha <= 5_000 * RAO && alpha + 20 > 5_000 * RAO);
        assert_eq!(pot_price(pot, 0), Price::from_num(0));
        assert_eq!(
            pot_price(u64::MAX, 1),
            Price::from_bits(u128::from(u64::MAX) << 64)
        );
    }
}
