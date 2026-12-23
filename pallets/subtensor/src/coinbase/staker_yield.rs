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
//! Instantaneous yearly bps (Jacob 2026-12-16 tempo-manipulation fix):
//! `y = floor(paid * BLOCKS_PER_YEAR * 10_000 / (stake * elapsed))`, where
//! `elapsed` is the actual blocks since the previous mechanism step
//! (`now − LastMechansimStepBlock`, still the prior value when the sample is
//! taken — it is written after payout). Floored at 1. Using the configured tempo
//! instead would let an owner stretch tempo, accumulate emission, then shrink
//! tempo and inflate the sample (or trigger a short epoch and deflate it).
//! First epoch with no prior step falls back to tempo.
//!
//! That sample is EMA-smoothed into [`crate::SubnetStakerYieldEma`] (nano-bps:
//! whole bps × [`YIELD_EMA_SCALE`]) with exact half-life
//! [`crate::StakerYieldHalfLifeBlocks`] (default 50_400 = 7 days): each epoch
//! blends with weight `a = 1 − 2^(−elapsed/H)`. Storing whole bps truncated each
//! step left an upward deadzone (~202 bps at tempo 360); nano-bps removes it.
//! Readers convert to whole bps via [`Pallet::measured_staker_yield_bps`]. Before
//! any sample is stored, readers fall back to `2 × root_proportion`; the first
//! EMA step blends the new sample into that seed. Lending shorts read the EMA
//! (or the seed); longs keep the old root-proportion model.

use core::ops::Neg;

use frame_support::{dispatch::DispatchResult, ensure};
use substrate_fixed::transcendental::exp;
use substrate_fixed::types::{I64F64, U96F32};
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::*;
use crate::staking::lending::BLOCKS_PER_YEAR;

/// Default EMA half-life: 50_400 blocks = 7 days at 12 s (exact half-life).
pub const DEFAULT_STAKER_YIELD_HALF_LIFE_BLOCKS: u64 = 50_400;

/// Nano-bps per whole bps stored in [`crate::SubnetStakerYieldEma`].
pub const YIELD_EMA_SCALE: u64 = 1_000_000_000;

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

/// Whole bps → nano-bps for storage / EMA math.
pub fn bps_to_ema(bps: u32) -> u64 {
    u64::from(bps).saturating_mul(YIELD_EMA_SCALE)
}

/// Nano-bps → whole bps for the public read API (truncates fractional bps).
pub fn ema_to_bps(ema: u64) -> u32 {
    u32::try_from(ema / YIELD_EMA_SCALE).unwrap_or(u32::MAX)
}

