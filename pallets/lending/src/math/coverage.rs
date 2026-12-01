//! Opening coverage: a short's own cover, valued at the larger of its sale proceeds and its
//! debt at the slow price `S` (v2.2), and a long's pro-rata
//! share of selling the whole long book into a stressed pool, with swap fees (SPEC 7.1.3, L2).

use super::{
    curve::{Curve, PoolState},
    fixed::{BPS, Price, mul_div_ceil, pro_rata_floor, scale_price_floor},
    interest::short_notional,
};

/// Short cover (v2.2): `ceil(max(P, floor(q * S)) * cover_bps / 1e4)`, the cover multiple `M`
/// times the short valued at the larger of `P`, the proceeds its alpha sold for, and its debt
/// at the slow price `S`. The position is covered while `C + P >= cover`. It reads the
/// position alone: no other short and no pool reserve enters it.
///
/// `P` is there because `S` lags spot. Alpha minted while spot is above `S` sells for more
/// than `q * S`, so a cover on `q * S` alone would let those proceeds stand as cover for more
/// alpha, block after block. Valued at `P`, a mint needs `C >= (M - 1) * P` of its own.
///
/// `None` is a cover that does not fit `u64`: no holdings reach it.
#[must_use]
pub fn short_cover(q: u64, proceeds: u64, slow: Price, cover_bps: u32) -> Option<u64> {
    let value = u128::from(short_notional(q, slow).max(proceeds));
    u64::try_from(mul_div_ceil(value, u128::from(cover_bps), BPS)?).ok()
}

/// Long coverage need (SPEC 7.1.3):
/// `max(0, D_pos - floor(SellProceeds(book | dumped pool) * a_pos / book))`, the pool dumped to
/// `min(spot, S) / m` and the sale quoted with fees. The position is covered while `C >= need`.
///
/// `book` is `LongLockedAlpha` with this position counted. When the dumped pool is not
/// representable the sale is counted as worthless, so the need saturates at `D_pos`.
#[must_use]
pub fn long_need<C: Curve>(
    pool: &PoolState,
    slow: Price,
    debt: u64,
    a_pos: u64,
    book: u64,
    stress_bps: u32,
) -> u64 {
    let reference = C::spot(pool).min(slow);
    let book_proceeds = scale_price_floor(reference, BPS, u128::from(stress_bps))
        .and_then(|target| C::dumped(pool, target))
        .map_or(0, |dumped| C::out_tao_for_alpha(&dumped, book));
    debt.saturating_sub(pro_rata_floor(book_proceeds, a_pos, book))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::arithmetic_side_effects, clippy::unwrap_used)]
    use super::*;
    use crate::math::curve::ConstantProduct as Cp;

    const RAO: u64 = 1_000_000_000;
    const POOL: PoolState = PoolState::model(1_000 * RAO, 480_000 * RAO);

    fn spot() -> Price {
        Cp::spot(&POOL)
    }

    #[test]
    fn short_cover_is_the_multiple_of_the_larger_of_proceeds_and_debt() {
        let q = 4_800 * RAO;
        let debt = short_notional(q, spot());
        // Proceeds below the debt at the slow price: the debt is the value.
        assert_eq!(short_cover(q, 0, spot(), 40_000), Some(4 * debt));
        assert_eq!(short_cover(q, debt, spot(), 40_000), Some(4 * debt));
        assert_eq!(short_cover(q, debt, spot(), 10_000), Some(debt));
        // Proceeds above it (alpha sold while spot was above the slow price): the proceeds are.
        assert_eq!(
            short_cover(q, debt + 1, spot(), 40_000),
            Some(4 * (debt + 1))
        );
        assert_eq!(short_cover(q, 3 * debt, spot(), 40_000), Some(12 * debt));
        assert_eq!(short_cover(q, 7, Price::from_bits(0), 40_000), Some(28));
        assert_eq!(short_cover(0, 0, spot(), 40_000), Some(0));
        // The debt term is linear in the slow price and in the size.
        let double = Price::from_bits(spot().to_bits() * 2);
        assert_eq!(
            short_cover(q, 0, double, 40_000),
            Some(4 * short_notional(q, double))
        );
    }

    #[test]
    fn short_cover_rounds_up_and_refuses_what_does_not_fit() {
        // A value of 3 rao at 1.25x is 3.75 rao: 4.
        let one = Price::from_bits(1 << 64);
        assert_eq!(short_cover(3, 0, one, 12_500), Some(4));
        assert_eq!(short_cover(0, 3, one, 12_500), Some(4));
        assert_eq!(short_cover(u64::MAX, 0, one, 10_000), Some(u64::MAX));
        assert_eq!(short_cover(u64::MAX, 0, one, 10_001), None);
        assert_eq!(short_cover(0, u64::MAX, one, 10_001), None);
    }

    #[test]
    fn long_need_is_the_debt_without_a_book_or_a_usable_dump() {
        assert_eq!(
            long_need::<Cp>(&POOL, spot(), 7 * RAO, 0, 0, 20_000),
            7 * RAO
        );
        assert_eq!(
            long_need::<Cp>(&POOL, spot(), 7 * RAO, RAO, RAO, 0),
            7 * RAO
        );
        let wide = PoolState::model(u64::MAX, u64::MAX);
        let one = Price::from_bits(1 << 64);
        assert_eq!(long_need::<Cp>(&wide, one, 7, 5, 5, 40_000), 7);
    }

    #[test]
    fn long_need_uses_the_lower_of_spot_and_slow_and_never_goes_negative() {
        let book = POOL.alpha / 100;
        let debt = POOL.tao / 100;
        let base = long_need::<Cp>(&POOL, spot(), debt, book, book, 20_000);
        // Dumped 2x, the book sells for a little under half its spot value.
        assert!(base > debt / 2 && base < debt * 6 / 10);
        let low = Price::from_bits(spot().to_bits() / 2);
        assert!(long_need::<Cp>(&POOL, low, debt, book, book, 20_000) > base);
        let high = Price::from_bits(spot().to_bits() * 2);
        assert_eq!(long_need::<Cp>(&POOL, high, debt, book, book, 20_000), base);
        assert_eq!(long_need::<Cp>(&POOL, spot(), 1, book, book, 20_000), 0);
    }
}
