use crate::types::{R, T, T0};
use crate::{Q, ZETA};

// Some arith routines leverage dilithium https://github.com/PQClean/PQClean/tree/master/crypto_sign

// # Algorithm 43 `BitRev8()` is not implemented; zetas are pulled from pre-computed table
// `ZETA_TABLE_MONT`; see below (near end)

/// # Macro ensure!()
/// If the condition is not met, return an error Result. Borrowed from the `anyhow` crate.
macro_rules! ensure {
    ($cond:expr, $msg:literal $(,)?) => {
        if !$cond {
            return Err($msg);
        }
    };
}

pub(crate) use ensure; // make available throughout crate

/// Ensure all coefficients of polynomial `w` are within -lo to +hi (inclusive)
/// Note, while both range parameters are i32, they should be both non-negative
pub(crate) fn is_in_range(w: &R, lo: i32, hi: i32) -> bool {
    w.0.iter().all(|&e| (e >= -lo) && (e <= hi)) // success is CT, failure vartime
}

/// Partial Barrett-style reduction
// Arguably very slightly faster than single-step i128 below; worth more experimentation
#[allow(clippy::cast_possible_truncation)]
pub(crate) const fn partial_reduce64(a: i64) -> i32 {
    const M: i64 = (1 << 48) / (Q as i64);
    debug_assert!(a.abs() < (67_058_539 << 32), "partial_reduce64 input");
    let x = a >> 23;
    let a = a - x * (Q as i64);
    let x = a >> 23;
    let a = a - x * (Q as i64);
    let q = (a * M) >> 48;
    let res = a - q * (Q as i64);
    debug_assert!(res.abs() < 2 * Q as i64, "partial_reduce64 output");
    res as i32
}

#[allow(dead_code, clippy::cast_possible_truncation)] // I may come back to this and experiment more
pub(crate) const fn partial_reduce64b(a: i64) -> i32 {
    const MM: i64 = ((1 << 64) / (Q as i128)) as i64;
    let q = (a as i128 * MM as i128) >> 64; // only top half is relevant
    let res = a - (q as i64 * Q as i64);
    debug_assert!(res.abs() < 2 * Q as i64, "partial_reduce64b output");
    res as i32
}

/// Partially reduce a signed 32-bit value mod Q ---> `-Q <~ result <~ Q`
// Considering the positive case for `a`, bits 23 and above can be loosely
// viewed as the 'number of Q' contained within `a` (with some rounding-down
// error). So, increment these bits and then subtract off the corresponding
// number of Q. The result is within (better than) -Q < res < Q.
//
// `partial_reduce32()`, `full_reduce32()` and `center_mod()` are given secret coefficients when
// signing. They use wrapping arithmetic so that a release build with overflow checks on has no
// overflow-check branch on those values. Nothing wraps for any input the `debug_assert!`s accept,
// so the results are those of `+`, `-` and `*`. A build with debug assertions is not free of
// such branches: the assertions themselves test the values.
pub(crate) const fn partial_reduce32(a: i32) -> i32 {
    debug_assert!(
        a > -2_143_289_344 && a < 2_143_289_344,
        "partial_reduce32 input"
    );
    let x = a.wrapping_add(1 << 22) >> 23;
    let res = a.wrapping_sub(x.wrapping_mul(Q));
    debug_assert!(res > -Q && res < Q, "partial_reduce32 output");
    res
}

pub(crate) const fn full_reduce32(a: i32) -> i32 {
    debug_assert!(
        a > -2_143_289_344 && a < 2_143_289_344,
        "full_reduce32 input"
    );
    let x = partial_reduce32(a); // puts us within better than -Q to +Q
    let res = x.wrapping_add((x >> 31) & Q); // add Q if negative
    debug_assert!(res >= 0 && res < Q, "full_reduce32 output");
    res
}

// Note: this is only used on 'fixed' security parameters (not secret values), so as not to impact CT
/// Bit length required to express `a` in bits
pub(crate) const fn bit_length(x: i32) -> usize {
    x.ilog2() as usize + 1
}

/// Mod +/- see definition on page 6.
/// If `α` is a positive integer and `m ∈ Z` or `m ∈ Z_α` , then m mod± α denotes the unique
/// element `m′ ∈ Z` in the range `−α/2 < m′ ≤ α/2` such that `m` and `m′` are congruent
/// modulo `α`.  'ready to optimize'
pub(crate) fn center_mod(m: i32) -> i32 {
    debug_assert!(m > -2_143_289_344 && m < 2_143_289_344, "center_mod input"); // for clarity; caught in full_reduce32
    let t = full_reduce32(m);
    let over2 = (Q / 2).wrapping_sub(t); // check if t is larger than Q/2
    let res = t.wrapping_sub((over2 >> 31) & Q); // sub Q if over2 is negative
    debug_assert_eq!(m.rem_euclid(Q), res.rem_euclid(Q), "center_mod output");
    res
}