impl<T: Config> Pallet<T> {
    /// EMA'd measured staker yield of `netuid` in bps/year.
    ///
    /// When [`SubnetStakerYieldEma`] has no value yet (fresh upgrade or new subnet),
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
        match SubnetStakerYieldEma::<T>::get(netuid) {
            Some(ema) => ema_to_bps(ema),
            None => Self::lending_staker_yield_bps(netuid, seed_multiplier),
        }
    }

    /// Root-settable exact EMA half-life in blocks (`a = 1 − 2^(−elapsed/H)`).
    /// Zero is refused.
    pub fn set_staker_yield_half_life_blocks(blocks: u64) -> DispatchResult {
        ensure!(blocks > 0, Error::<T>::InvalidStakerYieldHalfLife);
        StakerYieldHalfLifeBlocks::<T>::put(blocks);
        Self::deposit_event(Event::StakerYieldHalfLifeBlocksSet { blocks });
        Ok(())
    }

    /// Raises the tempo stake peak to the live [`TotalAlphaStaked`]. Called once
    /// per block for every subnet that receives emissions. Pre-start subnets
    /// ([`FirstEmissionBlockNumber`] absent) are skipped so they keep the seed.
    /// Writes only when `stake` exceeds the stored peak (no write on a flat or lower
    /// reading).
    pub fn track_staker_yield_stake_peak(netuid: NetUid) {
        if netuid.is_root() || FirstEmissionBlockNumber::<T>::get(netuid).is_none() {
            return;
        }
        let stake = TotalAlphaStaked::<T>::get(netuid).to_u64();
        let peak = SubnetStakerYieldStakePeak::<T>::get(netuid);
        if stake > peak {
            SubnetStakerYieldStakePeak::<T>::insert(netuid, stake);
        }
    }

    /// Blocks this yield sample should annualise over: `now − LastMechansimStepBlock`
    /// when a prior step exists (still the previous value at sample time — written after
    /// payout), floored at 1; otherwise the configured tempo (first epoch).
    pub(crate) fn staker_yield_elapsed_blocks(netuid: NetUid) -> u64 {
        let tempo = u64::from(Self::get_tempo(netuid)).max(1);
        if !LastMechansimStepBlock::<T>::contains_key(netuid) {
            return tempo;
        }
        let now = Self::get_current_block_as_u64();
        let last = LastMechansimStepBlock::<T>::get(netuid);
        now.saturating_sub(last).max(1)
    }

    /// Records one epoch sample of staker yield and updates the EMA.
    ///
    /// `paid` is nominator alpha after take for this epoch. Stake peak is the
    /// max `TotalAlphaStaked` observed during the tempo (manipulation-resistant
    /// denominator). Resets the peak to the live stake so the next tempo starts
    /// from the post-credit base.
    ///
    /// Annualisation and EMA weight use actual blocks since the last mechanism
    /// step ([`Self::staker_yield_elapsed_blocks`]), not the current tempo.
    /// The EMA is kept in nano-bps so small upward steps are not truncated away
    /// (Jacob 2026-12-16).
    ///
    /// When no EMA is stored yet, the previous value is the seed
    /// `2 × root_proportion` ([`DEFAULT_MEASURED_YIELD_SEED_MULTIPLIER`]) and the
    /// first update blends the sample into that seed with the normal EMA weight.
    pub fn record_staker_yield_sample(netuid: NetUid, paid: AlphaBalance) {
        // Pre-start subnets keep the `2 × root_proportion` seed: empty epochs must
        // not write an EMA that decays toward 0 (Jacob 2026-12-16).
        if netuid.is_root() || FirstEmissionBlockNumber::<T>::get(netuid).is_none() {
            return;
        }
        let peak = SubnetStakerYieldStakePeak::<T>::get(netuid);
        let live = TotalAlphaStaked::<T>::get(netuid).to_u64();
        // Denominator: peak over the tempo, floored at live stake-before-reset.
        // A tempo that never tracked (peak 0) falls back to live.
        let denom = peak.max(live);
        let elapsed = Self::staker_yield_elapsed_blocks(netuid);
        let instant = instantaneous_staker_yield_bps(paid.to_u64(), denom, elapsed);
        let half_life = StakerYieldHalfLifeBlocks::<T>::get();
        let previous = SubnetStakerYieldEma::<T>::get(netuid).unwrap_or_else(|| {
            bps_to_ema(Self::lending_staker_yield_bps(
                netuid,
                DEFAULT_MEASURED_YIELD_SEED_MULTIPLIER,
            ))
        });
        let updated = ema_scaled(previous, instant, elapsed, half_life);
        SubnetStakerYieldEma::<T>::insert(netuid, updated);
        // Next tempo starts at the live (post-credit) stake.
        SubnetStakerYieldStakePeak::<T>::insert(netuid, live);
        Self::deposit_event(Event::StakerYieldSample {
            netuid,
            paid,
            stake: AlphaBalance::from(denom),
            instant_bps: instant,
            ema_bps: ema_to_bps(updated),
        });
    }
}

