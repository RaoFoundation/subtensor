//! The arithmetic of Liquidity Book, free of storage.
//!
//! The pool keeps its liquidity in bins. Bin `id` trades at one price,
//! `(1 + step / 10_000) ^ (id - CENTER)` tUSD per TAO, so inside a bin TAO and tUSD swap at
//! a constant price, with no slippage. A bin above the active bin holds TAO only, a bin below
//! it tUSD only, and the active bin may hold both. A swap that empties the active bin of
//! what it pays out moves on to the next bin with liquidity: that is the slippage.
//!
//! Prices here are tUSD per TAO scaled by [`P`] (1e18); the pallet's public prices are
//! scaled by [`PRICE_SCALE`] (1e9), as the canonical pool's were.

use sp_arithmetic::{Rounding, helpers_128bit::multiply_by_rational_with_rounding};

/// Fixed-point scale of prices that the pallet reports: `PRICE_SCALE` is one tUSD per TAO.
pub const PRICE_SCALE: u64 = 1_000_000_000;

/// Fixed-point scale of prices and fees inside the pool.
pub const P: u128 = 1_000_000_000_000_000_000;

/// The id of the bin whose price is one tUSD per TAO.
pub const CENTER: u32 = 1 << 23;

/// The farthest a bin may be from [`CENTER`]: prices far beyond any TAO price.
pub const MAX_DISTANCE: u32 = 1 << 20;

/// A fee is never above 10%.
pub const MAX_FEE: u128 = P / 10;

/// What the volatility accumulator adds for each bin that the price moved: as in Liquidity
/// Book, a bin counts 10_000.
pub const VOLATILITY_PER_BIN: u32 = 10_000;

/// Which asset a swap pays in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// tUSD in, TAO out: the price rises.
    TusdIn,
    /// TAO in, tUSD out: the price falls.
    TaoIn,
}

/// The reserves of the pool, or of a bin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reserves {
    pub tao: u64,
    pub tusd: u64,
}

impl Reserves {
    /// The reserve a swap on `side` pays into, and the one it pays out of.
    pub fn in_out(&self, side: Side) -> (u64, u64) {
        match side {
            Side::TusdIn => (self.tusd, self.tao),
            Side::TaoIn => (self.tao, self.tusd),
        }
    }
}

/// `a * b / c`, rounded as asked. `None` on a zero divisor or a result above `u128`.
pub fn mul_div(a: u128, b: u128, c: u128, rounding: Rounding) -> Option<u128> {
    if c == 0 {
        return None;
    }
    multiply_by_rational_with_rounding(a, b, c, rounding)
}

/// `base ^ exponent` in fixed point of scale [`P`], by squaring. Rounds each step down.
fn pow(base: u128, mut exponent: u32) -> Option<u128> {
    let mut result = P;
    let mut square = base;
    while exponent != 0 {
        if exponent & 1 == 1 {
            result = mul_div(result, square, P, Rounding::Down)?;
        }
        exponent >>= 1;
        if exponent != 0 {
            square = mul_div(square, square, P, Rounding::Down)?;
        }
    }
    Some(result)
}

/// The price of bin `id` for a bin step of `step` basis points, scaled by [`P`]. `None` for
/// a bin too far from [`CENTER`], or so far below it that its price rounds to zero.
pub fn price_of(id: u32, step: u16) -> Option<u128> {
    let base = P.checked_add(u128::from(step).checked_mul(P)?.checked_div(10_000)?)?;
    if id >= CENTER {
        let distance = id.checked_sub(CENTER)?;
        (distance <= MAX_DISTANCE).then_some(())?;
        pow(base, distance)
    } else {
        let distance = CENTER.checked_sub(id)?;
        (distance <= MAX_DISTANCE).then_some(())?;
        // Far enough below, the price rounds to nothing: no bin is there.
        mul_div(P, P, pow(base, distance)?, Rounding::Down).filter(|price| *price != 0)
    }
}