/// Matrix by vector multiplication; e.g., fips 203 top of page 10, first row: `w_hat` = `A_hat` mul `u_hat`
#[must_use]
pub(crate) fn mat_vec_mul<const K: usize, const L: usize>(
    a_hat: &[[T; L]; K],
    u_hat: &[T; L],
) -> [T; K] {
    let mut w_hat = [T0; K];
    let u_hat_mont = to_mont(u_hat);
    for i in 0..K {
        #[allow(clippy::needless_range_loop)] // clarity
        for j in 0..L {
            w_hat[i].0.iter_mut().enumerate().for_each(|(n, e)| {
                *e += mont_reduce(i64::from(a_hat[i][j].0[n]) * i64::from(u_hat_mont[j].0[n]));
            });
        }
    }
    w_hat
}

// Note Algorithm 44 has been dissolved into its place of use(s)

/// # Algorithm 46: `AddVectorNTT(v_hat, w_hat)` on page 45.
/// Computes the sum `v_hat + w_hat` of two vectors `v_hat`, `w_hat` over `𝑇_𝑞`.
///
/// **Input**:  `ℓ ∈ ℕ, v_hat ∈ 𝑇_𝑞^ℓ , w_hat ∈ 𝑇_𝑞^ℓ`. <br>
/// **Output**: `u_hat ∈ 𝑇_𝑞^ℓ`.
#[must_use]
pub(crate) fn add_vector_ntt<const K: usize>(v_hat: &[R; K], w_hat: &[R; K]) -> [R; K] {
    core::array::from_fn(|k| R(core::array::from_fn(|n| v_hat[k].0[n] + w_hat[k].0[n])))
}

// Callers pass `ntt()` outputs, of magnitude at most 34_284_016 (see `ntt()`), or `mont_reduce()`
// results, below q. Both are inside the 67_058_539 that `partial_reduce64()` accepts.
#[allow(clippy::cast_possible_truncation)] // as i32
pub(crate) fn to_mont<const L: usize>(vec_a: &[T; L]) -> [T; L] {
    core::array::from_fn(|l| {
        T(core::array::from_fn(|n| {
            partial_reduce64(i64::from(vec_a[l].0[n]) << 32)
        }))
    })
}

/// The largest absolute value among the centered coefficients of `w`.
// Signing calls this on `z`, `r0` and `c·t0`. Of these only an accepted `z` appears in the
// signature; `r0`, `c·t0` and a rejected `z` are secret. So the absolute value and the maximum
// are taken with masks, not with `.abs()` and `.max()`, which can compile to a branch on a
// coefficient: `.abs()` does, on the sign, when overflow checks are on.
pub(crate) fn infinity_norm<const ROW: usize>(w: &[R; ROW]) -> i32 {
    let mut max = 0i32;
    for row in w {
        for &element in &row.0 {
            // `centered` is within [−Q/2, Q/2], and `abs` and `max` are within [0, Q/2], so
            // neither subtraction can wrap
            let centered = center_mod(element);
            let sign = centered >> 31; // all ones if negative
            let abs = (centered ^ sign).wrapping_sub(sign);
            let max_is_less = max.wrapping_sub(abs) >> 31; // all ones if max < abs
            max ^= (max ^ abs) & max_is_less;
        }
    }
    max
}

/// # Algorithm 49: MontgomeryReduce(𝑎) on page 50.
/// Computes 𝑎 ⋅ 2−32 mod 𝑞.
///
/// **Input**:  Integer 𝑎 with −2^{31}*𝑞 ≤ 𝑎 ≤ 2^{31}*𝑞.
/// **Output**: 𝑟 ≡ 𝑎 ⋅ 2^{−32} mod 𝑞.
///
/// The result is `(a − t·q) / 2^32` for a `t` in `[−2^31, 2^31)`, so its magnitude is at most
/// `(|a| + 2^31·q) / 2^32`. That is just over `q/2` when `|a|` is far below `2^31·q`, which is
/// what bounds the outputs of `ntt()`.
#[allow(clippy::cast_possible_truncation)] // a as i32, res as i32
pub(crate) const fn mont_reduce(a: i64) -> i32 {
    const QINV: i32 = 58_728_449; // (Q * QINV) % 2**32 = 1
    debug_assert!(a >= -17_996_808_479_301_632, "mont_reduce input (a)");
    debug_assert!(a <= 17_996_808_470_921_215, "mont_reduce input (b)");
    let t = (a as i32).wrapping_mul(QINV);
    let res = (a - (t as i64).wrapping_mul(Q as i64)) >> 32;
    debug_assert!(res < (Q as i64), "mont_reduce output 1");
    debug_assert!(-(Q as i64) < res, "mont_reduce output 2");
    res as i32
}