/// `floor(paid * BLOCKS_PER_YEAR * 10_000 / (stake * elapsed))`, saturating at `u32::MAX`.
/// `elapsed` is blocks since the last mechanism step (not the configured tempo).
/// Zero stake → 0 (safe fallback; EMA is not poisoned by a divide-by-zero).
pub fn instantaneous_staker_yield_bps(paid: u64, stake: u64, elapsed: u64) -> u32 {
    if stake == 0 || elapsed == 0 || paid == 0 {
        return 0;
    }
    let numer = u128::from(paid)
        .saturating_mul(BLOCKS_PER_YEAR)
        .saturating_mul(BPS);
    let denom = u128::from(stake).saturating_mul(u128::from(elapsed));
    let y = numer.checked_div(denom).unwrap_or(0);
    u32::try_from(y).unwrap_or(u32::MAX)
}

/// EMA blend weight so `half_life` is the exact half-life in blocks:
/// `a = 1 − 2^(−elapsed / half_life)`.
///
/// - `elapsed == 0` → `0` (no update)
/// - `half_life == 0` → `1` (full replace; setter refuses this)
/// - `elapsed ≥ 64 · half_life` → `1` (`2^(-x)` underflows below `2^-64`)
///
/// Computed with fixed-point only: `x = elapsed/H` split into integer `n` and
/// fraction `f ∈ [0,1)`, then `2^(-x) = 2^(-n) · exp(-f · ln 2)`.
pub fn ema_alpha(elapsed: u64, half_life: u64) -> U96F32 {
    let zero = U96F32::saturating_from_num(0);
    let one = U96F32::saturating_from_num(1);
    if elapsed == 0 {
        return zero;
    }
    if half_life == 0 {
        return one;
    }
    // elapsed ≥ 64·H → 2^(-elapsed/H) ≤ 2^-64 → treat as 0 → a = 1.
    let threshold = half_life.saturating_mul(64);
    if elapsed >= threshold {
        return one;
    }

    let Some(x) =
        I64F64::saturating_from_num(elapsed).checked_div(I64F64::saturating_from_num(half_life))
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

/// EMA step in nano-bps: `new = old + a * (sample - old)` with
/// `a = 1 − 2^(−elapsed / half_life)`. `sample` is whole bps.
pub fn ema_scaled(old_ema: u64, sample_bps: u32, elapsed: u64, half_life: u64) -> u64 {
    let a = ema_alpha(elapsed, half_life);
    let sample_ema = bps_to_ema(sample_bps);
    // U96F32 holds 64 integer bits — enough for nano-bps up to u32::MAX * SCALE.
    let old_f = U96F32::saturating_from_num(old_ema);
    let sample_f = U96F32::saturating_from_num(sample_ema);
    let next = if sample_f >= old_f {
        old_f.saturating_add(sample_f.saturating_sub(old_f).saturating_mul(a))
    } else {
        old_f.saturating_sub(old_f.saturating_sub(sample_f).saturating_mul(a))
    };
    next.saturating_to_num::<u64>()
}

/// EMA step that truncates to whole bps each update (legacy / test helper).
/// Prefer [`ema_scaled`] + [`ema_to_bps`] for production paths.
pub fn ema_u32(old: u32, sample: u32, elapsed: u64, half_life: u64) -> u32 {
    ema_to_bps(ema_scaled(bps_to_ema(old), sample, elapsed, half_life))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instantaneous_matches_hand_computation() {
        // 0.01% of stake paid per 360-block epoch → 73%/yr = 7_300 bps.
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
        assert!(
            err < U96F32::saturating_from_num(0.000_001),
            "a={a} err={err}"
        );
    }

    #[test]
    fn after_one_half_life_of_epochs_ema_is_half_sample() {
        let half_life = 3_600u64;
        let tempo = 360u64;
        let epochs = half_life / tempo; // 10
        let sample = 10_000u32;
        let mut y = 0u64;
        for _ in 0..epochs {
            y = ema_scaled(y, sample, tempo, half_life);
        }
        let half = bps_to_ema(sample / 2);
        let diff = y.abs_diff(half);
        // Within ~0.1% of s/2 in nano-bps.
        assert!(
            diff <= bps_to_ema(sample / 1_000 + 1),
            "y={y} half={half} diff={diff}"
        );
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
            let _ = ema_scaled(0, 10_000, tempo, half_life);
            let _ = ema_scaled(bps_to_ema(10_000), 0, tempo, half_life);
        }
        assert_eq!(ema_alpha(0, 50_400), zero);
        assert_eq!(ema_alpha(1, 0), one);
        assert_eq!(ema_alpha(50_400 * 64, 50_400), one);
    }

    #[test]
    fn ema_moves_toward_sample() {
        let next = ema_to_bps(ema_scaled(0, 10_000, 360, 50_400));
        assert!(next > 0 && next < 10_000);
        let down = ema_to_bps(ema_scaled(bps_to_ema(10_000), 0, 360, 50_400));
        assert!(down < 10_000);
    }

    #[test]
    fn first_blend_from_seed_is_not_raw_sample() {
        let seed = 10_000u32;
        let instant = 7_300u32;
        let blended = ema_to_bps(ema_scaled(bps_to_ema(seed), instant, 360, 50_400));
        assert_ne!(blended, instant);
        assert!(blended < seed && blended > instant);
    }

    /// Owner sets tempo 50_400, accumulates, then switches to 360: annualising with
    /// the new tempo would inflate ~140×. Elapsed must stay the true period.
    #[test]
    fn tempo_switch_50400_to_360_uses_elapsed_not_new_tempo() {
        let stake = 1_000_000_000_000u64;
        let elapsed = 50_400u64;
        let new_tempo = 360u64;
        let paid = stake / 10_000 * elapsed / new_tempo;
        let true_y = instantaneous_staker_yield_bps(paid, stake, elapsed);
        let inflated = instantaneous_staker_yield_bps(paid, stake, new_tempo);
        assert_eq!(true_y, 7_300);
        assert_eq!(
            inflated,
            true_y.saturating_mul((elapsed / new_tempo) as u32)
        );
    }

    /// A short / trigger epoch with little paid must annualise over the short
    /// elapsed window — using a longer configured tempo would deflate the sample.
    #[test]
    fn short_elapsed_does_not_deflate_via_longer_tempo() {
        let stake = 1_000_000_000_000u64;
        let elapsed = 10u64;
        let configured_tempo = 360u64;
        let paid = stake / 10_000 * elapsed / configured_tempo;
        let true_y = instantaneous_staker_yield_bps(paid, stake, elapsed);
        let deflated = instantaneous_staker_yield_bps(paid, stake, configured_tempo);
        // Flooring can be off by 1 vs the exact 7_300 hand figure.
        assert!((true_y as i64 - 7_300).abs() <= 1, "true_y={true_y}");
        assert!(deflated < true_y);
    }

    /// Truncating to whole bps each step stalls below a steady 3_000 sample; nano-bps
    /// converges (Jacob 2026-12-16 upward-deadzone fix).
    #[test]
    fn steady_3000_converges_without_upward_deadzone() {
        let half_life = 50_400u64;
        let sample = 3_000u32;
        for elapsed in [360u64, 100u64] {
            // Enough steps for ~40 half-lives regardless of the elapsed window.
            let steps = (40 * half_life).div_ceil(elapsed);
            // Legacy truncated path stalls well below the sample.
            let mut truncated = 0u32;
            for _ in 0..steps {
                truncated = ema_u32(truncated, sample, elapsed, half_life);
            }
            assert!(
                truncated < sample.saturating_sub(100),
                "truncated path should stall: truncated={truncated} elapsed={elapsed}"
            );

            // Nano-bps path converges to the sample.
            let mut y = 0u64;
            for _ in 0..steps {
                y = ema_scaled(y, sample, elapsed, half_life);
            }
            let bps = ema_to_bps(y);
            assert!(
                bps.abs_diff(sample) <= 2,
                "scaled path should reach ~{sample}: got {bps} elapsed={elapsed}"
            );
        }
    }
}
