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
//! That sample is EMA-smoothed into [`crate::SubnetStakerYieldBps`] with half-life
//! [`crate::StakerYieldHalfLifeBlocks`] (default 50_400 ≈ 7 days). Before any sample
//! is stored, readers fall back to `2 × root_proportion` (today's short-side model);
//! the first EMA step blends the new sample into that seed instead of replacing it.
//! Lending shorts read the EMA (or the seed); longs keep the old root-proportion model.

use frame_support::{dispatch::DispatchResult, ensure};
use safe_math::*;
use substrate_fixed::types::U96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::*;
use crate::staking::lending::BLOCKS_PER_YEAR;

/// Default EMA half-life: 50_400 blocks ≈ 7 days at 12 s.
pub const DEFAULT_STAKER_YIELD_HALF_LIFE_BLOCKS: u64 = 50_400;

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

    /// Root-settable EMA half-life in blocks. Zero is refused (would make every
    /// sample replace the EMA entirely with no smoothing).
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
        let half_life = StakerYieldHalfLifeBlocks::<T>::get().max(1);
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

/// EMA step: `new = old + a * (sample - old)` with
/// `a = tempo / (tempo + half_life)` (same shape as subnet moving-price weights).
pub fn ema_u32(old: u32, sample: u32, tempo: u64, half_life: u64) -> u32 {
    let tempo_f = U96F32::saturating_from_num(tempo);
    let half_f = U96F32::saturating_from_num(half_life.max(1));
    let a = tempo_f.safe_div(tempo_f.saturating_add(half_f));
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
