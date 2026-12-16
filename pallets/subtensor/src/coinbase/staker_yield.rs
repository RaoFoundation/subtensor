//! Measured alpha-staker yield for lending shorts (Jacob, 2026-12-16).
//!
//! Each subnet epoch, after validator dividends are split into take vs nominator
//! share, we record:
//! - **numerator** `paid`: sum of nominator alpha credited to hotkey share pools
//!   (validator self-stake + nominators after commission). Not miner incentive,
//!   not owner cut, not root-alpha.
//! - **denominator** `stake`: the peak of [`crate::TotalAlphaStaked`] over the
//!   tempo just ending (snapshotted every block while emissions accumulate). Using
//!   the peak, not the spot stake at distribute, stops an unstake-right-before-epoch
//!   from inflating the ratio.
//!
//! Instantaneous yearly bps:
//! `y = floor(paid * BLOCKS_PER_YEAR * 10_000 / (stake * tempo))`.
//!
//! That sample is EMA-smoothed into [`crate::SubnetStakerYieldBps`] with exact
//! half-life [`crate::StakerYieldHalfLifeBlocks`] (default 50_400 = 7 days): each
//! epoch blends with weight `a = 1 − 2^(−tempo/H)`. Before any sample is stored,
//! readers fall back to `2 × root_proportion` (today's short-side model); the first
//! EMA step blends the new sample into that seed instead of replacing it. Lending
//! shorts read the EMA (or the seed); longs keep the old root-proportion model.

use core::ops::Neg;

use frame_support::{dispatch::DispatchResult, ensure};
use substrate_fixed::transcendental::exp;
use substrate_fixed::types::{I64F64, U96F32};
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::*;
use crate::staking::lending::BLOCKS_PER_YEAR;

/// Default EMA half-life: 50_400 blocks = 7 days at 12 s (exact half-life).
pub const DEFAULT_STAKER_YIELD_HALF_LIFE_BLOCKS: u64 = 50_400;

/// `ln(2)` as fixed-point for `2^(-x) = exp(-x · ln 2)`.
const LN_2_F: f64 = core::f64::consts::LN_2;

/// Short-side root-proportion multiplier used to seed measured yield before any
/// epoch sample (Jacob 2026-12-16). Matches lending's
/// `ShortYieldPerRootProportion` / `DEFAULT_YIELD_PER_ROOT_PROPORTION` default of
/// 2. This pallet cannot read lending storage (lending depends on subtensor), so
/// the seed uses this constant; lending's short-side read passes the live
/// `ShortYieldPerRootProportion` via [`Pallet::measured_staker_yield_bps_with`].
pub const DEFAULT_MEASURED_YIELD_SEED_MULTIPLIER: u32 = 2;

/// Basis-point denominator.
const BPS: u128 = 10_000;

impl<T: Config> Pallet<T> {
    /// EMA'd measured staker yield of `netuid` in bps/year.
    ///
    /// When [`SubnetStakerYieldBps`] has no value yet (fresh upgrade or new subnet),
    /// returns today's short-side seed: [`Self::lending_staker_yield_bps`] with
    /// [`DEFAULT_MEASURED_YIELD_SEED_MULTIPLIER`] (2 × root proportion).
    pub fn measured_staker_yield_bps(netuid: NetUid) -> u32 {
        Self::measured_staker_yield_bps_with(netuid, DEFAULT_MEASURED_YIELD_SEED_MULTIPLIER)
    }

    /// Like [`Self::measured_staker_yield_bps`], but the no-sample fallback uses
    /// `seed_multiplier × root_proportion`. Lending passes its live
    /// `ShortYieldPerRootProportion` here so a root-changed short multiplier is
    /// honoured before the first epoch sample.
    pub fn measured_staker_yield_bps_with(netuid: NetUid, seed_multiplier: u32) -> u32 {
        SubnetStakerYieldBps::<T>::get(netuid)
            .unwrap_or_else(|| Self::lending_staker_yield_bps(netuid, seed_multiplier))
    }

    /// Root-settable exact EMA half-life in blocks (`a = 1 − 2^(−tempo/H)`).
    /// Zero is refused.
    pub fn set_staker_yield_half_life_blocks(blocks: u64) -> DispatchResult {
        ensure!(blocks > 0, Error::<T>::InvalidStakerYieldHalfLife);
        StakerYieldHalfLifeBlocks::<T>::put(blocks);
        Self::deposit_event(Event::StakerYieldHalfLifeBlocksSet { blocks });
        Ok(())
    }

    /// Raises the tempo stake peak to the live [`TotalAlphaStaked`]. Called once
    /// per block for every subnet that receives emissions.
    pub fn track_staker_yield_stake_peak(netuid: NetUid) {
        if netuid.is_root() {
            return;
        }
        let stake = TotalAlphaStaked::<T>::get(netuid).to_u64();
        SubnetStakerYieldStakePeak::<T>::mutate(netuid, |peak| {
            if stake > *peak {
                *peak = stake;
            }
        });
    }

