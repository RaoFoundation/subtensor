// Balancer swap
//
// Unlike uniswap v2 or v3, it allows adding liquidity disproportionally to price. This is
// achieved by introducing the weights w1 and w2 so that w1 + w2 = 1. In these formulas x
// means base currency (alpha) and y means quote currency (tao). The w1 weight in the code
// below is referred as weight_base, and w2 as weight_quote. Because of the w1 + w2 = 1
// constraint, only weight_quote is stored, and weight_base is always calculated.
//
// The formulas used for pool operation are following:
//
// Price: p = (w1*y) / (w2*x)
//
// Reserve deltas / (or -1 * payouts) in swaps are computed by:
//
//   if ∆x is given (sell) ∆y = y * ((x / (x+∆x))^(w1/w2) - 1)
//   if ∆y is given (buy)  ∆x = x * ((y / (y+∆y))^(w2/w1) - 1)
//
// When swaps are executing the orders with slippage control, we need to know what amount
// we can swap before the price reaches the limit value of p':
//
//   If p' < p (sell): ∆x = x * ((p / p')^w2 - 1)
//   If p' < p (buy):  ∆y = y * ((p' / p)^w1 - 1)
//
// In order to initialize weights with existing reserve values and price:
//
//   w1 = px / (px + y)
//   w2 = y / (px + y)
//
// Weights are adjusted when some amounts are added to the reserves. This prevents price
// from changing.
//
//   new_w1 = p * (x + ∆x) / (p * (x + ∆x) + y + ∆y)
//   new_w2 = (y + ∆y) / (p * (x + ∆x) + y + ∆y)
//
// Weights are limited to stay within [0.1, 0.9] range to avoid precision issues in exponentiation.
// Practically, these limitations will not be achieved, but if they are, the swap will not allow injection
// that will push the weights out of this interval because we prefer chain and swap stability over success
// of a single injection. Currently, we only allow the protocol to inject disproportionally to price, and
// the amount of disproportion will not cause weigths to get far from 0.5.
//

use codec::{Decode, Encode, MaxEncodedLen};
use frame_support::pallet_prelude::*;
use safe_math::FixedExt;
use sp_arithmetic::Perquintill;
use sp_core::U256;
use sp_runtime::Saturating;
use substrate_fixed::types::U64F64;
use subtensor_macros::freeze_struct;

/// Fractional bits for internal fixed-point `U256` exponentiation (`Q96`, ~28.9 decimal digits).
const Q_BITS: u32 = 96;
/// `1.0` in `Q96`.
const ONE_Q96: u128 = 1u128 << Q_BITS;
/// `round(ln(2) * 2^96)`.
const LN2_Q96: u128 = 0xb172_17f7_d1cf_79ab_c9e3_b398;
/// `round(sqrt(2) * 2^96)`.
const SQRT2_Q96: u128 = 0x1_6a09_e667_f3bc_c908_b2fb_1367;
/// `0.5` in `Perquintill` parts.
const HALF_ACCURACY: u64 = ACCURACY / 2;
/// Exclusive upper bound for `Q96` values whose integer part fits in `u64` (`2^(64 + 96)`).
const MAX_Q96_EXCLUSIVE: U256 = U256([0, 0, 1u64 << 32, 0]);
/// Upper bound on `|pow_ratio_q96 - exact|` in `Q96` units across valid weights `[0.01, 0.99]`
/// and results up to `u64::MAX / ACCURACY` (`~18.45`). Rounding `e_q96` up by `2^17 = 131_072`
/// ULPs keeps rounding in the pool's favor (`<= 1` rao conservative slack), so `swap_out` does
/// not overpay and `try_get_base_needed_for_quote` does not under-floor.
const POW_ERR_Q96: u128 = 1u128 << 17;

#[inline]
fn u256_shl(v: U256, shift: u32) -> U256 {
    core::ops::Shl::shl(v, shift)
}

#[inline]
fn u256_shr(v: U256, shift: u32) -> U256 {
    core::ops::Shr::shr(v, shift)
}

/// Balancer implements all high complexity math for swap operations such as:
///   - Swapping x for y, which includes limit orders
///   - Adding and removing liquidity (including unbalanced)
///
/// Notation used in this file:
///   - x: Base reserve (alplha reserve)
///   - y: Quote reserve (tao reserve)
///   - ∆x: Alpha paid in/out
///   - ∆y: Tao paid in/out
///   - w1: Base weight (a.k.a weight_base)
///   - w2: Quote weight (a.k.a weight_quote)
#[freeze_struct("33a4fb0774da77c7")]
#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
pub struct Balancer {
    quote: Perquintill,
}

/// Accuracy matches to 18 decimal digits used to represent weights
pub const ACCURACY: u64 = 1_000_000_000_000_000_000_u64;
/// Lower imit of weights is 0.01
pub const MIN_WEIGHT: Perquintill = Perquintill::from_parts(ACCURACY / 100);
/// 1.0 in Perquintill
pub const ONE: Perquintill = Perquintill::from_parts(ACCURACY);

#[derive(Debug)]
pub enum BalancerError {
    /// The provided weight value is out of range
    InvalidValue,
}

impl Default for Balancer {
    /// The default value of weights is 0.5 for pool initialization
    fn default() -> Self {
        Self {
            quote: Perquintill::from_rational(1u128, 2u128),
        }
    }
}

impl Balancer {
    /// Creates a new instance of balancer with a given quote weight
    pub fn new(quote: Perquintill) -> Result<Self, BalancerError> {
        if Self::check_constraints(quote) {
            Ok(Balancer { quote })
        } else {
            Err(BalancerError::InvalidValue)
        }
    }

    /// Constraints limit balancer weights within certain range of values:
    ///   - Both weights are above minimum
    ///   - Sum of weights is equal to 1.0
    fn check_constraints(quote: Perquintill) -> bool {
        let base = ONE.saturating_sub(quote);
        (base >= MIN_WEIGHT) && (quote >= MIN_WEIGHT)
    }

    /// We store quote weight as Perquintill
    pub fn get_quote_weight(&self) -> Perquintill {
        self.quote
    }

    /// Base weight is calculated as 1.0 - quote_weight
    pub fn get_base_weight(&self) -> Perquintill {
        ONE.saturating_sub(self.quote)
    }

    pub(crate) fn is_equal_weight(&self) -> bool {
        self.quote.deconstruct() == HALF_ACCURACY
    }

    /// Sets quote currency weight in the balancer.
    /// Because sum of weights is always 1.0, there is no need to
    /// store base currency weight
    pub fn set_quote_weight(&mut self, new_value: Perquintill) -> Result<(), BalancerError> {
        if Self::check_constraints(new_value) {
            self.quote = new_value;
            Ok(())
        } else {
            Err(BalancerError::InvalidValue)
        }
    }

    /// Computes `|ln(num / den)|` in `Q96` and whether `num < den` (negative sign).
    /// Reduces `hi / lo` to `m in [sqrt(1/2), sqrt(2)]` and evaluates `2 * atanh((m - 1)/(m + 1))`.
    fn ln_ratio_q96(num: u128, den: u128) -> (bool, U256) {
        if num == den {
            return (false, U256::zero());
        }
        let (neg, hi, lo) = if num < den {
            (true, den, num)
        } else {
            (false, num, den)
        };

        let hb = 128u32.saturating_sub(hi.leading_zeros());
        let lb = 128u32.saturating_sub(lo.leading_zeros());
        let mut k = hb.saturating_sub(lb);
        if hi < lo.wrapping_shl(k) {
            k = k.saturating_sub(1);
        }

        let num_u = U256::from(hi);
        let mut den_u = u256_shl(U256::from(lo), k);
        if u256_shl(num_u, Q_BITS) > den_u.saturating_mul(U256::from(SQRT2_Q96)) {
            den_u = u256_shl(den_u, 1);
            k = k.saturating_add(1);
        }

        let (u_neg, diff) = if num_u >= den_u {
            (false, num_u.saturating_sub(den_u))
        } else {
            (true, den_u.saturating_sub(num_u))
        };
        let u = u256_shl(diff, Q_BITS)
            .checked_div(num_u.saturating_add(den_u))
            .unwrap_or_else(U256::zero);
        let u2 = u256_shr(u.saturating_mul(u), Q_BITS);

        let mut term = u;
        let mut sum = u;
        let mut denom = 3u64;
        while !term.is_zero() {
            term = u256_shr(term.saturating_mul(u2), Q_BITS);
            let add = term
                .checked_div(U256::from(denom))
                .unwrap_or_else(U256::zero);
            if add.is_zero() {
                break;
            }
            sum = sum.saturating_add(add);
            denom = denom.saturating_add(2);
        }
        let ln_m = u256_shl(sum, 1);
        let k_ln2 = U256::from(k).saturating_mul(U256::from(LN2_Q96));
        let ln_abs = if u_neg {
            k_ln2.saturating_sub(ln_m)
        } else {
            k_ln2.saturating_add(ln_m)
        };
        (neg, ln_abs)
    }