/// The bin whose price is closest below or at `price` (scale [`P`]). `None` for a price
/// beyond the bins.
pub fn id_of(price: u128, step: u16) -> Option<u32> {
    // Whether bin `id` is priced at or below `price`. A bin too far below the center to
    // price is; one too far above is not. The answer only turns once, from yes to no.
    let at_or_below = |id: u32| match price_of(id, step) {
        Some(bin) => bin <= price,
        None => id < CENTER,
    };
    let mut low = CENTER.checked_sub(MAX_DISTANCE)?;
    let mut high = CENTER.checked_add(MAX_DISTANCE)?;
    if !at_or_below(low) {
        return None;
    }
    while low < high {
        let middle = low.checked_add(high.checked_sub(low)?.checked_add(1)?.checked_div(2)?)?;
        if at_or_below(middle) {
            low = middle;
        } else {
            high = middle.checked_sub(1)?;
        }
    }
    // A price that no bin reaches has no bin.
    price_of(low, step)?;
    Some(low)
}

/// A price of scale [`PRICE_SCALE`] at the scale [`P`], and back.
pub fn to_internal(price: u64) -> Option<u128> {
    u128::from(price).checked_mul(P.checked_div(u128::from(PRICE_SCALE))?)
}

pub fn to_public(price: u128) -> u64 {
    let scaled = price
        .checked_div(P.checked_div(u128::from(PRICE_SCALE)).unwrap_or(1))
        .unwrap_or(0);
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

/// What `reserves` of a bin at `price` are worth in tUSD.
pub fn value(reserves: Reserves, price: u128) -> Option<u128> {
    mul_div(u128::from(reserves.tao), price, P, Rounding::Down)?
        .checked_add(u128::from(reserves.tusd))
}

/// The parameters of the fee, as Liquidity Book has them. Times are in blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeParams {
    /// The base fee is `base_factor * step * 1e10`, scale [`P`].
    pub base_factor: u32,
    /// Swaps closer together than this many blocks share the reference of the volatility.
    pub filter_period: u32,
    /// After this many blocks without a swap the volatility is forgotten.
    pub decay_period: u32,
    /// What part of the volatility, in basis points, a swap after the filter period keeps.
    pub reduction_factor: u32,
    /// The variable fee is `(volatility * step)^2 * variable_fee_control / 100`, scale [`P`].
    pub variable_fee_control: u32,
    /// The volatility accumulator stops here.
    pub max_volatility: u32,
}

/// The state of the volatility, as Liquidity Book keeps it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Volatility {
    /// The volatility accumulator: grows with each bin that the price crosses.
    pub accumulator: u32,
    /// What the accumulator starts from in this filter period.
    pub reference: u32,
    /// The active bin when the filter period began.
    pub id_reference: u32,
    /// The block of the last swap.
    pub updated_at: u32,
}

impl Volatility {
    /// The state at the start of a swap at block `now`, with `active` the active bin.
    pub fn started(mut self, params: &FeeParams, now: u32, active: u32) -> Self {
        let elapsed = now.saturating_sub(self.updated_at);
        if elapsed >= params.filter_period {
            self.id_reference = active;
            self.reference = if elapsed < params.decay_period {
                u32::try_from(
                    u64::from(self.accumulator)
                        .saturating_mul(u64::from(params.reduction_factor))
                        .checked_div(10_000)
                        .unwrap_or(0),
                )
                .unwrap_or(u32::MAX)
            } else {
                0
            };
        }
        self.updated_at = now;
        self
    }

    /// The accumulator once the price is at bin `active`.
    pub fn at(mut self, params: &FeeParams, active: u32) -> Self {
        let moved = active.abs_diff(self.id_reference);
        self.accumulator = self
            .reference
            .saturating_add(moved.saturating_mul(VOLATILITY_PER_BIN))
            .min(params.max_volatility);
        self
    }

    /// The fee now, scale [`P`]: the base fee and the variable fee, at most [`MAX_FEE`].
    pub fn fee(&self, params: &FeeParams, step: u16) -> u128 {
        let base = u128::from(params.base_factor)
            .saturating_mul(u128::from(step))
            .saturating_mul(10_000_000_000);
        let product = u128::from(self.accumulator).saturating_mul(u128::from(step));
        let variable = product
            .saturating_mul(product)
            .saturating_mul(u128::from(params.variable_fee_control))
            .saturating_add(99)
            .checked_div(100)
            .unwrap_or(0);
        base.saturating_add(variable).min(MAX_FEE)
    }
}