    /// Records one epoch sample of staker yield and updates the EMA.
    ///
    /// `paid` is nominator alpha after take for this epoch. `stake_peak` is the
    /// max `TotalAlphaStaked` observed during the tempo (manipulation-resistant
    /// denominator). Resets the peak to the live stake so the next tempo starts
    /// from the post-credit base.
    ///
    /// When no EMA is stored yet, the previous value is the seed
    /// `2 × root_proportion` ([`DEFAULT_MEASURED_YIELD_SEED_MULTIPLIER`]) and the
    /// first update blends the sample into that seed with the normal EMA weight
    /// (Jacob 2026-12-16). Later updates EMA from the stored value as usual.
    pub fn record_staker_yield_sample(netuid: NetUid, paid: AlphaBalance) {
        if netuid.is_root() {
            return;
        }
        let peak = SubnetStakerYieldStakePeak::<T>::get(netuid);
        let live = TotalAlphaStaked::<T>::get(netuid).to_u64();
        // Denominator: peak over the tempo, floored at live stake-before-reset.
        // A tempo that never tracked (peak 0) falls back to live.
        let denom = peak.max(live);
        let tempo = u64::from(Self::get_tempo(netuid)).max(1);
        let instant = instantaneous_staker_yield_bps(paid.to_u64(), denom, tempo);
        let half_life = StakerYieldHalfLifeBlocks::<T>::get();
        let previous = SubnetStakerYieldBps::<T>::get(netuid).unwrap_or_else(|| {
            Self::lending_staker_yield_bps(netuid, DEFAULT_MEASURED_YIELD_SEED_MULTIPLIER)
        });
        let updated = ema_u32(previous, instant, tempo, half_life);
        SubnetStakerYieldBps::<T>::insert(netuid, updated);
        // Next tempo starts at the live (post-credit) stake.
        SubnetStakerYieldStakePeak::<T>::insert(netuid, live);
        Self::deposit_event(Event::StakerYieldSample {
            netuid,
            paid,
            stake: AlphaBalance::from(denom),
            instant_bps: instant,
            ema_bps: updated,
        });
    }
}

/// `floor(paid * BLOCKS_PER_YEAR * 10_000 / (stake * tempo))`, saturating at `u32::MAX`.
/// Zero stake → 0 (safe fallback; EMA is not poisoned by a divide-by-zero).
pub fn instantaneous_staker_yield_bps(paid: u64, stake: u64, tempo: u64) -> u32 {
    if stake == 0 || tempo == 0 || paid == 0 {
        return 0;
    }
    let numer = u128::from(paid)
        .saturating_mul(BLOCKS_PER_YEAR)
        .saturating_mul(BPS);
    let denom = u128::from(stake).saturating_mul(u128::from(tempo));
    let y = numer.checked_div(denom).unwrap_or(0);
    u32::try_from(y).unwrap_or(u32::MAX)
}

/// EMA blend weight so `half_life` is the exact half-life in blocks:
/// `a = 1 − 2^(−tempo / half_life)`.
///
/// - `tempo == 0` → `0` (no update)
/// - `half_life == 0` → `1` (full replace; setter refuses this)
/// - `tempo ≥ 64 · half_life` → `1` (`2^(-x)` underflows below `2^-64`)
///
/// Computed with fixed-point only: `x = tempo/H` split into integer `n` and
/// fraction `f ∈ [0,1)`, then `2^(-x) = 2^(-n) · exp(-f · ln 2)`.
pub fn ema_alpha(tempo: u64, half_life: u64) -> U96F32 {
    let zero = U96F32::saturating_from_num(0);
    let one = U96F32::saturating_from_num(1);
    if tempo == 0 {
        return zero;
    }
    if half_life == 0 {
        return one;
    }
    // tempo ≥ 64·H → 2^(-tempo/H) ≤ 2^-64 → treat as 0 → a = 1.
    let threshold = half_life.saturating_mul(64);
    if tempo >= threshold {
        return one;
    }

    let Some(x) =
        I64F64::saturating_from_num(tempo).checked_div(I64F64::saturating_from_num(half_life))
    else {
        return one;
    };
    if x <= I64F64::saturating_from_num(0) {
        return zero;
    }

    // n = floor(x) for x > 0; f = x − n ∈ [0, 1).
    let n_i = x.saturating_to_num::<i64>().max(0);
    let n = u32::try_from(n_i).unwrap_or(u32::MAX);
    let f = x.saturating_sub(I64F64::saturating_from_num(n_i));

    // 2^(-n) by shifting the U96F32 unit (32 fractional bits).
    let inv_pow2_n = if n >= 64 {
        zero
    } else {
        U96F32::from_bits(one.to_bits() >> n)
    };

    // 2^(-f) = exp(-f · ln 2). f ∈ [0, 1) ⇒ argument ∈ (−ln 2, 0].
    let ln2 = I64F64::saturating_from_num(LN_2_F);
    let neg_f_ln2 = f.saturating_mul(ln2).neg();
    let two_neg_f = exp(neg_f_ln2).unwrap_or(I64F64::saturating_from_num(1));
    let two_neg_f = if two_neg_f < I64F64::saturating_from_num(0) {
        zero
    } else {
        U96F32::saturating_from_num(two_neg_f)
    };

    let two_neg_x = inv_pow2_n.saturating_mul(two_neg_f);
    if two_neg_x >= one {
        return zero;
    }
    let a = one.saturating_sub(two_neg_x);
    if a > one { one } else { a }
}