    /// Computes `exp(-z)` if `neg` else `exp(+z)` in `Q96`, returning `None` if `>= 2^64`.
    fn exp_q96(neg: bool, z: U256) -> Option<U256> {
        let ln2 = U256::from(LN2_Q96);
        if neg {
            if z >= ln2.saturating_mul(U256::from(Q_BITS.saturating_add(2))) {
                return Some(U256::zero());
            }
        } else if z >= ln2.saturating_mul(U256::from(64u32)) {
            return None;
        }

        let mut k = u32::try_from(z.checked_div(ln2).unwrap_or_else(U256::zero)).unwrap_or(0);
        let rem = z.saturating_sub(ln2.saturating_mul(U256::from(k)));
        let (r_neg, r) = if rem > u256_shr(ln2, 1) {
            k = k.saturating_add(1);
            (!neg, ln2.saturating_sub(rem))
        } else {
            (neg, rem)
        };

        // Halve 4 times so `|r_s| <= ln(2) / 32 < 0.0217`, converging in <= 13 terms.
        let r_s = u256_shr(r, 4);
        let one = U256::from(ONE_Q96);
        let mut val = one;
        let mut term = one;
        for n in 1u64..=32 {
            term = u256_shr(term.saturating_mul(r_s), Q_BITS)
                .checked_div(U256::from(n))
                .unwrap_or_else(U256::zero);
            if term.is_zero() {
                break;
            }
            if r_neg && (n & 1) == 1 {
                val = val.saturating_sub(term);
            } else {
                val = val.saturating_add(term);
            }
        }
        for _ in 0..4 {
            val = u256_shr(val.saturating_mul(val), Q_BITS);
        }

        if neg {
            Some(u256_shr(val, k))
        } else {
            let shifted = u256_shl(val, k);
            (shifted < MAX_Q96_EXCLUSIVE).then_some(shifted)
        }
    }

    /// Computes `(num / den)^(exp_num / exp_den)` in `Q96` (`U256`, 96 fractional bits).
    /// Returns `None` if `den == 0`, `exp_den == 0`, or the result does not fit in `U64F64`.
    fn pow_ratio_q96(num: u128, den: u128, exp_num: u64, exp_den: u64) -> Option<U256> {
        if den == 0 || exp_den == 0 {
            return None;
        }
        if num == 0 {
            return Some(U256::zero());
        }
        if num == den || exp_num == 0 {
            return Some(U256::from(ONE_Q96));
        }
        if exp_num == exp_den {
            let q = u256_shl(U256::from(num), Q_BITS).checked_div(U256::from(den))?;
            return (q < MAX_Q96_EXCLUSIVE).then_some(q);
        }

        let (neg, ln_abs) = Self::ln_ratio_q96(num, den);
        let z = ln_abs
            .saturating_mul(U256::from(exp_num))
            .checked_div(U256::from(exp_den))?;
        Self::exp_q96(neg, z)
    }

    /// Converts a `Q96` value to `1e18`-scaled `u64`, returning `None` if it exceeds `u64::MAX`.
    fn q96_to_e18(q96: U256) -> Option<u64> {
        let e18 = u256_shr(q96.saturating_mul(U256::from(ACCURACY)), Q_BITS);
        u64::try_from(e18).ok()
    }

    /// [`Self::try_exp_scaled`], or zero when the power does not fit. Callers that must
    /// not treat that overflow as a real zero use [`Self::try_exp_scaled`].
    fn exp_scaled(&self, x: u64, dx: i128, base_quote: bool) -> U64F64 {
        self.try_exp_scaled(x, dx, base_quote)
            .unwrap_or(U64F64::saturating_from_num(0))
    }

    /// If base_quote is true, calculate (x / (x + ∆x))^(weight_base / weight_quote),
    /// otherwise, calculate (x / (x + ∆x))^(weight_quote / weight_base).
    ///
    /// `None` when the power does not fit in the fixed-point result. A reserve of zero
    /// (`x + ∆x == 0`) is `Some(0)`, not an overflow.
    ///
    /// Note: ∆x may be negative
    fn try_exp_scaled(&self, x: u64, dx: i128, base_quote: bool) -> Option<U64F64> {
        if dx == 0 {
            return Some(U64F64::saturating_from_num(1));
        }
        let x_plus_dx: u128 = if dx > 0 {
            u128::from(x).saturating_add(dx.unsigned_abs())
        } else {
            u128::from(x).saturating_sub(dx.unsigned_abs())
        };

        if x_plus_dx == 0 {
            return Some(U64F64::saturating_from_num(0));
        }
        let w1 = self.get_base_weight().deconstruct();
        let w2 = self.get_quote_weight().deconstruct();
        let (exp_num, exp_den) = if base_quote { (w1, w2) } else { (w2, w1) };

        let q96 = Self::pow_ratio_q96(u128::from(x), x_plus_dx, exp_num, exp_den)?;
        Self::q96_to_e18(q96)?;
        let result =
            U64F64::from_bits(u128::try_from(u256_shr(q96, Q_BITS.saturating_sub(64))).ok()?);
        Some(if dx >= 0 {
            result.min(U64F64::from_num(1))
        } else {
            result
        })
    }

    /// Computes `reserve_out * (1 - (reserve_in / (reserve_in + delta_in))^exp)` truncated to `u64`.
    /// Uses exact `u128` constant-product floor arithmetic when `w_base == w_quote == 0.5`.
    /// Otherwise evaluates `Q96` and rounds the power up by [`POW_ERR_Q96`] so rounding favors the
    /// pool (the pool keeps at most 1 rao of dust): `exact_floor.saturating_sub(1) <= out <= exact_floor`,
    /// preserving the pool invariant unconditionally.
    pub(crate) fn swap_out(
        &self,
        reserve_in: u64,
        reserve_out: u64,
        delta_in: u64,
        base_quote: bool,
    ) -> u64 {
        if delta_in == 0 || reserve_out == 0 {
            return 0;
        }
        if reserve_in == 0 {
            return reserve_out;
        }
        if self.is_equal_weight() {
            let num = u128::from(reserve_out).saturating_mul(u128::from(delta_in));
            let den = u128::from(reserve_in).saturating_add(u128::from(delta_in));
            return num
                .checked_div(den)
                .and_then(|q| u64::try_from(q).ok())
                .unwrap_or(0);
        }
        let w2 = self.get_quote_weight().deconstruct();
        let w1 = self.get_base_weight().deconstruct();
        let (exp_num, exp_den) = if base_quote { (w1, w2) } else { (w2, w1) };
        let one = U256::from(ONE_Q96);
        let e_q96 = Self::pow_ratio_q96(
            u128::from(reserve_in),
            u128::from(reserve_in).saturating_add(u128::from(delta_in)),
            exp_num,
            exp_den,
        )
        .unwrap_or_else(U256::zero)
        .saturating_add(U256::from(POW_ERR_Q96))
        .min(one);
        u64::try_from(u256_shr(
            U256::from(reserve_out).saturating_mul(one.saturating_sub(e_q96)),
            Q_BITS,
        ))
        .unwrap_or(reserve_out)
    }

    /// Calculates exponent of (x / (x + ∆x)) ^ (w_base/w_quote)
    /// This method is used in sell swaps
    /// (∆x is given by user, ∆y is paid out by the pool)
    pub fn exp_base_quote(&self, x: u64, dx: u64) -> U64F64 {
        self.exp_scaled(x, dx as i128, true)
    }

    /// Calculates exponent of (y / (y + ∆y)) ^ (w_quote/w_base)
    /// This method is used in buy swaps
    /// (∆y is given by user, ∆x is paid out by the pool)
    pub fn exp_quote_base(&self, y: u64, dy: u64) -> U64F64 {
        self.exp_scaled(y, dy as i128, false)
    }

    /// [`Self::exp_base_quote`], or `None` when the power does not fit. A caller that must
    /// not read that overflow as a real zero uses this form.
    pub fn try_exp_base_quote(&self, x: u64, dx: u64) -> Option<U64F64> {
        self.try_exp_scaled(x, dx as i128, true)
    }

    /// [`Self::exp_quote_base`], or `None` when the power does not fit. A caller that must
    /// not read that overflow as a real zero uses this form.
    pub fn try_exp_quote_base(&self, y: u64, dy: u64) -> Option<U64F64> {
        self.try_exp_scaled(y, dy as i128, false)
    }