/// What one bin does with a swap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BinSwap {
    /// The input that the bin takes, its fee included.
    pub amount_in: u64,
    /// The part of `amount_in` that is the fee. It stays in the bin, for its providers.
    pub fee: u64,
    /// What the bin pays out.
    pub amount_out: u64,
    /// Whether the bin has nothing left of what the swap takes out.
    pub emptied: bool,
}

/// Swaps up to `amount_in` on `side` in a bin of `reserves` at `price`, with a fee of `fee`
/// (scale [`P`]). Rounds for the bin: what it pays down, what it takes up.
pub fn swap_in_bin(
    reserves: Reserves,
    price: u128,
    side: Side,
    amount_in: u64,
    fee: u128,
) -> Option<BinSwap> {
    let (_, reserve_out) = reserves.in_out(side);
    if reserve_out == 0 || amount_in == 0 {
        return Some(BinSwap {
            emptied: reserve_out == 0,
            ..Default::default()
        });
    }
    let kept = P.checked_sub(fee)?;
    // What, net of the fee, buys the whole reserve of the bin.
    let net_for_all = match side {
        Side::TusdIn => mul_div(u128::from(reserve_out), price, P, Rounding::Up)?,
        Side::TaoIn => mul_div(u128::from(reserve_out), P, price, Rounding::Up)?,
    };
    let gross_for_all = mul_div(net_for_all, P, kept, Rounding::Up)?;
    if u128::from(amount_in) >= gross_for_all {
        let amount_in = u64::try_from(gross_for_all).ok()?;
        let fee = u64::try_from(gross_for_all.checked_sub(net_for_all)?).ok()?;
        return Some(BinSwap {
            amount_in,
            fee,
            amount_out: reserve_out,
            emptied: true,
        });
    }
    let fee_paid = mul_div(u128::from(amount_in), fee, P, Rounding::Up)?;
    let net = u128::from(amount_in).checked_sub(fee_paid)?;
    let out = match side {
        Side::TusdIn => mul_div(net, P, price, Rounding::Down)?,
        Side::TaoIn => mul_div(net, price, P, Rounding::Down)?,
    };
    Some(BinSwap {
        amount_in,
        fee: u64::try_from(fee_paid).ok()?,
        amount_out: u64::try_from(out).ok()?.min(reserve_out),
        emptied: false,
    })
}

/// The shares that count in every bin besides those of its providers, against one tUSD
/// unit of value that counts besides its reserves: a bin is never priced on a handful of
/// shares. Without them, a provider alone in a bin could burn the bin down to one share
/// and lift its value, and the next deposit would round to that one share and lose up to
/// half of what it paid to the first. With them, what rounding can take from a deposit is
/// a millionth of a unit.
pub const VIRTUAL_SHARES: u128 = 1_000_000;

/// The shares that a deposit of `added` into a bin of `reserves` and `shares` at `price`
/// mints: its part of the bin's value, with the bin's virtual shares and value
/// ([`VIRTUAL_SHARES`]). The first deposit mints its value times [`VIRTUAL_SHARES`].
pub fn shares_for(reserves: Reserves, shares: u128, added: Reserves, price: u128) -> Option<u128> {
    let added_value = value(added, price)?;
    mul_div(
        added_value,
        shares.checked_add(VIRTUAL_SHARES)?,
        value(reserves, price)?.checked_add(1)?,
        Rounding::Down,
    )
}

