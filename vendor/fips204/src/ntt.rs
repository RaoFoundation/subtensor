// This file implements functionality from FIPS 204 section 7.5 `NTT` and `invNTT`

use crate::helpers::{full_reduce32, mont_reduce, partial_reduce32, ZETA_TABLE_MONT};
use crate::types::{R, T};
use crate::Q;

/// # Algorithm 41 NTT(w) on page 43.
/// Computes the Number-Theoretic Transform. An inner loop over `w/w_hat` has
/// been refactored into this function, so it processes an array of elements.
///
/// **Input**: polynomial `w(X) = ∑_{j=0}^{255} w_j X^j ∈ R_q` <br>
/// **Output**: `w_hat = (w_hat[0], ... , w_hat[255]) ∈ T_q`
///
/// The output is not reduced. Each of the 8 layers adds or subtracts one `mont_reduce()` result,
/// so by the bound given there an input of magnitude at most `2^19` (the largest any caller
/// passes: `z` and `y`) gives outputs of magnitude at most `34_284_016`.
pub(crate) fn ntt<const KL: usize>(w: &[R; KL]) -> [T; KL] {
    // 1: for j from 0 to 255 do
    // 2: w_hat[j] ← w_j
    // 3: end for
    let mut w_hat: [T; KL] = core::array::from_fn(|x| T(core::array::from_fn(|n| w[x].0[n])));

    // for each element of w_hat
    for w_poly in &mut w_hat {
        //
        // 4: m ← 0
        let mut m = 0;

        // 5: len ← 128
        let mut len = 128;

        // 6: while len ≥ 1 do
        while len >= 1 {
            //
            // 7: start ← 0
            let mut start = 0;

            // 8: while start < 256 do
            while start < 256 {
                //
                // 9: m ← m + 1
                m += 1;

                // 10: zeta ← ζ^{brv(k)} mod q
                let zeta = i64::from(ZETA_TABLE_MONT[m]);

                // 11: for j from start to start + len − 1 do
                for j in start..(start + len) {
                    //
                    // 12: t ← zeta · w_hat[j + len]
                    let t = mont_reduce(zeta * i64::from(w_poly.0[j + len]));

                    // 13: w_hat[j + len] ← w_hat[j] − t
                    w_poly.0[j + len] = w_poly.0[j] - t;

                    // 14: w_hat[j] ← w_hat[j] + t
                    w_poly.0[j] += t;

                    // 15: end for
                }

                // 16: start ← start + 2 · len
                start += 2 * len;

                // 17: end while
            }

            // 18: len ← ⌊len/2⌋
            len >>= 1;

            // 19: end while
        }

        // end for each element of w_hat
    }

    // 20: return ŵ
    w_hat
}