    /// Calculates price as (w1/w2) * (y/x), where
    ///   - w1 is base weight
    ///   - w2 is quote weight
    ///   - x is base reserve
    ///   - y is quote reserve
    pub fn calculate_price(&self, x: u64, y: u64) -> U64F64 {
        if x == 0 {
            return if y == 0 {
                U64F64::from_num(0)
            } else {
                U64F64::from_bits(u128::MAX)
            };
        }

        let w2_fixed = U64F64::saturating_from_num(self.get_quote_weight().deconstruct());
        let w1_fixed = U64F64::saturating_from_num(self.get_base_weight().deconstruct());
        let x_fixed = U64F64::saturating_from_num(x);
        let y_fixed = U64F64::saturating_from_num(y);
        w1_fixed
            .safe_div(w2_fixed)
            .saturating_mul(y_fixed.safe_div(x_fixed))
    }

    /// Multiply a u128 value by a Perquintill with u128 result rounded to the
    /// nearest integer
    fn mul_perquintill_round(p: Perquintill, value: u128) -> u128 {
        let parts = p.deconstruct() as u128;
        let acc = ACCURACY as u128;

        let num = U256::from(value).saturating_mul(U256::from(parts));
        let den = U256::from(acc);

        // Add 0.5 before integer division to achieve rounding to the nearest
        // integer
        let zero = U256::from(0);
        let res = num
            .saturating_add(den.checked_div(U256::from(2u8)).unwrap_or(zero))
            .checked_div(den)
            .unwrap_or(zero);
        res.min(U256::from(u128::MAX))
            .try_into()
            .unwrap_or_default()
    }

    /// When liquidity is added to balancer swap, it may be added with arbitrary proportion,
    /// not necessarily in the proportion of price, like with uniswap v2 or v3. In order to
    /// stay within balancer pool invariant, the weights need to be updated. Invariant:
    ///
    ///   L = x ^ weight_base * y ^ weight_quote
    ///
    /// Note that weights must remain within the proper range (both be above MIN_WEIGHT),
    /// so only reasonably small disproportions of updates are appropriate.
    pub fn update_weights_for_added_liquidity(
        &mut self,
        tao_reserve: u64,
        alpha_reserve: u64,
        tao_delta: u64,
        alpha_delta: u64,
    ) -> Result<(), BalancerError> {
        // Calculate new to-be reserves (do not update here)
        let tao_reserve_u128 = u64::from(tao_reserve) as u128;
        let alpha_reserve_u128 = u64::from(alpha_reserve) as u128;
        let tao_delta_u128 = u64::from(tao_delta) as u128;
        let alpha_delta_u128 = u64::from(alpha_delta) as u128;
        let new_tao_reserve_u128 = tao_reserve_u128.saturating_add(tao_delta_u128);
        let new_alpha_reserve_u128 = alpha_reserve_u128.saturating_add(alpha_delta_u128);

        // Calculate new weights
        let quantity_1: u128 = Self::mul_perquintill_round(
            self.get_base_weight(),
            tao_reserve_u128.saturating_mul(new_alpha_reserve_u128),
        );
        let quantity_2: u128 = Self::mul_perquintill_round(
            self.get_quote_weight(),
            alpha_reserve_u128.saturating_mul(new_tao_reserve_u128),
        );
        let q_sum = quantity_1.saturating_add(quantity_2);

        // Calculate new reserve weights
        let new_reserve_weight = if q_sum != 0 {
            // Both TAO and Alpha are non-zero, normal case
            Perquintill::from_rational(quantity_2, q_sum)
        } else {
            // Either TAO or Alpha reserve were and/or remain zero => Initialize weights to 0.5
            Perquintill::from_rational(1u128, 2u128)
        };

        self.set_quote_weight(new_reserve_weight)
    }

    fn delta_in_for_price(
        high_price: U64F64,
        low_price: U64F64,
        weight: Perquintill,
        reserve: u64,
    ) -> u64 {
        let low_bits = low_price.to_bits();
        let high_bits = high_price.to_bits();
        if reserve == 0 || low_bits == 0 || high_bits <= low_bits {
            return 0;
        }
        let e18 = if weight.deconstruct() == HALF_ACCURACY {
            // Exact floor(sqrt(high / low) * 10^18), capped at u64::MAX to match
            // the 18-decimal exponent range.
            // Max product: u128::MAX * 10^36 < 3.5e74 < U256::MAX (~1.15e77).
            const E36: u128 = 1_000_000_000_000_000_000_000_000_000_000_000_000;
            let ratio_e36 = U256::from(high_bits)
                .saturating_mul(U256::from(E36))
                .checked_div(U256::from(low_bits))
                .unwrap_or_default();
            u64::try_from(ratio_e36.integer_sqrt()).unwrap_or(u64::MAX)
        } else {
            Self::pow_ratio_q96(high_bits, low_bits, weight.deconstruct(), ACCURACY)
                .and_then(Self::q96_to_e18)
                .unwrap_or(u64::MAX)
        };
        let exp_bits = u128::from(e18)
            .wrapping_shl(64)
            .checked_div(u128::from(ACCURACY))
            .unwrap_or(0);
        U64F64::saturating_from_num(reserve)
            .saturating_mul(U64F64::from_bits(exp_bits).saturating_sub(U64F64::from_num(1)))
            .saturating_to_num::<u64>()
    }

    /// Calculates quote delta needed to reach the price up when buying.
    ///
    /// Formula is:
    ///   ∆y = y * ((price_new / price)^weight_base - 1)
    /// price_new >= price
    pub fn calculate_quote_delta_in(
        &self,
        current_price: U64F64,
        target_price: U64F64,
        reserve: u64,
    ) -> u64 {
        Self::delta_in_for_price(target_price, current_price, self.get_base_weight(), reserve)
    }

    /// Calculates base delta needed to reach the price down when selling.
    ///
    /// Formula is:
    ///   ∆x = x * ((price / price_new)^weight_quote - 1)
    /// price_new <= price
    pub fn calculate_base_delta_in(
        &self,
        current_price: U64F64,
        target_price: U64F64,
        reserve: u64,
    ) -> u64 {
        Self::delta_in_for_price(
            current_price,
            target_price,
            self.get_quote_weight(),
            reserve,
        )
    }

    /// [`Self::try_get_base_needed_for_quote`], or zero when the power does not fit.
    /// Callers that must not treat that overflow as a real zero use the try form.
    pub fn get_base_needed_for_quote(
        &self,
        tao_reserve: u64,
        alpha_reserve: u64,
        delta_tao: u64,
    ) -> u64 {
        self.try_get_base_needed_for_quote(tao_reserve, alpha_reserve, delta_tao)
            .unwrap_or(0)
    }

    /// The alpha that needs to be sold to get `delta_tao` out of the pool.
    /// `None` when the power does not fit. A result of `Some(0)` is a real zero.
    /// Uses exact `u128` floor when `w_base == w_quote == 0.5`; otherwise rounds the `Q96` power
    /// up by [`POW_ERR_Q96`] so rounding favors the pool (`exact_floor <= needed <= exact_floor + 1`),
    /// ensuring callers that add 1 rao always reach at least `ceil(exact)`.
    pub fn try_get_base_needed_for_quote(
        &self,
        tao_reserve: u64,
        alpha_reserve: u64,
        delta_tao: u64,
    ) -> Option<u64> {
        if delta_tao == 0 || delta_tao >= tao_reserve {
            return Some(0);
        }
        let remaining = tao_reserve.saturating_sub(delta_tao);
        if self.is_equal_weight() {
            let scaled = u128::from(tao_reserve)
                .saturating_mul(u128::from(ACCURACY))
                .checked_div(u128::from(remaining))?;
            if scaled > u128::from(u64::MAX) {
                return None;
            }
            let num = u128::from(alpha_reserve).saturating_mul(u128::from(delta_tao));
            let den = u128::from(remaining);
            return u64::try_from(num.checked_div(den)?).ok();
        }
        let w2 = self.get_quote_weight().deconstruct();
        let w1 = self.get_base_weight().deconstruct();
        let e_q96 = Self::pow_ratio_q96(u128::from(tao_reserve), u128::from(remaining), w2, w1)?;
        Self::q96_to_e18(e_q96)?;
        let one = U256::from(ONE_Q96);
        let e_upper = e_q96.saturating_add(U256::from(POW_ERR_Q96));
        let delta = u256_shr(
            U256::from(alpha_reserve).saturating_mul(e_upper.saturating_sub(one)),
            Q_BITS,
        );
        u64::try_from(delta).ok()
    }
}

// cargo test --package pallet-subtensor-swap --lib -- pallet::balancer::tests --nocapture
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
#[cfg(feature = "std")]
mod tests {
    use crate::pallet::Balancer;
    use crate::pallet::balancer::*;
    use approx::assert_abs_diff_eq;
    use sp_arithmetic::Perquintill;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    // Helper: convert Perquintill to f64 for comparison
    fn perquintill_to_f64(p: Perquintill) -> f64 {
        let parts = p.deconstruct() as f64;
        parts / ACCURACY as f64
    }

