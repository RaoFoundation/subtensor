//! Dereg settlement (SPEC 1.8, P12, 7.4): a short's payment at `max(S, floor)` split into its
//! market part and its excess, and the lender-first split of the one-shot long sale.

use super::fixed::{Price, mul_price_floor, pro_rata_floor};

/// What a short pays when its subnet is deregistered (SPEC 1.8). Per alpha owed it pays
/// `max(S, floor)`: `S` the subnet's slow price at dereg and `floor` the price the position
/// stored at its mints. Invariant: `market + excess + refund == holdings`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShortSettlement {
    /// The market part `min(floor(q * S), holdings)`, paid to the subnet's stakers.
    pub market: u64,
    /// The excess `floor(q * max(S, floor)) - floor(q * S)`, capped by what the market part
    /// left, recycled.
    pub excess: u64,
    /// What is left of the holdings, returned to the holder.
    pub refund: u64,
}

/// Settles a short of `q` alpha holding `holdings = C + P` at the dereg price `slow` and its
/// stored `floor`. The payment is capped by the holdings, and a short that cannot pay in full
/// pays the market part first: the stakers are made whole before anything is recycled.
#[must_use]
pub fn settle_short(q: u64, slow: Price, floor: Price, holdings: u64) -> ShortSettlement {
    let at_market = mul_price_floor(q, slow);
    let market = at_market.min(holdings);
    let left = holdings.saturating_sub(market);
    let excess = mul_price_floor(q, slow.max(floor))
        .saturating_sub(at_market)
        .min(left);
    ShortSettlement {
        market,
        excess,
        refund: left.saturating_sub(excess),
    }
}

/// One long's share of the one-shot book sale (SPEC 7.4 phase A, step 3):
/// `p_pos = floor(P_book * a_pos / A_book)`. The dust `P_book - sum p_pos` stays in SubnetTAO.
#[must_use]
pub fn long_sale_share(p_book: u64, a_pos: u64, a_book: u64) -> u64 {
    pro_rata_floor(p_book, a_pos, a_book)
}

/// Lender-first settlement of one long at dereg (SPEC 7.4 phase A, step 4).
/// Invariants: `repay + shortfall == claim` and `repay + refund == proceeds + collateral`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LongSettlement {
    /// Credited to SubnetTAO: `min(claim, p_pos + C)`.
    pub repay: u64,
    /// Part of `repay` taken from the sale share (taken first).
    pub from_proceeds: u64,
    /// Part of `repay` taken from collateral.
    pub from_collateral: u64,
    /// Returned to the owner: `p_pos + C - repay`.
    pub refund: u64,
    /// Written off the lender claim: `claim - repay`.
    pub shortfall: u64,
}

/// Settles one long with sale share `p_pos`, `claim = D_pos + accrued interest` and
/// collateral `C` (SPEC 7.4 phase A, step 4).
#[must_use]
pub fn settle_long(p_pos: u64, claim: u64, collateral: u64) -> LongSettlement {
    let funds = u128::from(p_pos).saturating_add(u128::from(collateral));
    let repay = u64::try_from(funds).map_or(claim, |funds| funds.min(claim));
    let from_proceeds = repay.min(p_pos);
    let from_collateral = repay.saturating_sub(from_proceeds);
    LongSettlement {
        repay,
        from_proceeds,
        from_collateral,
        refund: p_pos
            .saturating_sub(from_proceeds)
            .saturating_add(collateral.saturating_sub(from_collateral)),
        shortfall: claim.saturating_sub(repay),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::arithmetic_side_effects)]
    use super::*;
    use crate::math::fixed::Q64;

    fn px(bits: u128) -> Price {
        Price::from_bits(bits)
    }

    #[test]
    fn a_short_pays_the_larger_of_the_slow_price_and_its_floor() {
        let quarter = px(Q64 / 4);
        let half = px(Q64 / 2);
        // A floor at or below S adds nothing: the short pays floor(q * S).
        for floor in [px(0), px(Q64 / 8), quarter] {
            assert_eq!(
                settle_short(103, quarter, floor, 100),
                ShortSettlement {
                    market: 25,
                    excess: 0,
                    refund: 75
                }
            );
        }
        // A floor above S: the market part is still floor(q * S), the rest of floor(q * floor)
        // is the excess.
        assert_eq!(
            settle_short(103, quarter, half, 100),
            ShortSettlement {
                market: 25,
                excess: 26,
                refund: 49
            }
        );
        assert_eq!(
            settle_short(0, quarter, half, 100),
            ShortSettlement {
                market: 0,
                excess: 0,
                refund: 100
            }
        );
    }

    #[test]
    fn a_capped_payment_pays_the_market_part_before_the_excess() {
        let quarter = px(Q64 / 4);
        let half = px(Q64 / 2);
        // Owed 25 + 26. Holdings of 51 pay both exactly; one rao less comes off the excess.
        for (holdings, market, excess) in [(51, 25, 26), (50, 25, 25), (25, 25, 0), (24, 24, 0)] {
            assert_eq!(
                settle_short(103, quarter, half, holdings),
                ShortSettlement {
                    market,
                    excess,
                    refund: 0
                }
            );
        }
        // The split conserves the holdings at the extremes.
        for (q, slow, floor, holdings) in [
            (u64::MAX, Price::max_value(), Price::max_value(), u64::MAX),
            (u64::MAX, px(1), Price::max_value(), u64::MAX),
            (1, px(0), px(0), 0),
        ] {
            let s = settle_short(q, slow, floor, holdings);
            assert_eq!(
                u128::from(s.market) + u128::from(s.excess) + u128::from(s.refund),
                u128::from(holdings)
            );
        }
    }

    #[test]
    fn long_sale_shares_floor_and_leave_dust_below_the_position_count() {
        let positions = [3u64, 3, 1];
        let shares: u64 = positions.iter().map(|a| long_sale_share(100, *a, 7)).sum();
        assert_eq!(long_sale_share(100, 3, 7), 42);
        assert_eq!(100 - shares, 2);
        assert_eq!(long_sale_share(100, 3, 0), 0);
    }

    #[test]
    fn lender_is_repaid_from_proceeds_first_then_collateral() {
        let surplus = settle_long(120, 100, 30);
        assert_eq!(
            surplus,
            LongSettlement {
                repay: 100,
                from_proceeds: 100,
                from_collateral: 0,
                refund: 50,
                shortfall: 0
            }
        );
        let dips = settle_long(80, 100, 30);
        assert_eq!(
            dips,
            LongSettlement {
                repay: 100,
                from_proceeds: 80,
                from_collateral: 20,
                refund: 10,
                shortfall: 0
            }
        );
        let short = settle_long(60, 100, 30);
        assert_eq!(
            short,
            LongSettlement {
                repay: 90,
                from_proceeds: 60,
                from_collateral: 30,
                refund: 0,
                shortfall: 10
            }
        );
    }

    #[test]
    fn settlement_conserves_at_the_extremes() {
        for (p, claim, c) in [
            (u64::MAX, u64::MAX, u64::MAX),
            (0, 0, 0),
            (u64::MAX, 1, 0),
            (0, u64::MAX, 5),
        ] {
            let s = settle_long(p, claim, c);
            assert_eq!(
                u128::from(s.repay) + u128::from(s.shortfall),
                u128::from(claim)
            );
            assert_eq!(s.from_proceeds + s.from_collateral, s.repay);
            if p.checked_add(c).is_some() {
                assert_eq!(s.repay + s.refund, p + c);
            }
        }
    }
}
