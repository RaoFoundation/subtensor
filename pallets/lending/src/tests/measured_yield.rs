//! Measured short staker yield: base = min(y, cap); utilisation scaling unchanged.
//! Before any EMA sample, yield falls back to `X_short × root_proportion` (default
//! `X_short = 2`); the first sample blends into that seed.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::coinbase::staker_yield::{bps_to_ema, ema_scaled, ema_to_bps};
use pallet_subtensor::{
    FirstEmissionBlockNumber, NetworksAdded, StakerYieldHalfLifeBlocks, SubnetStakerYieldEma,
    SubnetStakerYieldStakePeak, TotalAlphaStaked,
};
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    LendingParamsStore, ShortYieldPerRootProportion,
    math::{measured_base_rate_bps, utilisation_scaled_rate_bps},
};

#[test]
fn measured_base_is_min_yield_and_cap() {
    assert_eq!(measured_base_rate_bps(20_000, 2_566), 2_566);
    assert_eq!(measured_base_rate_bps(5_000, 19_200), 5_000);
    assert_eq!(measured_base_rate_bps(20_000, 0), 0);
}

#[test]
fn short_base_tracks_measured_yield_not_apr() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        set_measured_yield(netuid, 0);
        let lending = LendingParamsStore::<Test>::get();
        assert_eq!(Lending::base_rate_bps(netuid, &lending), 0);
        // APR is still stored but ignored for the short base.
        assert_eq!(lending.apr_bps, 2_000);

        set_measured_yield(netuid, 4_000);
        assert_eq!(Lending::base_rate_bps(netuid, &lending), 4_000);

        LendingParamsStore::<Test>::mutate(|p| p.rate_cap_bps = 3_000);
        let lending = LendingParamsStore::<Test>::get();
        assert_eq!(Lending::base_rate_bps(netuid, &lending), 3_000);
    });
}

#[test]
fn utilisation_scaling_still_lifts_from_measured_base() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_measured_yield(netuid, 2_000);
        LendingParamsStore::<Test>::mutate(|p| p.rate_cap_bps = 20_000);
        let lending = LendingParamsStore::<Test>::get();
        let base = Lending::base_rate_bps(netuid, &lending);
        assert_eq!(base, 2_000);
        let mid = utilisation_scaled_rate_bps(
            base,
            lending.rate_cap_bps,
            250 * u128::from(RAO),
            50_000 * RAO,
            100,
        );
        assert!(mid > base && mid < lending.rate_cap_bps);
    });
}

#[test]
fn longs_still_use_apr_floor_and_root_proportion() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_measured_yield(netuid, 0);
        set_root_proportion(netuid, 0.0);
        assert_eq!(Lending::long_base_rate_bps(netuid), 2_000); // long APR floor
        set_root_proportion(netuid, 0.1283);
        assert_eq!(Lending::long_staker_yield_bps(netuid), 2_566);
        assert_eq!(Lending::long_base_rate_bps(netuid), 2_566);
        // Short side with an explicit EMA of 0 stays at 0 (not the seed).
        assert_eq!(Lending::short_staker_yield_bps(netuid), 0);
    });
}

/// No stored EMA: short yield is `ShortYieldPerRootProportion × root_proportion`
/// (default multiplier 2).
#[test]
fn no_sample_subnet_reads_two_times_root_proportion() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        SubnetStakerYieldEma::<Test>::remove(netuid);
        assert_eq!(ShortYieldPerRootProportion::<Test>::get(), 2);
        set_root_proportion(netuid, 0.5);
        let expected = SubtensorModule::lending_staker_yield_bps(netuid, 2);
        assert_eq!(expected, 10_000);
        assert_eq!(Lending::short_staker_yield_bps(netuid), expected);
        assert_eq!(SubtensorModule::measured_staker_yield_bps(netuid), expected);
        // Live short multiplier is honoured on the lending read before any sample.
        assert_ok!(Lending::set_short_yield_per_root_proportion(
            RuntimeOrigin::root(),
            4
        ));
        assert_eq!(
            Lending::short_staker_yield_bps(netuid),
            SubtensorModule::lending_staker_yield_bps(netuid, 4)
        );
    });
}

#[test]
fn hand_computation_instantaneous_yield() {
    // 0.01% of stake per 360-block epoch → 7_300 bps/yr.
    let stake = 1_000_000_000_000u64;
    let paid = stake / 10_000;
    let y =
        pallet_subtensor::coinbase::staker_yield::instantaneous_staker_yield_bps(paid, stake, 360);
    assert_eq!(y, 7_300);
}

