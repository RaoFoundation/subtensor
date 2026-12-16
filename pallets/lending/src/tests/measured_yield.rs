//! Measured short staker yield: base = min(y, cap); utilisation scaling unchanged.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::{
    NetworksAdded, StakerYieldHalfLifeBlocks, SubnetStakerYieldBps, SubnetStakerYieldStakePeak,
    TotalAlphaStaked,
};
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    LendingParamsStore,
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
        // Short side ignores root proportion.
        assert_eq!(Lending::short_staker_yield_bps(netuid), 0);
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

#[test]
fn record_sample_seeds_and_emas() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        NetworksAdded::<Test>::insert(netuid, true);
        SubnetStakerYieldStakePeak::<Test>::insert(netuid, 1_000_000_000_000u64);
        TotalAlphaStaked::<Test>::insert(netuid, AlphaBalance::from(1_000_000_000_000u64));
        let tempo = u64::from(SubtensorModule::get_tempo(netuid));
        let paid = AlphaBalance::from(100_000_000u64); // 0.01% of 1e12
        SubtensorModule::record_staker_yield_sample(netuid, paid);
        let first = SubnetStakerYieldBps::<Test>::get(netuid).unwrap();
        let expected = pallet_subtensor::coinbase::staker_yield::instantaneous_staker_yield_bps(
            paid.to_u64(),
            1_000_000_000_000,
            tempo.max(1),
        );
        assert_eq!(first, expected);

        SubnetStakerYieldStakePeak::<Test>::insert(netuid, 1_000_000_000_000u64);
        SubtensorModule::record_staker_yield_sample(netuid, AlphaBalance::ZERO);
        let second = SubnetStakerYieldBps::<Test>::get(netuid).unwrap();
        assert!(second < first);
        assert!(second > 0 || first == 0);
        let _ = StakerYieldHalfLifeBlocks::<Test>::get();
        assert_ok!(SubtensorModule::set_staker_yield_half_life_blocks(1_000));
    });
}

#[test]
fn peak_stake_resists_unstake_before_epoch() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        NetworksAdded::<Test>::insert(netuid, true);
        SubnetStakerYieldStakePeak::<Test>::insert(netuid, 1_000_000_000_000u64);
        TotalAlphaStaked::<Test>::insert(netuid, AlphaBalance::from(1_000_000u64));
        let paid = AlphaBalance::from(10_000_000_000u64);
        let tempo = u64::from(SubtensorModule::get_tempo(netuid)).max(1);
        SubtensorModule::record_staker_yield_sample(netuid, paid);
        let y = SubnetStakerYieldBps::<Test>::get(netuid).unwrap();
        let spiked = pallet_subtensor::coinbase::staker_yield::instantaneous_staker_yield_bps(
            paid.to_u64(),
            1_000_000,
            tempo,
        );
        assert!(y < spiked, "y={y} spiked={spiked}");
        assert_eq!(
            y,
            pallet_subtensor::coinbase::staker_yield::instantaneous_staker_yield_bps(
                paid.to_u64(),
                1_000_000_000_000,
                tempo,
            )
        );
    });
}

#[test]
fn zero_stake_peak_yields_zero() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        NetworksAdded::<Test>::insert(netuid, true);
        SubnetStakerYieldStakePeak::<Test>::insert(netuid, 0);
        TotalAlphaStaked::<Test>::insert(netuid, AlphaBalance::ZERO);
        SubtensorModule::record_staker_yield_sample(netuid, AlphaBalance::from(1_000));
        assert_eq!(SubnetStakerYieldBps::<Test>::get(netuid), Some(0));
    });
}