/// EMA step: `new = old + a * (sample - old)` with
/// `a = 1 − 2^(−tempo / half_life)` (exact half-life `half_life` in blocks).
pub fn ema_u32(old: u32, sample: u32, tempo: u64, half_life: u64) -> u32 {
    let a = ema_alpha(tempo, half_life);
    let old_f = U96F32::saturating_from_num(old);
    let sample_f = U96F32::saturating_from_num(sample);
    let next = if sample_f >= old_f {
        old_f.saturating_add(sample_f.saturating_sub(old_f).saturating_mul(a))
    } else {
        old_f.saturating_sub(old_f.saturating_sub(sample_f).saturating_mul(a))
    };
    u32::try_from(next.saturating_to_num::<u64>()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instantaneous_matches_hand_computation() {
        // 0.01% of stake paid per 360-block epoch → 73%/yr = 7_300 bps.
        // paid/stake = 1e-4; epochs/year = 2_628_000/360 = 7_300;
        // fraction = 0.73; bps = 7_300.
        let stake = 1_000_000_000_000u64;
        let paid = stake / 10_000;
        let y = instantaneous_staker_yield_bps(paid, stake, 360);
        assert_eq!(y, 7_300);
    }

    #[test]
    fn zero_stake_is_zero() {
        assert_eq!(instantaneous_staker_yield_bps(1_000, 0, 360), 0);
    }

    #[test]
    fn ema_alpha_is_half_when_tempo_equals_half_life() {
        let a = ema_alpha(360, 360);
        let half = U96F32::saturating_from_num(0.5);
        let err = if a >= half {
            a.saturating_sub(half)
        } else {
            half.saturating_sub(a)
        };
        // Within a few U96F32 ulps of 1/2.
        assert!(
            err < U96F32::saturating_from_num(0.000_001),
            "a={a} err={err}"
        );
    }

    #[test]
    fn after_one_half_life_of_epochs_ema_is_half_sample() {
        // H / tempo epochs of constant sample s from 0 → remaining weight 2^-1 → ≈ s/2.
        let half_life = 3_600u64;
        let tempo = 360u64;
        let epochs = half_life / tempo; // 10
        let sample = 10_000u32;
        let mut y = 0u32;
        for _ in 0..epochs {
            y = ema_u32(y, sample, tempo, half_life);
        }
        let half = sample / 2;
        let diff = y.abs_diff(half);
        // Fixed-point rounding over H/tempo steps stays within ~0.1% of s/2.
        assert!(diff <= sample / 1_000 + 1, "y={y} half={half} diff={diff}");
    }

    #[test]
    fn ema_alpha_extremes_stay_in_unit_interval() {
        let cases = [
            (0u64, 50_400u64),
            (1, 1),
            (u64::from(u16::MAX), 1),
            (1, u64::MAX),
            (u64::from(u16::MAX), u64::MAX),
            (0, 0),
            (1, 0),
            (u64::MAX, 1),
            (50_400 * 64, 50_400),
            (50_400 * 64 - 1, 50_400),
        ];
        let zero = U96F32::saturating_from_num(0);
        let one = U96F32::saturating_from_num(1);
        for (tempo, half_life) in cases {
            let a = ema_alpha(tempo, half_life);
            assert!(a >= zero && a <= one, "a={a} tempo={tempo} H={half_life}");
            let _ = ema_u32(0, 10_000, tempo, half_life);
            let _ = ema_u32(10_000, 0, tempo, half_life);
        }
        assert_eq!(ema_alpha(0, 50_400), zero);
        assert_eq!(ema_alpha(1, 0), one);
        assert_eq!(ema_alpha(50_400 * 64, 50_400), one);
    }

    #[test]
    fn ema_moves_toward_sample() {
        let next = ema_u32(0, 10_000, 360, 50_400);
        assert!(next > 0 && next < 10_000);
        let down = ema_u32(10_000, 0, 360, 50_400);
        assert!(down < 10_000);
    }

    #[test]
    fn first_blend_from_seed_is_not_raw_sample() {
        let seed = 10_000u32;
        let instant = 7_300u32;
        let blended = ema_u32(seed, instant, 360, 50_400);
        assert_ne!(blended, instant);
        assert!(blended < seed && blended > instant);
    }
}