/// First sample blends into the `2 × root_proportion` seed; it does not replace it.
#[test]
fn first_sample_blends_from_seed() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        SubnetStakerYieldEma::<Test>::remove(netuid);
        set_root_proportion(netuid, 0.5);
        let seed = SubtensorModule::lending_staker_yield_bps(netuid, 2);
        assert_eq!(seed, 10_000);
        assert_eq!(SubtensorModule::measured_staker_yield_bps(netuid), seed);

        SubnetStakerYieldStakePeak::<Test>::insert(netuid, 1_000_000_000_000u64);
        TotalAlphaStaked::<Test>::insert(netuid, AlphaBalance::from(1_000_000_000_000u64));
        let tempo = u64::from(SubtensorModule::get_tempo(netuid)).max(1);
        let half_life = StakerYieldHalfLifeBlocks::<Test>::get().max(1);
        let paid = AlphaBalance::from(100_000_000u64); // 0.01% of 1e12
        let instant = pallet_subtensor::coinbase::staker_yield::instantaneous_staker_yield_bps(
            paid.to_u64(),
            1_000_000_000_000,
            tempo,
        );
        let expected_ema = ema_scaled(bps_to_ema(seed), instant, tempo, half_life);

        SubtensorModule::record_staker_yield_sample(netuid, paid);
        let first = SubnetStakerYieldEma::<Test>::get(netuid).unwrap();
        assert_eq!(first, expected_ema);
        let first_bps = ema_to_bps(first);
        assert_ne!(
            first_bps, instant,
            "first sample must not replace the seed raw"
        );
        assert!(first_bps < seed || instant >= seed);
    });
}

/// A zero-paid subnet decays from the seed toward 0 over successive epochs.
#[test]
fn zero_paid_subnet_decays_from_seed_toward_zero() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        SubnetStakerYieldEma::<Test>::remove(netuid);
        set_root_proportion(netuid, 0.5);
        let seed = SubtensorModule::lending_staker_yield_bps(netuid, 2);
        assert!(seed > 0);

        SubnetStakerYieldStakePeak::<Test>::insert(netuid, 1_000_000_000_000u64);
        TotalAlphaStaked::<Test>::insert(netuid, AlphaBalance::from(1_000_000_000_000u64));

        // Half-life of 1 block: each epoch moves almost all the way to the sample.
        assert_ok!(SubtensorModule::set_staker_yield_half_life_blocks(1));
        let mut previous = seed;
        for _ in 0..8 {
            SubnetStakerYieldStakePeak::<Test>::insert(netuid, 1_000_000_000_000u64);
            SubtensorModule::record_staker_yield_sample(netuid, AlphaBalance::ZERO);
            let y = SubtensorModule::measured_staker_yield_bps(netuid);
            assert!(y < previous, "y={y} previous={previous}");
            previous = y;
        }
        assert!(
            previous < seed / 2,
            "decayed too little: {previous} from {seed}"
        );
    });
}

#[test]
fn peak_stake_resists_unstake_before_epoch() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        NetworksAdded::<Test>::insert(netuid, true);
        // Pre-start hygiene skips EMA writes until emission has begun.
        FirstEmissionBlockNumber::<Test>::insert(netuid, 1u64);
        // Pre-seed so the first sample EMAs from a known value, not the root-proportion seed.
        SubnetStakerYieldEma::<Test>::insert(netuid, 0);
        SubnetStakerYieldStakePeak::<Test>::insert(netuid, 1_000_000_000_000u64);
        TotalAlphaStaked::<Test>::insert(netuid, AlphaBalance::from(1_000_000u64));
        let paid = AlphaBalance::from(10_000_000_000u64);
        let tempo = u64::from(SubtensorModule::get_tempo(netuid)).max(1);
        let half_life = StakerYieldHalfLifeBlocks::<Test>::get().max(1);
        let instant = pallet_subtensor::coinbase::staker_yield::instantaneous_staker_yield_bps(
            paid.to_u64(),
            1_000_000_000_000,
            tempo,
        );
        let expected = ema_scaled(0, instant, tempo, half_life);
        SubtensorModule::record_staker_yield_sample(netuid, paid);
        let y = SubnetStakerYieldEma::<Test>::get(netuid).unwrap();
        let spiked = pallet_subtensor::coinbase::staker_yield::instantaneous_staker_yield_bps(
            paid.to_u64(),
            1_000_000,
            tempo,
        );
        assert!(
            ema_to_bps(y) < spiked,
            "y={} spiked={spiked}",
            ema_to_bps(y)
        );
        assert_eq!(y, expected);
    });
}

#[test]
fn zero_stake_peak_blends_zero_instant_from_seed() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        SubnetStakerYieldEma::<Test>::remove(netuid);
        set_root_proportion(netuid, 0.5);
        let seed = SubtensorModule::lending_staker_yield_bps(netuid, 2);
        SubnetStakerYieldStakePeak::<Test>::insert(netuid, 0);
        TotalAlphaStaked::<Test>::insert(netuid, AlphaBalance::ZERO);
        let tempo = u64::from(SubtensorModule::get_tempo(netuid)).max(1);
        let half_life = StakerYieldHalfLifeBlocks::<Test>::get().max(1);
        let expected = ema_scaled(bps_to_ema(seed), 0, tempo, half_life);
        SubtensorModule::record_staker_yield_sample(netuid, AlphaBalance::from(1_000));
        assert_eq!(SubnetStakerYieldEma::<Test>::get(netuid), Some(expected));
        assert!(ema_to_bps(expected) < seed);
    });
}
