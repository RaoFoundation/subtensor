//! The numeric core: named rounding helpers, the cover of a short, the open-interest cap, the
//! interest rate and accrual, and the charge grid. Every function is pure and total; every
//! amount is in rao.

use sp_runtime::{Rounding, helpers_128bit::multiply_by_rational_with_rounding};
use substrate_fixed::types::U64F64;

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

/// Denominator of one block of interest: `notional * rate_bps / (10,000 * blocks per year)`.
pub const ACCRUAL_DEN: u128 = BPS * BLOCKS_PER_YEAR;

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
/// debt a short's interest accrues on, the notional its minimum size reads, and what it owes
/// at the deregistration price.
#[must_use]
pub fn value_floor(q: u64, price: Price) -> u64 {
    saturate_u64(mul_div_floor(u128::from(q), price.to_bits(), Q64))
}

/// The cover of a short: `ceil(max(P, floor(q * S)) * cover_bps / 10,000)`. The position is
/// covered at its open when `C + P >= cover`. It reads the position alone.
///
/// `P` is part of the valuation because `S` lags spot: alpha minted while spot is above `S`
/// sells for more than `q * S`, and a cover on `q * S` alone would let those proceeds stand as
/// cover for more alpha, mint after mint.
///
/// `None` is a cover that does not fit `u64`: no holdings reach it.
#[must_use]
pub fn short_cover(q: u64, proceeds: u64, slow: Price, cover_bps: u32) -> Option<u64> {
    let value = u128::from(value_floor(q, slow).max(proceeds));
    u64::try_from(mul_div_ceil(value, u128::from(cover_bps), BPS)?).ok()
}

/// Whether `total` is within `bps` of `of`: `total * 10,000 <= bps * of`. The open-interest
/// cap, exact in integers.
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

/// The yearly rate in bps of a position with debt `num = floor(q * S)` over holdings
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

/// Interest accrued over a span of blocks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Accrued {
    /// Whole rao owed, rounded down (saturating at `u64::MAX`).
    pub owed: u64,
    /// Fraction of a rao carried to the next accrual, in units of `1 / ACCRUAL_DEN`.
    pub remainder: u128,
}

/// Accrues `blocks` of interest on `notional` at `rate_bps` a year:
/// `num = notional * rate_bps * blocks + remainder`, `owed = floor(num / den)`,
/// `remainder = num mod den`, with `den = 10,000 * blocks per year`.
///
/// `remainder` is the value the previous accrual returned (below `den`), so accruing a span
/// in pieces at one rate gives the same total as accruing it at once.
#[must_use]
pub fn accrue(notional: u64, rate_bps: u32, blocks: u64, remainder: u128) -> Accrued {
    // notional * rate = whole * den + part, so num = whole * blocks * den + (part * blocks + rem)
    // and no product leaves u128 for any u64 notional and block count.
    let rate = u128::from(notional).saturating_mul(u128::from(rate_bps));
    let whole = rate.checked_div(ACCRUAL_DEN).unwrap_or(0);
    let part = rate.checked_rem(ACCRUAL_DEN).unwrap_or(0);
    let tail = part
        .saturating_mul(u128::from(blocks))
        .saturating_add(remainder);
    let owed = whole
        .saturating_mul(u128::from(blocks))
        .saturating_add(tail.checked_div(ACCRUAL_DEN).unwrap_or(0));
    Accrued {
        owed: saturate_u64(Some(owed)),
        remainder: tail.checked_rem(ACCRUAL_DEN).unwrap_or(0),
    }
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
        // Proceeds below the debt at the slow price: the debt is the value.
        assert_eq!(short_cover(q, 0, spot, 40_000), Some(4 * debt));
        assert_eq!(short_cover(q, debt, spot, 40_000), Some(4 * debt));
        assert_eq!(short_cover(q, debt, spot, 10_000), Some(debt));
        // Proceeds above it (alpha sold while spot was above the slow price): the proceeds are.
        assert_eq!(short_cover(q, debt + 1, spot, 40_000), Some(4 * (debt + 1)));
        assert_eq!(short_cover(q, 3 * debt, spot, 40_000), Some(12 * debt));
        assert_eq!(short_cover(q, 7, Price::from_bits(0), 40_000), Some(28));
        assert_eq!(short_cover(0, 0, spot, 40_000), Some(0));
        // The debt term is linear in the slow price.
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

    #[test]
    fn one_year_at_twenty_percent() {
        let year = u64::try_from(BLOCKS_PER_YEAR).unwrap();
        assert_eq!(
            accrue(10 * RAO, 2_000, year, 0),
            Accrued {
                owed: 2 * RAO,
                remainder: 0
            }
        );
        // The cap: 200% a year doubles the debt.
        assert_eq!(accrue(10 * RAO, 20_000, year, 0).owed, 20 * RAO);
    }

    #[test]
    fn nothing_accrues_on_zero_notional_or_zero_blocks() {
        assert_eq!(
            accrue(0, 2_000, 360, 5),
            Accrued {
                owed: 0,
                remainder: 5
            }
        );
        assert_eq!(
            accrue(10 * RAO, 2_000, 0, 5),
            Accrued {
                owed: 0,
                remainder: 5
            }
        );
    }

    #[test]
    fn the_remainder_carries_so_split_accrual_equals_one_accrual() {
        let whole = accrue(10 * RAO, 2_000, 1_800, 0);
        let mut owed = 0;
        let mut remainder = 0;
        for _ in 0..1_800 {
            let step = accrue(10 * RAO, 2_000, 1, remainder);
            assert!(step.owed == 761 || step.owed == 762);
            owed += step.owed;
            remainder = step.remainder;
        }
        assert_eq!(Accrued { owed, remainder }, whole);
    }

    #[test]
    fn extreme_inputs_saturate_instead_of_overflowing() {
        let top = accrue(u64::MAX, u32::MAX, u64::MAX, 0);
        assert_eq!(top.owed, u64::MAX);
        assert!(top.remainder < ACCRUAL_DEN);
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
}