/// What a deposit of at most `offered` costs in the active bin of `reserves`: the bin's own
/// mix of TAO and tUSD, so that a deposit cannot swap at the bin's price for free. An empty
/// bin takes any mix.
pub fn active_cost(reserves: Reserves, offered: Reserves) -> Option<Reserves> {
    match (reserves.tao, reserves.tusd) {
        (0, 0) => Some(offered),
        (0, _) => Some(Reserves {
            tao: 0,
            tusd: offered.tusd,
        }),
        (_, 0) => Some(Reserves {
            tao: offered.tao,
            tusd: 0,
        }),
        (tao, tusd) => {
            // The most of the bin's mix that the offer covers.
            let by_tao = mul_div(
                u128::from(offered.tao),
                u128::from(tusd),
                u128::from(tao),
                Rounding::Down,
            )?;
            if by_tao <= u128::from(offered.tusd) {
                Some(Reserves {
                    tao: offered.tao,
                    tusd: u64::try_from(by_tao).ok()?,
                })
            } else {
                let by_tusd = mul_div(
                    u128::from(offered.tusd),
                    u128::from(tao),
                    u128::from(tusd),
                    Rounding::Down,
                )?;
                Some(Reserves {
                    tao: u64::try_from(by_tusd).ok()?,
                    tusd: offered.tusd,
                })
            }
        }
    }
}

/// What `shares` of a bin of `reserves` and `total` shares redeem, with the bin's virtual
/// shares ([`VIRTUAL_SHARES`]). Rounds down. What the virtual shares keep goes with the
/// last share of the bin.
pub fn redemption(reserves: Reserves, total: u128, shares: u128) -> Option<Reserves> {
    let total = total.checked_add(VIRTUAL_SHARES)?;
    Some(Reserves {
        tao: u64::try_from(mul_div(
            u128::from(reserves.tao),
            shares,
            total,
            Rounding::Down,
        )?)
        .ok()?,
        tusd: u64::try_from(mul_div(
            u128::from(reserves.tusd),
            shares,
            total,
            Rounding::Down,
        )?)
        .ok()?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn a_bin_is_one_step_dearer_than_the_one_below() {
        assert_eq!(price_of(CENTER, 20), Some(P));
        let up = price_of(CENTER + 1, 20).unwrap();
        assert_eq!(up, P + P / 500);
        let down = price_of(CENTER - 1, 20).unwrap();
        assert_eq!(
            mul_div(down, up, P, Rounding::Up).unwrap() / 1_000,
            P / 1_000
        );
        // 300 dollars a TAO is some 2,854 bins of 0.2% above one dollar.
        let id = id_of(300 * P, 20).unwrap();
        assert!(price_of(id, 20).unwrap() <= 300 * P);
        assert!(price_of(id + 1, 20).unwrap() > 300 * P);
        assert_eq!(id - CENTER, 2_854);
    }

    #[test]
    fn a_swap_inside_a_bin_has_no_slippage() {
        let bin = Reserves {
            tao: 10 * 1_000_000_000,
            tusd: 0,
        };
        let price = 300 * P;
        let first = swap_in_bin(bin, price, Side::TusdIn, 300_000_000_000, 0).unwrap();
        assert_eq!(first.amount_out, 1_000_000_000);
        assert!(!first.emptied);
        // All of it: 3,000 tUSD and the fee buy the ten TAO, no more.
        let fee = P / 1_000 * 3;
        let all = swap_in_bin(bin, price, Side::TusdIn, u64::MAX / 2, fee).unwrap();
        assert!(all.emptied);
        assert_eq!(all.amount_out, bin.tao);
        assert!(all.amount_in > 3_000 * 1_000_000_000);
        assert_eq!(all.amount_in - all.fee, 3_000 * 1_000_000_000);
    }

    #[test]
    fn the_fee_grows_with_the_bins_that_the_price_crossed() {
        let params = FeeParams {
            base_factor: 15_000,
            filter_period: 3,
            decay_period: 50,
            reduction_factor: 5_000,
            variable_fee_control: 40_000,
            max_volatility: 350_000,
        };
        let start = Volatility::default().started(&params, 100, CENTER);
        assert_eq!(start.fee(&params, 20), 3 * P / 1_000);
        let moved = start.at(&params, CENTER + 10);
        assert!(moved.fee(&params, 20) > 3 * P / 1_000);
        // Soon after, the reference keeps half; long after, nothing.
        let soon = moved.started(&params, 110, CENTER + 10);
        assert_eq!(soon.reference, moved.accumulator / 2);
        let later = moved.started(&params, 1_000, CENTER + 10);
        assert_eq!(later.reference, 0);
    }
}