/// # Algorithm 42 NTT−1 (`w_hat`) on page 44.
/// Computes the inverse of the Number-Theoretic Transform. An inner loop over `w/w_hat` has
/// been refactored into this function, so it processes an array of elements.
///
/// **Input**: `w_hat` = `(w_hat[0], . . . , w_hat[255]) ∈ T_q` <br>
/// **Output**: polynomial `w(X) = ∑_{j=0}^{255} w_j X^j ∈ R_q`
///
/// The input need not be reduced: callers pass sums of up to `L + 1` Montgomery products, about
/// `4·q` in magnitude for ML-DSA-87. Each coefficient is first brought into `(−q, q)`, because
/// the sum leg of the butterfly (step 13) is never reduced and can double in each of the 8
/// layers. From `(−q, q)`, no addition or subtraction exceeds `256·(q−1) = 2_145_386_496`, which
/// fits in an `i32`.
pub(crate) fn inv_ntt<const KL: usize>(w_hat: &[T; KL]) -> [R; KL] {
    //
    #[allow(clippy::cast_possible_truncation)]
    const F_MONT: i64 = 8_347_681_i128.wrapping_mul(1 << 32).rem_euclid(Q as i128) as i64;
    // The bound above: 256 inputs of magnitude at most q − 1 sum to an `i32`
    const _: () = assert!(256 * (Q as i64 - 1) <= i32::MAX as i64);
    //
    // 1: for j from 0 to 255 do
    // 2: w_j ← w_hat[j]    ▷ reduced into (−q, q), which leaves it congruent modulo q
    // 3: end for
    let mut w_out: [R; KL] =
        core::array::from_fn(|x| R(core::array::from_fn(|n| partial_reduce32(w_hat[x].0[n]))));

    // for each element of w_hat
    for w_poly in &mut w_out {
        //
        // 4: m ← 256
        let mut m = 256;

        // 5: len ← 1
        let mut len = 1;

        // 6: while len < 256 do
        while len < 256 {
            //
            // 7: start ← 0
            let mut start = 0;

            // 8: while start < 256 do
            while start < 256 {
                //
                // 9: m ← m − 1
                m -= 1;

                // 10: zeta ← −ζ^{brv(k)} mod q    ▷ 𝑧 ← −𝜁 BitRev8 (𝑚) mod 𝑞
                let zeta = -ZETA_TABLE_MONT[m];

                // 11: for j from start to start + len − 1 do
                for j in start..(start + len) {
                    //
                    // 12: t ← w_j
                    let t = w_poly.0[j];

                    // 13: w_j ← t + w_{j+len}
                    w_poly.0[j] = t + w_poly.0[j + len];

                    // 14: w_{j+len} ← t − w_{j+len}
                    w_poly.0[j + len] = t - w_poly.0[j + len];

                    // 15: w_{j+len} ← zeta · w_{j+len}
                    w_poly.0[j + len] = mont_reduce(i64::from(zeta) * i64::from(w_poly.0[j + len]));

                    // 16: end for
                }

                // 17: start ← start + 2 · len
                start += 2 * len;

                // 18: end while
            }

            // 19: len ← 2 · len
            len <<= 1;

            // 20: end while
        }

        // 21: f ← 8347681          ▷ f = 256^{−1} mod q
        // 22: for j from 0 to 255 do
        // 23: wj ← f · wj
        for i in &mut w_poly.0 {
            *i = full_reduce32(mont_reduce(F_MONT * i64::from(*i)));
        }

        // 24: end for
    }

    // 25: return w
    w_out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ZETA;

    const TOP: i32 = 8 * (Q - 1);

    fn pow_mod(base: i64, mut exp: u32) -> i64 {
        let (mut result, mut square) = (1, base.rem_euclid(i64::from(Q)));
        while exp > 0 {
            if exp & 1 == 1 {
                result = result * square % i64::from(Q);
            }
            square = square * square % i64::from(Q);
            exp >>= 1;
        }
        result
    }

    fn reference_inv_ntt(w_hat: &[i32; 256]) -> [i32; 256] {
        let q = i64::from(Q);
        let mut w = [0i64; 256];
        for (i, &w_hat_i) in w_hat.iter().enumerate() {
            let bit_rev = u8::try_from(128 + i / 2)
                .expect("at most 255")
                .reverse_bits();
            let zeta_i = pow_mod(i64::from(ZETA), u32::from(bit_rev));
            let root = if i % 2 == 0 { zeta_i } else { q - zeta_i };
            let root_inv = pow_mod(root, 511);
            let mut power = 1;
            for w_j in &mut w {
                *w_j = (*w_j + i64::from(w_hat_i).rem_euclid(q) * power) % q;
                power = power * root_inv % q;
            }
        }
        let f = pow_mod(256, (Q - 2).unsigned_abs());
        core::array::from_fn(|j| i32::try_from(w[j] * f % q).expect("below q"))
    }

    fn sign_patterns() -> [[i32; 256]; 18] {
        core::array::from_fn(|p| {
            let first = if p % 2 == 0 { 1 } else { -1 };
            core::array::from_fn(|i| match p / 2 {
                0 => first,
                b if (i >> (b - 1)) % 2 == 0 => first,
                _ => -first,
            })
        })
    }

    #[test]
    fn inv_ntt_matches_its_definition_on_unreduced_inputs() {
        for magnitude in [Q - 1, 4 * (Q - 1), 62_914_560, TOP] {
            for signs in sign_patterns() {
                let input: [i32; 256] = core::array::from_fn(|i| signs[i] * magnitude);
                assert_eq!(inv_ntt(&[T(input)])[0].0, reference_inv_ntt(&input));
            }
        }
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..200 {
            let input: [i32; 256] = core::array::from_fn(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let offset = state % (2 * u64::from(TOP.unsigned_abs()) + 1);
                i32::try_from(offset).expect("at most 2·TOP") - TOP
            });
            assert_eq!(inv_ntt(&[T(input)])[0].0, reference_inv_ntt(&input));
        }
    }

    #[test]
    fn ntt_output_bound_fits_partial_reduce64() {
        let (q, zeta_max) = (i64::from(Q), i64::from(Q - 1));
        let mut bound = 1 << 19;
        for _layer in 0..8 {
            bound += (zeta_max * bound + (1 << 31) * q) >> 32;
        }
        assert_eq!(bound, 34_284_016);
        assert!(bound < 67_058_539);

        for signs in sign_patterns() {
            let input: [i32; 256] = core::array::from_fn(|i| signs[i] << 19);
            assert!(ntt(&[R(input)])[0]
                .0
                .iter()
                .all(|&w_hat| i64::from(w_hat).abs() <= bound));
        }
    }

    #[test]
    fn inv_ntt_magnitudes_stay_in_range() {
        let (q, zeta_max) = (i64::from(Q), i64::from(Q - 1));
        let mont_reduce_max = i64::from(i32::MAX) * q;
        assert!(ZETA_TABLE_MONT.iter().all(|zeta| (0..Q).contains(zeta)));
        let mut bound = [q - 1; 256];
        let mut len = 1;
        while len < 256 {
            let mut start = 0;
            while start < 256 {
                for j in start..(start + len) {
                    let sum = bound[j] + bound[j + len];
                    assert!(sum <= i64::from(i32::MAX), "layer {len}: i32 overflow");
                    assert!(zeta_max * sum <= mont_reduce_max, "layer {len}: step 15");
                    bound[j] = sum;
                    bound[j + len] = q - 1;
                }
                start += 2 * len;
            }
            len <<= 1;
        }
        assert_eq!(bound[0], 256 * (q - 1));
        assert!(
            bound.iter().all(|&b| zeta_max * b <= mont_reduce_max),
            "step 23, as f < q"
        );
    }
}