    // Helper: convert U64F64 to f64 for comparison
    fn f(v: U64F64) -> f64 {
        v.to_num::<f64>()
    }

    fn assert_no_panic<R, F>(label: &str, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| panic!("{label} panicked"))
    }

    #[test]
    fn test_balancer_rejects_invalid_boundary_weights_without_panicking() {
        [
            Perquintill::zero(),
            Perquintill::from_parts(1),
            MIN_WEIGHT.saturating_sub(Perquintill::from_parts(1)),
            ONE.saturating_sub(MIN_WEIGHT)
                .saturating_add(Perquintill::from_parts(1)),
            ONE,
        ]
        .into_iter()
        .for_each(|quote| {
            assert_no_panic("Balancer::new invalid boundary weight", || {
                assert!(Balancer::new(quote).is_err());
            });
        });

        let mut balancer = Balancer::default();
        assert_no_panic("Balancer::set_quote_weight invalid boundary weight", || {
            assert!(balancer.set_quote_weight(Perquintill::zero()).is_err());
        });
        assert_eq!(
            balancer.get_quote_weight(),
            Perquintill::from_rational(1u128, 2u128)
        );
    }

    #[test]
    fn test_balancer_extreme_exp_inputs_do_not_panic() {
        let weights = [
            MIN_WEIGHT,
            Perquintill::from_rational(1u128, 2u128),
            ONE.saturating_sub(MIN_WEIGHT),
        ];
        let inputs = [
            (0u64, 0u64),
            (0u64, 1u64),
            (1u64, 0u64),
            (1u64, 1u64),
            (1u64, u64::MAX),
            (u64::MAX, 0u64),
            (u64::MAX, 1u64),
            (u64::MAX, u64::MAX),
        ];

        for quote in weights {
            let balancer = Balancer::new(quote).unwrap();
            for (reserve, delta) in inputs {
                assert_no_panic("exp_base_quote extreme input", || {
                    let _ = balancer.exp_base_quote(reserve, delta);
                });
                assert_no_panic("exp_quote_base extreme input", || {
                    let _ = balancer.exp_quote_base(reserve, delta);
                });
                assert_no_panic("exp_scaled negative extreme input", || {
                    let _ = balancer.exp_scaled(reserve, -(delta as i128), true);
                    let _ = balancer.exp_scaled(reserve, -(delta as i128), false);
                });
            }
        }
    }

    #[test]
    fn test_balancer_price_and_limit_delta_corner_cases_do_not_panic() {
        let balancer = Balancer::new(MIN_WEIGHT).unwrap();
        let prices = [
            U64F64::from_num(0),
            U64F64::from_num(1),
            U64F64::from_num(u64::MAX),
        ];
        let reserves = [0u64, 1u64, u64::MAX];

        for x in reserves {
            for y in reserves {
                assert_no_panic("calculate_price corner reserves", || {
                    let _ = balancer.calculate_price(x, y);
                });
            }
        }

        for current_price in prices {
            for target_price in prices {
                for reserve in reserves {
                    assert_no_panic("calculate_quote_delta_in corner input", || {
                        let _ =
                            balancer.calculate_quote_delta_in(current_price, target_price, reserve);
                    });
                    assert_no_panic("calculate_base_delta_in corner input", || {
                        let _ =
                            balancer.calculate_base_delta_in(current_price, target_price, reserve);
                    });
                }
            }
        }
    }

    #[test]
    fn test_balancer_liquidity_weight_update_extremes_do_not_panic() {
        let inputs = [
            (0u64, 0u64, 0u64, 0u64),
            (0u64, 0u64, u64::MAX, u64::MAX),
            (0u64, u64::MAX, u64::MAX, 0u64),
            (u64::MAX, 0u64, 0u64, u64::MAX),
            (u64::MAX, u64::MAX, u64::MAX, u64::MAX),
            (1u64, u64::MAX, u64::MAX, 1u64),
            (u64::MAX, 1u64, 1u64, u64::MAX),
        ];

        for (tao_reserve, alpha_reserve, tao_delta, alpha_delta) in inputs {
            let mut balancer = Balancer::default();
            assert_no_panic("update_weights_for_added_liquidity extreme input", || {
                let _ = balancer.update_weights_for_added_liquidity(
                    tao_reserve,
                    alpha_reserve,
                    tao_delta,
                    alpha_delta,
                );
            });
        }
    }

    #[test]
    fn test_balancer_base_needed_for_quote_extremes_do_not_panic() {
        let balancer = Balancer::new(ONE.saturating_sub(MIN_WEIGHT)).unwrap();
        let inputs = [
            (0u64, 0u64, 0u64),
            (0u64, 1u64, 1u64),
            (1u64, 0u64, 1u64),
            (1u64, 1u64, 0u64),
            (1u64, 1u64, 1u64),
            (1u64, 1u64, u64::MAX),
            (u64::MAX, u64::MAX, 0u64),
            (u64::MAX, u64::MAX, u64::MAX),
        ];

        for (tao_reserve, alpha_reserve, delta_tao) in inputs {
            assert_no_panic("get_base_needed_for_quote extreme input", || {
                let _ = balancer.get_base_needed_for_quote(tao_reserve, alpha_reserve, delta_tao);
            });
        }
    }

    #[test]
    fn test_pow_ratio_q96_internal_paths_do_not_panic() {
        let base_num = 999_999_937u128;
        let base_den = 1_000_000_003u128;
        let cases = [
            (1024u64, 1u64, "power-of-two numerator"),
            (999u64, 1024u64, "power-of-two denominator"),
            (1025u64, 1u64, "large integer exponent"),
            (999u64, 1025u64, "fractional exponent near 1"),
            (2048u64, 4096u64, "reducible fraction"),
        ];

        for (exp_num, exp_den, label) in cases {
            let result = assert_no_panic(label, || {
                Balancer::pow_ratio_q96(base_num, base_den, exp_num, exp_den)
            });
            assert!(result.is_some(), "{label} should produce a result");
        }
    }

    #[test]
    fn test_balancer_near_equal_weights_with_tiny_delta_do_not_panic() {
        let weights = [
            Perquintill::from_parts(500_000_000_500_000_000),
            Perquintill::from_parts(499_999_999_500_000_000),
            Perquintill::from_parts(500_000_000_000_500_000),
            Perquintill::from_parts(499_999_999_999_500_000),
        ];
        let reserve = 21_000_000_000_000_000u64;
        let tiny_deltas = [1u64, 100u64, 100_000u64];

        for quote in weights {
            let balancer = Balancer::new(quote).unwrap();
            for delta in tiny_deltas {
                assert_no_panic("near-equal exp_base_quote tiny delta", || {
                    let e = balancer.exp_base_quote(reserve, delta);
                    assert!(e <= U64F64::from_num(1));
                    assert!(e > U64F64::from_num(0));
                });
                assert_no_panic("near-equal exp_quote_base tiny delta", || {
                    let e = balancer.exp_quote_base(reserve, delta);
                    assert!(e <= U64F64::from_num(1));
                    assert!(e > U64F64::from_num(0));
                });
            }
        }
    }

    #[test]
    fn test_balancer_log_normalization_reserve_shapes_do_not_panic() {
        let balancer = Balancer::new(Perquintill::from_parts(500_000_000_500_000_000)).unwrap();
        let reserves = [
            (1u64 << 42) - 1,
            1u64 << 42,
            (1u64 << 42) + 1,
            ((1u64 << 42) + (1u64 << 41)) - 1,
            (1u64 << 42) + (1u64 << 41),
            ((1u64 << 42) + (1u64 << 41)) + 1,
        ];

        for reserve in reserves {
            for delta in [1u64, reserve / 1_000, reserve / 2] {
                assert_no_panic("log-normalization exp_base_quote", || {
                    let e = balancer.exp_base_quote(reserve, delta);
                    assert!(e <= U64F64::from_num(1));
                });
                assert_no_panic("log-normalization exp_quote_base", || {
                    let e = balancer.exp_quote_base(reserve, delta);
                    assert!(e <= U64F64::from_num(1));
                });
            }
        }
    }

    #[test]
    fn test_perquintill_power() {
        let x = 21_000_000_000_000_000u128;
        let delta = 7_000_000_000_000_000u128;
        let w1 = 600_000_000_000_000_000u64;
        let w2 = 400_000_000_000_000_000u64;
        assert_eq!(w1 + w2, ACCURACY);

        let q96 = Balancer::pow_ratio_q96(x, x + delta, w1, w2).expect("q96 result");
        let perquintill_result =
            u64::try_from((q96 * U256::from(ACCURACY)) >> Q_BITS).expect("fits u64");
        assert_eq!(perquintill_result, 649_519_052_838_328_985u64);
    }

    /// Validate realistic values that can be calculated with f64 precision
    #[test]
    fn test_exp_base_quote_happy_path() {
        // Outer test cases: w_quote
        [
            Perquintill::from_rational(500_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(500_000_000_001_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(499_999_999_999_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(500_000_000_100_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(500_000_001_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(500_000_010_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(500_000_100_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(500_001_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(500_010_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(500_100_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(501_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(510_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(100_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(100_000_000_001_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(200_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(300_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(400_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(600_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(700_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(800_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(899_999_999_999_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(900_000_000_000_u128, 1_000_000_000_000_u128),
            Perquintill::from_rational(
                102_337_248_363_782_924_u128,
                1_000_000_000_000_000_000_u128,
            ),
        ]
        .into_iter()
        .for_each(|w_quote| {
            // Inner test cases: y, x, ∆x
            [
                (1_000_u64, 1_000_u64, 0_u64),
                (1_000_u64, 1_000_u64, 1_u64),
                (1_500_u64, 1_000_u64, 1_u64),
                (
                    1_000_000_000_000_u64,
                    100_000_000_000_000_u64,
                    100_000_000_u64,
                ),
                (
                    1_000_000_000_000_u64,
                    100_000_000_000_000_u64,
                    100_000_000_u64,
                ),
                (
                    100_000_000_000_u64,
                    100_000_000_000_000_u64,
                    100_000_000_u64,
                ),
                (100_000_000_000_u64, 100_000_000_000_000_u64, 1_000_000_u64),
                (
                    100_000_000_000_u64,
                    100_000_000_000_000_u64,
                    1_000_000_000_000_u64,
                ),
                (
                    1_000_000_000_u64,
                    100_000_000_000_000_u64,
                    1_000_000_000_000_u64,
                ),
                (
                    1_000_000_u64,
                    100_000_000_000_000_u64,
                    1_000_000_000_000_u64,
                ),
                (1_000_u64, 100_000_000_000_000_u64, 1_000_000_000_000_u64),
                (1_000_u64, 100_000_000_000_000_u64, 1_000_000_000_u64),
                (1_000_u64, 100_000_000_000_000_u64, 1_000_000_u64),
                (1_000_u64, 100_000_000_000_000_u64, 1_000_u64),
                (1_000_u64, 100_000_000_000_000_u64, 100_000_000_000_000_u64),
                (10_u64, 100_000_000_000_000_u64, 100_000_000_000_000_u64),
                // Extreme values of ∆x for small x
                (1_000_000_000_u64, 4_000_000_000_u64, 1_000_000_000_000_u64),
                (1_000_000_000_000_u64, 1_000_u64, 1_000_000_000_000_u64),
                (
                    5_628_038_062_729_553_u64,
                    400_775_553_u64,
                    14_446_633_907_665_582_u64,
                ),
                (
                    5_600_000_000_000_000_u64,
                    400_000_000_u64,
                    14_000_000_000_000_000_u64,
                ),
            ]
            .into_iter()
            .for_each(|(y, x, dx)| {
                let bal = Balancer::new(w_quote).unwrap();
                let e1 = bal.exp_base_quote(x, dx);
                let e2 = bal.exp_quote_base(x, dx);
                let one = U64F64::from_num(1);
                let y_fixed = U64F64::from_num(y);
                let dy1 = y_fixed * (one - e1);
                let dy2 = y_fixed * (one - e2);

                if dx > x.saturating_mul(1_000) {
                    assert!(e1 <= one);
                    assert!(e2 <= one);
                    return;
                }

                let w1 = perquintill_to_f64(bal.get_base_weight());
                let w2 = perquintill_to_f64(bal.get_quote_weight());
                let e1_expected = (x as f64 / (x as f64 + dx as f64)).powf(w1 / w2);
                let dy1_expected = y as f64 * (1. - e1_expected);
                let e2_expected = (x as f64 / (x as f64 + dx as f64)).powf(w2 / w1);
                let dy2_expected = y as f64 * (1. - e2_expected);

                // Start tolerance with 0.001 rao
                let mut eps1 = 0.001;
                let mut eps2 = 0.001;

                // If swapping more than 100k tao/alpha, relax tolerance to 1.0 rao
                if dy1_expected > 100_000_000_000_000_f64 {
                    eps1 = 1.0;
                }
                if dy2_expected > 100_000_000_000_000_f64 {
                    eps2 = 1.0;
                }
                assert_abs_diff_eq!(f(dy1), dy1_expected, epsilon = eps1);
                assert_abs_diff_eq!(f(dy2), dy2_expected, epsilon = eps2);
            })
        });
    }

    /// This test exercises practical application edge cases of exp_base_quote
    /// The practical formula where this function is used:
    ///    ∆y = y * (exp_base_quote(x, ∆x) - 1)
    ///
    /// The test validates that two different sets of parameters produce (sensibly)
    /// different results
    ///
    #[test]
    fn test_exp_base_quote_dy_precision() {
        // Test cases: y, x1, ∆x1, w_quote1, x2, ∆x2, w_quote2
        // Realized dy1 should be greater than dy2
        [
            (
                1_000_000_000_u64,
                21_000_000_000_000_000_u64,
                21_000_000_000_u64,
                Perquintill::from_rational(1_000_000_000_000_u128, 2_000_000_000_000_u128),
                21_000_000_000_000_000_u64,
                21_000_000_000_u64,
                Perquintill::from_rational(1_000_000_000_001_u128, 2_000_000_000_000_u128),
            ),
            (
                1_000_000_000_u64,
                21_000_000_000_000_000_u64,
                21_000_000_000_u64,
                Perquintill::from_rational(1_000_000_000_000_u128, 2_000_000_000_001_u128),
                21_000_000_000_000_000_u64,
                21_000_000_000_u64,
                Perquintill::from_rational(1_000_000_000_000_u128, 2_000_000_000_000_u128),
            ),
            (
                1_000_000_000_u64,
                21_000_000_000_000_000_u64,
                2_u64,
                Perquintill::from_rational(1_000_000_000_000_u128, 2_000_000_000_000_u128),
                21_000_000_000_000_000_u64,
                1_u64,
                Perquintill::from_rational(1_000_000_000_000_u128, 2_000_000_000_000_u128),
            ),
            (
                1_000_000_000_u64,
                21_000_000_000_000_000_u64,
                1_u64,
                Perquintill::from_rational(1_000_000_000_000_u128, 2_000_000_000_000_u128),
                21_000_000_000_000_000_u64,
                1_u64,
                Perquintill::from_rational(1_010_000_000_000_u128, 2_000_000_000_000_u128),
            ),
            (
                1_000_000_000_u64,
                21_000_000_000_000_000_u64,
                1_u64,
                Perquintill::from_rational(1_000_000_000_000_u128, 2_010_000_000_000_u128),
                21_000_000_000_000_000_u64,
                1_u64,
                Perquintill::from_rational(1_000_000_000_000_u128, 2_000_000_000_000_u128),
            ),
        ]
        .into_iter()
        .for_each(|(y, x1, dx1, w_quote1, x2, dx2, w_quote2)| {
            let bal1 = Balancer::new(w_quote1).unwrap();
            let bal2 = Balancer::new(w_quote2).unwrap();

            let exp1 = bal1.exp_base_quote(x1, dx1);
            let exp2 = bal2.exp_base_quote(x2, dx2);

            let one = U64F64::from_num(1);
            let y_fixed = U64F64::from_num(y);
            let dy1 = y_fixed * (one - exp1);
            let dy2 = y_fixed * (one - exp2);

            assert!(dy1 > dy2);

            let zero = U64F64::from_num(0);
            assert!(dy1 != zero);
            assert!(dy2 != zero);
        })
    }

    /// Test the broad range of w_quote values, usually should be ignored
    #[ignore]
    #[test]
    fn test_exp_quote_broad_range() {
        let y = 1_000_000_000_000_u64;
        let x = 100_000_000_000_000_u64;
        let dx = 10_000_000_u64;

        let mut prev = U64F64::from_num(1_000_000_000);
        let mut last_progress = 0.;
        let start = 100_000_000_000_u128;
        let stop = 900_000_000_000_u128;
        for num in (start..=stop).step_by(1000_usize) {
            let w_quote = Perquintill::from_rational(num, 1_000_000_000_000_u128);
            let bal = Balancer::new(w_quote).unwrap();
            let e = bal.exp_base_quote(x, dx);

            let one = U64F64::from_num(1);
            let dy = U64F64::from_num(y) * (one - e);

            let progress = (num as f64 - start as f64) / (stop as f64 - start as f64);
            if progress - last_progress >= 0.0001 {
                // Replace with println for real-time progress
                log::debug!("progress = {:?}%", progress * 100.);
                log::debug!("dy = {:?}", dy);
                last_progress = progress;
            }

            assert!(dy != U64F64::from_num(0));
            assert!(dy <= prev);
            prev = dy;
        }
    }

    // cargo test --package pallet-subtensor-swap --lib -- pallet::balancer::tests::test_exp_quote_fuzzy --include-ignored --exact --nocapture
    #[ignore]
    #[test]
    fn test_exp_quote_fuzzy() {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};
        use rayon::prelude::*;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        const ITERATIONS: usize = 1_000_000_000;
        let counter = Arc::new(AtomicUsize::new(0));

        (0..ITERATIONS)
        .into_par_iter()
        .for_each(|i| {
            // Each iteration gets its own deterministic RNG.
            // Seed depends on i, so runs are reproducible.
            let mut rng = StdRng::seed_from_u64(42 + i as u64);
            let max_supply: u64 = 21_000_000_000_000_000;
            let full_range = true;

            let x: u64 = rng.gen_range(1_000..=max_supply); // Alpha reserve
            let y: u64 = if full_range {
                // TAO reserve (allow huge prices)
                rng.gen_range(1_000..=max_supply)
            } else {
                // TAO reserve (limit prices with 0-1000)
                rng.gen_range(1_000..x.saturating_mul(1000).min(max_supply))
            };
            let dx: u64 = if full_range {
                // Alhpa sold (allow huge values)
                rng.gen_range(1_000..=21_000_000_000_000_000)
            } else {
                // Alhpa sold (do not sell more than 100% of what's in alpha reserve)
                rng.gen_range(1_000..=x)
            };
            let w_numerator: u64 = rng.gen_range(ACCURACY / 10..=ACCURACY / 10 * 9);
            let w_quote = Perquintill::from_rational(w_numerator, ACCURACY);

            let bal = Balancer::new(w_quote).unwrap();
            let e = bal.exp_base_quote(x, dx);

            let one = U64F64::from_num(1);
            let dy = U64F64::from_num(y) * (one - e);

            // Calculate expected in f64 and approx-assert
            let w1 = perquintill_to_f64(bal.get_base_weight());
            let w2 = perquintill_to_f64(bal.get_quote_weight());
            let e_expected = (x as f64 / (x as f64 + dx as f64)).powf(w1 / w2);
            let dy_expected = y as f64 * (1. - e_expected);

            let actual = dy.to_num::<f64>();
            let eps = (dy_expected / 1_000_000.).clamp(1.0, 1000.0);

            assert!(
                (actual - dy_expected).abs() <= eps,
                "dy mismatch:\n actual:   {}\n expected: {}\n eps: {}\nParameters:\n x:  {}\n y:  {}\n dx: {}\n w_numerator: {}\n",
                actual, dy_expected, eps, x, y, dx, w_numerator,
            );

            // Assert that we aren't giving out more than reserve y
            assert!(dy <= y, "dy = {},\ny =  {}", dy, y,);            

            // Print progress
            let done = counter.fetch_add(1, Ordering::Relaxed) + 1;
            if done % 10_000_000 == 0 {
                let progress = done as f64 / ITERATIONS as f64 * 100.0;
                // Replace with println for real-time progress
                log::debug!("progress = {progress:.4}%");
            }
        });
    }

    #[test]
    fn test_calculate_quote_delta_in() {
        let num = 250_000_000_000_u128; // w1 = 0.75 
        let w_quote = Perquintill::from_rational(num, 1_000_000_000_000_u128);
        let bal = Balancer::new(w_quote).unwrap();

        let current_price: U64F64 = U64F64::from_num(0.1);
        let target_price: U64F64 = U64F64::from_num(0.2);
        let tao_reserve: u64 = 1_000_000_000;

        let dy = bal.calculate_quote_delta_in(current_price, target_price, tao_reserve);

        // ∆y = y•[(p'/p)^w1 - 1]
        let dy_expected = tao_reserve as f64
            * ((target_price.to_num::<f64>() / current_price.to_num::<f64>()).powf(0.75) - 1.0);

        assert_eq!(dy, dy_expected as u64,);
    }

    #[test]
    fn test_calculate_base_delta_in() {
        let num = 250_000_000_000_u128; // w2 = 0.25 
        let w_quote = Perquintill::from_rational(num, 1_000_000_000_000_u128);
        let bal = Balancer::new(w_quote).unwrap();

        let current_price: U64F64 = U64F64::from_num(0.2);
        let target_price: U64F64 = U64F64::from_num(0.1);
        let alpha_reserve: u64 = 1_000_000_000;

        let dx = bal.calculate_base_delta_in(current_price, target_price, alpha_reserve);

        // ∆x = x•[(p/p')^w2 - 1]
        let dx_expected = alpha_reserve as f64
            * ((current_price.to_num::<f64>() / target_price.to_num::<f64>()).powf(0.25) - 1.0);

        assert_eq!(dx, dx_expected as u64,);
    }

    #[test]
    fn test_calculate_quote_delta_in_impossible() {
        let num = 250_000_000_000_u128; // w1 = 0.75 
        let w_quote = Perquintill::from_rational(num, 1_000_000_000_000_u128);
        let bal = Balancer::new(w_quote).unwrap();

        // Impossible price (lower)
        let current_price: U64F64 = U64F64::from_num(0.1);
        let target_price: U64F64 = U64F64::from_num(0.05);
        let tao_reserve: u64 = 1_000_000_000;

        let dy = bal.calculate_quote_delta_in(current_price, target_price, tao_reserve);
        let dy_expected = 0u64;

        assert_eq!(dy, dy_expected);
    }

    #[test]
    fn test_calculate_base_delta_in_impossible() {
        let num = 250_000_000_000_u128; // w2 = 0.25 
        let w_quote = Perquintill::from_rational(num, 1_000_000_000_000_u128);
        let bal = Balancer::new(w_quote).unwrap();

        // Impossible price (higher)
        let current_price: U64F64 = U64F64::from_num(0.1);
        let target_price: U64F64 = U64F64::from_num(0.2);
        let alpha_reserve: u64 = 1_000_000_000;

        let dx = bal.calculate_base_delta_in(current_price, target_price, alpha_reserve);
        let dx_expected = 0u64;

        assert_eq!(dx, dx_expected);
    }

    #[test]
    fn test_calculate_delta_in_reverse_swap() {
        let num = 500_000_000_000_u128;
        let w_quote = Perquintill::from_rational(num, 1_000_000_000_000_u128);
        let bal = Balancer::new(w_quote).unwrap();

        let current_price: U64F64 = U64F64::from_num(0.1);
        let target_price: U64F64 = U64F64::from_num(0.2);
        let tao_reserve: u64 = 1_000_000_000;

        // Here is the simple case of w1 = w2 = 0.5, so alpha = tao / price
        let alpha_reserve: u64 = (tao_reserve as f64 / current_price.to_num::<f64>()) as u64;

        let dy = bal.calculate_quote_delta_in(current_price, target_price, tao_reserve);
        let dx = alpha_reserve as f64
            * (1.0
                - (tao_reserve as f64 / (tao_reserve as f64 + dy as f64))
                    .powf(num as f64 / (1_000_000_000_000 - num) as f64));

        // Verify that buying with dy will in fact bring the price to target_price
        let actual_price = bal.calculate_price(alpha_reserve - dx as u64, tao_reserve + dy);
        assert_abs_diff_eq!(
            actual_price.to_num::<f64>(),
            target_price.to_num::<f64>(),
            epsilon = target_price.to_num::<f64>() / 1_000_000_000.
        );
    }

    #[test]
    fn test_mul_round_zero_and_one() {
        let v = 1_000_000u128;

        // p = 0 -> always 0
        assert_eq!(Balancer::mul_perquintill_round(Perquintill::zero(), v), 0);

        // p = 1 -> identity
        assert_eq!(Balancer::mul_perquintill_round(Perquintill::one(), v), v);
    }

    #[test]
    fn test_mul_round_half_behaviour() {
        // p = 1/2
        let p = Perquintill::from_rational(1u128, 2u128);

        // Check rounding around .5 boundaries
        // value * 1/2, rounded to nearest
        assert_eq!(Balancer::mul_perquintill_round(p, 0), 0); // 0.0  -> 0
        assert_eq!(Balancer::mul_perquintill_round(p, 1), 1); // 0.5  -> 1 (round up)
        assert_eq!(Balancer::mul_perquintill_round(p, 2), 1); // 1.0  -> 1
        assert_eq!(Balancer::mul_perquintill_round(p, 3), 2); // 1.5  -> 2
        assert_eq!(Balancer::mul_perquintill_round(p, 4), 2); // 2.0  -> 2
        assert_eq!(Balancer::mul_perquintill_round(p, 5), 3); // 2.5  -> 3
        assert_eq!(Balancer::mul_perquintill_round(p, 1023), 512); // 511.5  -> 512
        assert_eq!(Balancer::mul_perquintill_round(p, 1025), 513); // 512.5  -> 513
    }

    #[test]
    fn test_mul_round_third_behaviour() {
        // p = 1/3
        let p = Perquintill::from_rational(1u128, 3u128);

        // value * 1/3, rounded to nearest
        assert_eq!(Balancer::mul_perquintill_round(p, 3), 1); // 1.0      -> 1
        assert_eq!(Balancer::mul_perquintill_round(p, 4), 1); // 1.333... -> 1
        assert_eq!(Balancer::mul_perquintill_round(p, 5), 2); // 1.666... -> 2
        assert_eq!(Balancer::mul_perquintill_round(p, 6), 2); // 2.0      -> 2
    }

    #[test]
    fn test_mul_round_large_values_simple_rational() {
        // p = 7/10 (exact in perquintill: 0.7)
        let p = Perquintill::from_rational(7u128, 10u128);
        let v: u128 = 1_000_000_000_000_000_000;

        let res = Balancer::mul_perquintill_round(p, v);

        // Expected = round(0.7 * v) with pure integer math:
        // round(v * 7 / 10) = (v*7 + 10/2) / 10
        let expected = (v.saturating_mul(7) + 10 / 2) / 10;

        assert_eq!(res, expected);
    }

    #[test]
    fn test_mul_round_max_value_with_one() {
        let v = u128::MAX;
        let p = ONE;

        // For p = 1, result must be exactly value, and must not overflow
        let res = Balancer::mul_perquintill_round(p, v);
        assert_eq!(res, v);
    }

    #[test]
    fn test_price_with_equal_weights_is_y_over_x() {
        // quote = 0.5, base = 0.5 -> w1 / w2 = 1, so price = y/x
        let quote = Perquintill::from_rational(1u128, 2u128);
        let bal = Balancer::new(quote).unwrap();

        let x = 2u64;
        let y = 5u64;

        let price = bal.calculate_price(x, y);
        let price_f = f(price);

        let expected_f = (y as f64) / (x as f64);
        assert_abs_diff_eq!(price_f, expected_f, epsilon = 1e-12);
    }

    #[test]
    fn test_price_scales_with_weight_ratio_two_to_one() {
        // Assume base = 1 - quote.
        // quote = 1/3 -> base = 2/3, so w1 / w2 = 2.
        // Then price = 2 * (y/x).
        let quote = Perquintill::from_rational(1u128, 3u128);
        let bal = Balancer::new(quote).unwrap();

        let x = 4u64;
        let y = 10u64;

        let price_f = f(bal.calculate_price(x, y));
        let expected_f = 2.0 * (y as f64 / x as f64);

        assert_abs_diff_eq!(price_f, expected_f, epsilon = 1e-10);
    }

    #[test]
    fn test_price_is_zero_when_y_is_zero() {
        // If y = 0, y/x = 0 so price must be 0 regardless of weights (for x > 0).
        let quote = Perquintill::from_rational(3u128, 10u128); // 0.3
        let bal = Balancer::new(quote).unwrap();

        let x = 10u64;
        let y = 0u64;

        let price_f = f(bal.calculate_price(x, y));
        assert_abs_diff_eq!(price_f, 0.0, epsilon = 0.0);
    }

    #[test]
    fn test_price_invariant_when_scaling_x_and_y_with_equal_weights() {
        // For equal weights, price(x, y) == price(kx, ky).
        let quote = Perquintill::from_rational(1u128, 2u128); // 0.5
        let bal = Balancer::new(quote).unwrap();

        let x1 = 3u64;
        let y1 = 7u64;
        let k = 10u64;
        let x2 = x1 * k;
        let y2 = y1 * k;

        let p1 = f(bal.calculate_price(x1, y1));
        let p2 = f(bal.calculate_price(x2, y2));

        assert_abs_diff_eq!(p1, p2, epsilon = 1e-12);
    }

    #[test]
    fn test_price_matches_formula_for_general_quote() {
        // General check: price = (w1 / w2) * (y/x),
        // where w1 = base_weight, w2 = quote_weight.
        // Here we assume get_base_weight = 1 - quote.
        let quote = Perquintill::from_rational(2u128, 5u128); // 0.4
        let bal = Balancer::new(quote).unwrap();

        let x = 9u64;
        let y = 25u64;

        let price_f = f(bal.calculate_price(x, y));

        let base = Perquintill::one() - quote;
        let w1 = base.deconstruct() as f64;
        let w2 = quote.deconstruct() as f64;

        let expected_f = (w1 / w2) * (y as f64 / x as f64);
        assert_abs_diff_eq!(price_f, expected_f, epsilon = 1e-9);
    }

    #[test]
    fn test_price_high_values_non_equal_weights() {
        // Non-equal weights, high x and y (up to 21e15)
        let quote = Perquintill::from_rational(3u128, 10u128); // 0.3
        let bal = Balancer::new(quote).unwrap();

        let x: u64 = 21_000_000_000_000_000;
        let y: u64 = 15_000_000_000_000_000;

        let price = bal.calculate_price(x, y);
        let price_f = f(price);

        // Expected: (w1 / w2) * (y / x), using Balancer's actual weights
        let w1 = bal.get_base_weight().deconstruct() as f64;
        let w2 = bal.get_quote_weight().deconstruct() as f64;
        let expected_f = (w1 / w2) * (y as f64 / x as f64);

        assert_abs_diff_eq!(price_f, expected_f, epsilon = 1e-9);
    }

    // cargo test --package pallet-subtensor-swap --lib -- pallet::balancer::tests::test_exp_scaled --exact --nocapture
    #[test]
    fn test_exp_scaled() {
        [
            // base_weight_numerator, base_weight_denominator, reserve, d_reserve, base_quote
            (5_u64, 10_u64, 100000_u64, 100_u64, true, 0.999000999000999),
            (1_u64, 4_u64, 500000_u64, 5000_u64, true, 0.970590147927644),
            (3_u64, 4_u64, 200000_u64, 2000_u64, false, 0.970590147927644),
            (
                9_u64,
                10_u64,
                13513642_u64,
                1673_u64,
                false,
                0.998886481979889,
            ),
            (
                773_u64,
                1000_u64,
                7_000_000_000_u64,
                10_000_u64,
                true,
                0.999999580484586,
            ),
        ]
        .into_iter()
        .map(|v| {
            (
                Perquintill::from_rational(v.0, v.1),
                v.2,
                v.3,
                v.4,
                U64F64::from_num(v.5),
            )
        })
        .for_each(|(quote_weight, reserve, d_reserve, base_quote, expected)| {
            let balancer = Balancer::new(quote_weight).unwrap();
            let result = balancer.exp_scaled(reserve, d_reserve as i128, base_quote);
            assert_abs_diff_eq!(
                result.to_num::<f64>(),
                expected.to_num::<f64>(),
                epsilon = 0.000000001
            );
        });
    }

    // cargo test --package pallet-subtensor-swap --lib -- pallet::balancer::tests::test_base_needed_for_quote --exact --nocapture
    #[test]
    fn test_base_needed_for_quote() {
        let num = 250_000_000_000_u128; // w1 = 0.75 
        let w_quote = Perquintill::from_rational(num, 1_000_000_000_000_u128);
        let bal = Balancer::new(w_quote).unwrap();

        let tao_reserve: u64 = 1_000_000_000;
        let alpha_reserve: u64 = 1_000_000_000;
        let tao_delta: u64 = 1_123_432; // typical fee range

        let dx = bal.get_base_needed_for_quote(tao_reserve, alpha_reserve, tao_delta);

        // ∆x = x•[(y/(y+∆y))^(w2/w1) - 1]
        let dx_expected = tao_reserve as f64
            * ((tao_reserve as f64 / ((tao_reserve - tao_delta) as f64)).powf(0.25 / 0.75) - 1.0);

        assert_eq!(dx, dx_expected as u64,);
    }

    #[test]
    fn test_calculate_price_zero_base_reserve_returns_max_or_zero() {
        let bal = Balancer::default();
        assert_eq!(bal.calculate_price(0, 0), U64F64::from_num(0));
        assert_eq!(bal.calculate_price(0, 1), U64F64::from_bits(u128::MAX));
        assert_eq!(
            bal.calculate_price(0, 1_000_000_000),
            U64F64::from_bits(u128::MAX)
        );
        assert_eq!(bal.calculate_price(1, 0), U64F64::from_num(0));
    }

    #[test]
    fn test_balancer_large_negative_exponent_underflows_cleanly_to_zero() {
        // w1/w2 = 99 with dx = 1000 * x gives exponent argument 99 * ln(1/1001) ~= -684.
        let bal = Balancer::new(MIN_WEIGHT).unwrap();
        let x = 1_000_000_000_u64;
        assert_eq!(bal.exp_base_quote(x, x * 1_000), U64F64::from_num(0));
        // Conservative upper bound on the power keeps at least 1 rao of reserve in the pool.
        assert_eq!(bal.swap_out(x, x, x * 1_000, true), x - 1);
    }

    #[test]
    fn test_balancer_exponent_ceiling_parity() {
        // Values above `u64::MAX / ACCURACY` clamp in limit deltas and return `None` in try forms.
        let bal = Balancer::new(Perquintill::from_rational(20u128, 100u128)).unwrap();
        let dy = bal.calculate_quote_delta_in(
            U64F64::from_num(1),
            U64F64::from_num(100),
            1_000_000_000_u64,
        );
        assert_abs_diff_eq!(dy, 17_446_744_073u64, epsilon = 2);

        let skewed = Balancer::new(Perquintill::from_rational(80u128, 100u128)).unwrap();
        assert!(
            skewed
                .try_get_base_needed_for_quote(3_000_000_000, 1_000_000_000, 2_000_000_000)
                .is_none()
        );
    }

    #[test]
    fn test_balancer_exact_rational_invariant_and_floor() {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};
        use sp_core::U512;

        fn pow_u512(base: u128, exp: u32) -> U512 {
            (0..exp).fold(U512::one(), |acc, _| acc * U512::from(base))
        }

        // Exact-Perquintill weight pairs where w_base / w_quote = p / q and p + q <= 5,
        // so x^p * y^q fits in U512 for reserves up to MAX_SUPPLY (2.1e16).
        const CASES: [(u32, u32); 7] = [(1, 1), (1, 3), (3, 1), (1, 4), (4, 1), (2, 3), (3, 2)];
        const MAX_SUPPLY: u64 = 21_000_000_000_000_000;
        const IMBALANCED: [(u64, u64, u64, u64); 4] = [
            (10, MAX_SUPPLY, 10_000, MAX_SUPPLY),
            (MAX_SUPPLY, 10, MAX_SUPPLY, 10_000),
            (1_000, MAX_SUPPLY, 1_000_000, 100),
            (MAX_SUPPLY, 1_000, 100, 1_000_000),
        ];
        let mut rng = StdRng::seed_from_u64(0x5A17_BA1A_CE20);

        // Deterministic boundary regressions for conservative pool-favorable Q96 rounding:
        // 1. Exact integer payout boundary: quote=0.25 (w1/w2=3), 1000 * (1 - (9/10)^3) = 271.
        //    Rounding the power up yields 270 (1 rao conservative, pool invariant preserved).
        let bal_25 = Balancer::new(Perquintill::from_rational(1u64, 4u64)).unwrap();
        assert_eq!(bal_25.swap_out(9, 1_000, 1, true), 270);
        // 2. Fractional-exponent exact integer payout boundary: quote=0.4 (w1/w2=3/2),
        //    1000 * (1 - (81/100)^(3/2)) = 271 -> 270.
        let bal_40 = Balancer::new(Perquintill::from_rational(2u64, 5u64)).unwrap();
        assert_eq!(bal_40.swap_out(81, 1_000, 19, true), 270);
        // 3. Adversarial near-integer boundaries where unguarded Q96 under-approximated the power
        //    and overpaid by 1 rao, violating (x + dx)^3 * (y - out) >= x^3 * y.
        assert_eq!(
            bal_25.swap_out(81_002, 88_700_976_533_735, 633, true),
            2_047_411_251_741
        );
        assert_eq!(
            bal_25.swap_out(666_666_667, 113_793_007_946_462, 333_333_340, true),
            80_076_561_804_980
        );
        // 4. Inverse quote never under-floors exact boundaries or adversarial near-integers.
        assert_eq!(bal_25.try_get_base_needed_for_quote(1_000, 9, 271), Some(1));
        assert_eq!(
            bal_25.try_get_base_needed_for_quote(681_222, 52_929_683_210_569, 114_731),
            Some(3_355_987_407_496)
        );
        let bal_75 = Balancer::new(Perquintill::from_rational(3u64, 4u64)).unwrap();
        assert_eq!(bal_75.try_get_base_needed_for_quote(10, 729, 1), Some(271));
        assert_eq!(
            bal_75.try_get_base_needed_for_quote(385_003, 195_555_700_458_699, 172_372),
            Some(965_312_930_927_536)
        );

        for (p, q) in CASES {
            let bal = Balancer::new(Perquintill::from_rational(q as u64, (p + q) as u64)).unwrap();
            for trial in 0..(IMBALANCED.len() + 500) {
                let (x, y, dx, dy) = if let Some(&case) = IMBALANCED.get(trial) {
                    case
                } else {
                    let res_range = if trial < IMBALANCED.len() + 20 {
                        10..=1_000
                    } else {
                        10_000..=MAX_SUPPLY
                    };
                    let (x, y) = (rng.gen_range(res_range.clone()), rng.gen_range(res_range));
                    let dx = if trial < IMBALANCED.len() + 50 {
                        rng.gen_range(1..=100)
                    } else {
                        rng.gen_range(1..=x.saturating_mul(1_000).min(MAX_SUPPLY))
                    };
                    let dy = if trial < IMBALANCED.len() + 50 {
                        rng.gen_range(1..=100)
                    } else {
                        rng.gen_range(1..=y.saturating_mul(1_000).min(MAX_SUPPLY))
                    };
                    (x, y, dx, dy)
                };
                let inv = pow_u512(x as u128, p) * pow_u512(y as u128, q);

                // Forward b->q: raw swap_out always leaves strictly positive reserve and preserves
                // the exact rational invariant (zero overpayment). Exact floor on w2 == 0.5 (p == q),
                // and within 1 rao conservative floor on Q96 (p != q).
                let out_bq = bal.swap_out(x, y, dx, true);
                assert!(out_bq < y);
                let xp = pow_u512(x as u128 + dx as u128, p);
                assert!(xp * pow_u512((y - out_bq) as u128, q) >= inv);
                if p == q {
                    assert!(xp * pow_u512((y - out_bq - 1) as u128, q) < inv);
                } else if out_bq + 2 <= y {
                    assert!(xp * pow_u512((y - out_bq - 2) as u128, q) < inv);
                }

                let out_qb = bal.swap_out(y, x, dy, false);
                assert!(out_qb < x);
                let yq = pow_u512(y as u128 + dy as u128, q);
                assert!(pow_u512((x - out_qb) as u128, p) * yq >= inv);
                if p == q {
                    assert!(pow_u512((x - out_qb - 1) as u128, p) * yq < inv);
                } else if out_qb + 2 <= x {
                    assert!(pow_u512((x - out_qb - 2) as u128, p) * yq < inv);
                }

                // Inverse quote: exact floor on w2 == 0.5, and [exact_floor, exact_floor + 1]
                // on Q96 (never under-floors).
                let delta_tao = rng.gen_range(1..y);
                let y_rem = (y - delta_tao) as u128;
                let y_rem_q = pow_u512(y_rem, q);
                match bal.try_get_base_needed_for_quote(y, x, delta_tao) {
                    Some(needed) => {
                        let x_in = x as u128 + needed as u128;
                        assert!(pow_u512(x_in + 1, p) * y_rem_q > inv);
                        if p == q {
                            assert!(pow_u512(x_in, p) * y_rem_q <= inv);
                        } else if needed > 0 {
                            assert!(pow_u512(x_in - 1, p) * y_rem_q <= inv);
                        }
                    }
                    None => {
                        let cap_exceeded = pow_u512(y as u128, q) * pow_u512(ACCURACY as u128, p)
                            > y_rem_q * pow_u512(u64::MAX as u128, p);
                        let u64_exceeded =
                            pow_u512(x as u128 + u64::MAX as u128, p) * y_rem_q < inv;
                        assert!(cap_exceeded || u64_exceeded);
                    }
                }
            }
        }
        // Adversarial round-trip regression at MIN_WEIGHT within MAX_SUPPLY where unguarded Q96
        // overpaid by 1 rao on the forward leg, allowing a +1 rao round-trip profit.
        let min_bal = Balancer::new(MIN_WEIGHT).unwrap();
        let (rt_x, rt_y, rt_dx) = (
            6_841_149_765_341_281_u64,
            21_000_000_000_000_000_u64,
            3_158_850_234_658_719_u64,
        );
        let rt_out = min_bal.swap_out(rt_x, rt_y, rt_dx, true);
        assert_eq!(rt_out, rt_y - 2);
        assert!(min_bal.swap_out(rt_y - rt_out, rt_x + rt_dx, rt_out, false) <= rt_dx);
    }
}