// ----- The following function only runs at compile time (thus, not CT etc) -----

#[allow(clippy::cast_possible_truncation)]
const fn gen_zeta_table_mont() -> [i32; 256] {
    let mut result = [0i32; 256];
    let mut x = 1i64;
    let mut i = 0u32;
    while i < 256 {
        result[(i as u8).reverse_bits() as usize] = ((x << 32) % (Q as i64)) as i32;
        x = (x * ZETA as i64) % (Q as i64);
        i += 1;
    }
    result
}

pub(crate) static ZETA_TABLE_MONT: [i32; 256] = gen_zeta_table_mont();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_zeta() {
        let val = gen_zeta_table_mont();
        assert_eq!(val[0], 4_193_792);
        assert_eq!(val[1], 25_847);
        assert_eq!(val[2], 5_771_523);
    }

    // `inv_ntt()` relies on this for every input it is given: the result is congruent modulo q
    // and strictly inside (−q, q). Checked for every value up to 8·(q−1) in magnitude, about
    // twice the largest sum a caller passes.
    #[test]
    fn partial_reduce32_on_every_inv_ntt_input() {
        let top = 8 * (Q - 1);
        let mut largest = 0;
        for a in -top..=top {
            let res = partial_reduce32(a);
            assert!(
                res.abs() < Q && (a - res) % Q == 0,
                "partial_reduce32({a}) = {res}"
            );
            largest = largest.max(res.abs());
        }
        // about q/2, so the sums in `inv_ntt()` stay near half of what an i32 holds
        assert_eq!(largest, 4_251_641);
        assert_eq!(partial_reduce32(-62_914_560), -4_251_641);
    }

    #[test]
    fn center_mod_centers_every_coefficient() {
        for x in 0..Q {
            assert_eq!(
                center_mod(x),
                if x > Q / 2 { x - Q } else { x },
                "center_mod({x})"
            );
        }
        for x in (1 - Q)..Q {
            let canonical = x.rem_euclid(Q);
            let centered = if canonical > Q / 2 {
                canonical - Q
            } else {
                canonical
            };
            assert_eq!(center_mod(x), centered, "center_mod({x})");
        }
    }

    #[test]
    fn infinity_norm_matches_the_iterator_maximum() {
        const HALF: i32 = Q / 2;
        fn check(w: &[R; 2]) {
            let expected = w
                .iter()
                .flat_map(|row| row.0)
                .map(|e| center_mod(e).abs())
                .max();
            assert_eq!(Some(infinity_norm(w)), expected);
        }
        let filled = |value: i32| [R([value; 256]), R([value; 256])];
        let edges = [
            0,
            1,
            -1,
            HALF,
            -HALF,
            HALF + 1,
            -HALF - 1,
            Q - 1,
            1 - Q,
            Q,
            -Q,
        ];

        for edge in edges {
            check(&filled(edge));
            for (row, n) in [(0, 0), (0, 255), (1, 0), (1, 255)] {
                let mut w = filled(0);
                w[row].0[n] = edge;
                check(&w);
            }
        }
        for (largest, rest) in [
            (HALF, 5),
            (-HALF, 5),
            (HALF, -5),
            (-HALF, -HALF + 1),
            (7, 7),
        ] {
            for ends in [[true, false], [false, true], [true, true]] {
                let mut w = filled(rest);
                if ends[0] {
                    w[0].0[0] = largest;
                }
                if ends[1] {
                    w[1].0[255] = largest;
                }
                check(&w);
            }
        }
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..2_000 {
            let mut w = filled(0);
            for coefficient in w.iter_mut().flat_map(|row| row.0.iter_mut()) {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let offset = state % (2 * u64::from(Q.unsigned_abs()) - 1);
                *coefficient = i32::try_from(offset).expect("below 2q") - (Q - 1);
            }
            check(&w);
        }
    }

    #[test]
    fn test_partial_reduce64b() {
        // Test with various input values
        assert_eq!(partial_reduce64b(0), 0);
        assert_eq!(
            partial_reduce64b(i64::from(Q)),
            partial_reduce64(i64::from(Q))
        );
        assert_eq!(
            partial_reduce64b(i64::from(-Q)),
            partial_reduce64(i64::from(-Q))
        );

        // Test with large positive and negative values
        let large_pos = i64::MAX / 64;
        let large_neg = -i64::MAX / 64;
        assert!(partial_reduce64b(large_pos).abs() < 2 * Q);
        assert!(partial_reduce64b(large_neg).abs() < 2 * Q);

        // Test with some specific values
        assert_eq!(partial_reduce64b(12_345_678), partial_reduce64(12_345_678));
        assert_eq!(
            partial_reduce64b(-12_345_678),
            partial_reduce64(-12_345_678)
        );
    }
}
