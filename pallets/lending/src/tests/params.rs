//! The root setters: the bounds of every parameter, the events, that every change applies at
//! once, and the removal of the old work budgets (spec section 12, invariant 13).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{
    assert_noop, assert_ok,
    traits::{Hooks, PalletInfoAccess, StorageVersion},
};
use sp_core::U256;
use sp_runtime::{BuildStorage, DispatchError};

use super::{mock::*, setup::*};
use crate::{
    Error, Event, IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, LendingParamsStore,
    LongParamsStore, Schedule, ScheduleTicket, ShortParamsStore, ShortSettleAlpha,
    ShortSettlePrice, migrations,
    params::{LendingParams, LongParams, ShortParams},
    schedule::Lane,
    types::Side,
};
use substrate_fixed::types::U64F64;

fn lending() -> LendingParams {
    LendingParamsStore::<Test>::get()
}

#[test]
fn the_launch_parameters_are_the_spec_defaults() {
    new_test_ext().execute_with(|| {
        // Both switches are off at genesis.
        assert!(!IsShortingEnabled::<Test>::get());
        assert!(!IsLongingEnabled::<Test>::get());
        assert_eq!(
            ShortParamsStore::<Test>::get(),
            ShortParams {
                cover_bps: 40_000,
                max_short_share_bps: 100,
                max_short_duration_blocks: 50_400,
            }
        );
        assert_eq!(
            LongParamsStore::<Test>::get(),
            LongParams {
                dump_cover_bps: 10_000,
                max_long_share_bps: 100,
                max_long_duration_blocks: 50_400,
                apr_bps: 1_800,
                rate_cap_bps: 20_000,
            }
        );
        assert_eq!(
            lending(),
            LendingParams {
                min_notional: 10 * RAO,
                apr_bps: 1_800,
                yield_margin_bps: 500,
                rate_cap_bps: 20_000,
                charge_interval_blocks: 1_800,
            }
        );
        assert_invariants();
    });
}

#[test]
fn the_genesis_build_and_the_first_upgrade_store_every_group() {
    // A chain that starts with the pallet.
    new_test_ext().execute_with(|| {
        assert!(ShortParamsStore::<Test>::exists());
        assert!(LongParamsStore::<Test>::exists());
        assert!(LendingParamsStore::<Test>::exists());
        assert!(IsShortingEnabled::<Test>::exists());
        assert!(IsLongingEnabled::<Test>::exists());
        assert!(IsBuyLongingEnabled::<Test>::exists() && !IsBuyLongingEnabled::<Test>::get());
    });
    // A chain that gets the pallet in an upgrade: nothing is stored before it.
    let storage = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();
    sp_io::TestExternalities::new(storage).execute_with(|| {
        assert!(!ShortParamsStore::<Test>::exists());
        assert!(!LongParamsStore::<Test>::exists());
        assert!(!LendingParamsStore::<Test>::exists());
        assert!(!IsShortingEnabled::<Test>::exists());
        assert!(!IsLongingEnabled::<Test>::exists());
        Lending::on_runtime_upgrade();
        assert_eq!(ShortParamsStore::<Test>::get(), ShortParams::default());
        assert_eq!(LongParamsStore::<Test>::get(), LongParams::default());
        assert_eq!(LendingParamsStore::<Test>::get(), LendingParams::default());
        // The first upgrade writes the dump cover at its launch value.
        assert_eq!(LongParamsStore::<Test>::get().dump_cover_bps, 10_000);
        // Both switches are stored, and off, after the upgrade.
        assert!(IsShortingEnabled::<Test>::exists() && !IsShortingEnabled::<Test>::get());
        assert!(IsLongingEnabled::<Test>::exists() && !IsLongingEnabled::<Test>::get());
        assert!(IsBuyLongingEnabled::<Test>::exists() && !IsBuyLongingEnabled::<Test>::get());
    });
}

// A chain that stores no long parameters gets the long defaults at its upgrade: the long
// cap is 200% unless root sets it. Nothing is copied from the shared parameters: the copy
// of the old shared APR and cap into the long parameters was cut (`SPEC-v2.3.md`,
// update 40).
#[test]
fn an_upgrade_with_no_stored_parameters_caps_longs_at_200_percent() {
    sp_io::TestExternalities::new(
        frame_system::GenesisConfig::<Test>::default()
            .build_storage()
            .unwrap(),
    )
    .execute_with(|| {
        assert!(!LongParamsStore::<Test>::exists() && !LendingParamsStore::<Test>::exists());
        #[cfg(feature = "try-runtime")]
        let before = migrations::before::<Test>();
        Lending::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(migrations::ensure_initialized::<Test>(before));
        assert_eq!(LongParamsStore::<Test>::get(), LongParams::default());
        assert_eq!(LongParamsStore::<Test>::get().rate_cap_bps, 20_000);
        assert_eq!(LongParamsStore::<Test>::get().apr_bps, 1_800);
        // The short side gets its own defaults, unchanged.
        assert_eq!(LendingParamsStore::<Test>::get(), LendingParams::default());
    });
}

#[test]
fn a_later_initialisation_never_rewrites_stored_parameters() {
    new_test_ext().execute_with(|| {
        let short = ShortParams {
            cover_bps: 25_000,
            max_short_share_bps: 5_000,
            max_short_duration_blocks: 7_200,
        };
        let params = LendingParams {
            min_notional: RAO,
            apr_bps: 100,
            yield_margin_bps: 0,
            rate_cap_bps: 100,
            charge_interval_blocks: 1,
        };
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            short.clone()
        ));
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            params.clone()
        ));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        let long = LongParams {
            dump_cover_bps: 30_000,
            max_long_share_bps: 2_500,
            max_long_duration_blocks: 9_000,
            ..LongParamsStore::<Test>::get()
        };
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            long.clone()
        ));
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        // Every later upgrade runs the initialisation again.
        Lending::on_runtime_upgrade();
        migrations::initialize::<Test>();
        assert_eq!(ShortParamsStore::<Test>::get(), short);
        assert_eq!(LongParamsStore::<Test>::get(), long);
        assert_eq!(LendingParamsStore::<Test>::get(), params);
        // A switch root turned on stays on.
        assert!(IsShortingEnabled::<Test>::get());
        assert!(IsLongingEnabled::<Test>::get());
    });
}

/// Every key and value the pallet stores, in key order.
fn lending_storage() -> Vec<(Vec<u8>, Vec<u8>)> {
    let prefix = sp_io::hashing::twox_128(Lending::name().as_bytes());
    let mut stored = Vec::new();
    let mut key = prefix.to_vec();
    while let Some(next) = sp_io::storage::next_key(&key) {
        if !next.starts_with(&prefix) {
            break;
        }
        let value = sp_io::storage::get(&next).expect("the key is stored");
        stored.push((next.clone(), value.to_vec()));
        key = next;
    }
    stored
}

// The start-up step runs at every runtime upgrade, with no version marker and no gate. A
// second run must change nothing: not a setting root changed, not a switch, not a position
// and not a book.
#[test]
fn the_start_up_step_run_twice_changes_nothing_the_second_time() {
    // A chain that gets the pallet in an upgrade: the first run stores the launch values,
    // and the second run finds them all.
    let storage = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();
    sp_io::TestExternalities::new(storage).execute_with(|| {
        assert!(lending_storage().is_empty());
        Lending::on_runtime_upgrade();
        let first = lending_storage();
        // The three switches, the short funding switch, two yield multipliers and three
        // parameter groups, plus the pallet storage version.
        assert_eq!(first.len(), 10);
        Lending::on_runtime_upgrade();
        assert_eq!(lending_storage(), first);
    });

    // A chain where lending is in use: root has changed every group and turned every
    // switch on, and positions of every kind are open.
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                cover_bps: 30_000,
                max_short_share_bps: 150,
                max_short_duration_blocks: 9_000,
            }
        ));
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            LongParams {
                dump_cover_bps: 12_000,
                max_long_share_bps: 150,
                max_long_duration_blocks: 9_000,
                ..LongParamsStore::<Test>::get()
            }
        ));
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            LendingParams {
                min_notional: RAO,
                apr_bps: 1_500,
                yield_margin_bps: 400,
                rate_cap_bps: 30_000,
                charge_interval_blocks: 900,
            }
        ));
        open_standard(alice(), netuid);
        open_standard_long(bob(), netuid);
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(carol()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            long_hotkey(),
            0
        ));
        step_lending(3);
        let before = lending_storage();
        let balances = [alice(), bob(), carol()].map(|who| balance(&who));
        let pool = (pool_tao(netuid), pool_alpha(netuid));

        System::reset_events();
        Lending::on_runtime_upgrade();
        Lending::on_runtime_upgrade();
        migrations::initialize::<Test>();

        assert_eq!(lending_storage(), before);
        assert_eq!([alice(), bob(), carol()].map(|who| balance(&who)), balances);
        assert_eq!((pool_tao(netuid), pool_alpha(netuid)), pool);
        assert!(lending_events().is_empty());
        // The switches root turned on are still on.
        assert!(IsShortingEnabled::<Test>::get());
        assert!(IsLongingEnabled::<Test>::get());
        assert!(IsBuyLongingEnabled::<Test>::get());
        assert_invariants();
    });
}

// The upgrade that adds the pallet to a running chain. Before the upgrade hooks run, the
// chain stores the pallet's storage version for a pallet it has not seen. A start-up step
// that read that version as "already set up" wrote nothing.
#[test]
fn the_start_up_step_runs_on_a_chain_that_already_stores_the_pallet_version() {
    let storage = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();
    sp_io::TestExternalities::new(storage).execute_with(|| {
        StorageVersion::new(1).put::<Lending>();
        assert!(!ShortParamsStore::<Test>::exists());
        Lending::on_runtime_upgrade();
        assert_eq!(ShortParamsStore::<Test>::get(), ShortParams::default());
        assert_eq!(LongParamsStore::<Test>::get(), LongParams::default());
        assert_eq!(LendingParamsStore::<Test>::get(), LendingParams::default());
        for stored in [
            IsShortingEnabled::<Test>::exists(),
            IsLongingEnabled::<Test>::exists(),
            IsBuyLongingEnabled::<Test>::exists(),
        ] {
            assert!(stored);
        }
        assert!(!IsShortingEnabled::<Test>::get());
        assert!(!IsLongingEnabled::<Test>::get());
        assert!(!IsBuyLongingEnabled::<Test>::get());
        // The funding switch starts at lift-funded shorts.
        assert!(crate::ShortFunding::<Test>::exists());
        assert_eq!(
            crate::ShortFunding::<Test>::get(),
            crate::types::ShortKind::Lift
        );
        // Yield multipliers default to today's hardcoded 2×.
        assert!(crate::ShortYieldPerRootProportion::<Test>::exists());
        assert!(crate::LongYieldPerRootProportion::<Test>::exists());
        assert_eq!(crate::ShortYieldPerRootProportion::<Test>::get(), 2);
        assert_eq!(crate::LongYieldPerRootProportion::<Test>::get(), 2);
        // The migration records the latest layout at the current storage version.
        assert_eq!(
            StorageVersion::get::<Lending>(),
            StorageVersion::new(crate::migrations::VERSION)
        );
    });
}

/// Karl-era intermediate testnets that already stamped storage v5 without a
/// ScheduleTicket backfill must still get tickets on the next upgrade.
#[test]
fn schedule_ticket_backfill_runs_even_when_already_at_v5() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        // Drop the ticket while leaving the Schedule row — the Karl-era gap.
        ScheduleTicket::<Test>::remove((Lane::Charge, Side::Short, netuid, alice()));
        ScheduleTicket::<Test>::remove((Lane::ShortEnd, Side::Short, netuid, alice()));
        assert!(!ScheduleTicket::<Test>::contains_key((
            Lane::Charge,
            Side::Short,
            netuid,
            alice()
        )));
        // Pretend Karl already advanced the pallet to v5.
        StorageVersion::new(5).put::<Lending>();
        Lending::on_runtime_upgrade();
        assert!(
            ScheduleTicket::<Test>::contains_key((Lane::Charge, Side::Short, netuid, alice())),
            "idempotent backfill must restore the charge ticket"
        );
        assert!(
            ScheduleTicket::<Test>::contains_key((Lane::ShortEnd, Side::Short, netuid, alice())),
            "idempotent backfill must restore the end ticket"
        );
        let (window, place) =
            ScheduleTicket::<Test>::get((Lane::Charge, Side::Short, netuid, alice())).unwrap();
        assert_eq!(u64::from_be_bytes(window), pos.charge_by);
        assert!(Schedule::<Test>::contains_key((
            Lane::Charge,
            window,
            place,
            (Side::Short, netuid, alice())
        )));
        assert_eq!(
            StorageVersion::get::<Lending>(),
            StorageVersion::new(crate::migrations::VERSION)
        );
    });
}

#[test]
fn migration_seeds_settle_averages_for_trading_subnets_and_keeps_history() {
    new_test_ext().execute_with(|| {
        let active = lending_subnet();
        let pinned = U64F64::from_num(0.42);
        let pinned_alpha = 123_456u64;
        ShortSettlePrice::<Test>::insert(active, pinned);
        ShortSettleAlpha::<Test>::insert(active, pinned_alpha);

        let missing = another_subnet(9);
        ShortSettlePrice::<Test>::remove(missing);
        ShortSettleAlpha::<Test>::remove(missing);
        assert!(Lending::trading_is_active(missing));

        let pretrading = another_subnet(10);
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(pretrading);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(pretrading, false);
        ShortSettlePrice::<Test>::remove(pretrading);
        ShortSettleAlpha::<Test>::remove(pretrading);

        #[cfg(feature = "try-runtime")]
        let before = migrations::before::<Test>();
        Lending::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(migrations::ensure_initialized::<Test>(before));

        assert_eq!(ShortSettlePrice::<Test>::get(active), Some(pinned));
        assert_eq!(ShortSettleAlpha::<Test>::get(active), Some(pinned_alpha));
        assert!(ShortSettlePrice::<Test>::contains_key(missing));
        assert!(ShortSettleAlpha::<Test>::contains_key(missing));
        assert!(!ShortSettlePrice::<Test>::contains_key(pretrading));
        assert!(!ShortSettleAlpha::<Test>::contains_key(pretrading));
        assert_eq!(
            StorageVersion::get::<Lending>(),
            StorageVersion::new(crate::migrations::VERSION)
        );
    });
}

#[test]
fn settle_averages_update_each_block_with_zero_positions() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(ShortSettlePrice::<Test>::contains_key(netuid));
        pallet_subtensor::SubnetMovingAlpha::<Test>::set(substrate_fixed::types::I96F32::from_num(
            0.5,
        ));
        pallet_subtensor::EMAPriceHalvingBlocks::<Test>::insert(netuid, 10);
        let old = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let old_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        set_spot(netuid, 0.2);
        let current = spot(netuid);
        let current_alpha = pool_alpha(netuid);
        // Capture the step on the block the hook will run, then run only that hook.
        begin_block(System::block_number() + 1);
        let step = SubtensorModule::moving_price_step(netuid).unwrap();
        Lending::on_initialize(System::block_number());
        let next = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let next_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let expected = step * current + (U64F64::from_num(1) - step) * old;
        let expected_alpha = step * U64F64::from_num(current_alpha)
            + (U64F64::from_num(1) - step) * U64F64::from_num(old_alpha);
        let tolerance = U64F64::from_num(1) / U64F64::from_num(1u64 << 32);
        assert!(
            next.saturating_sub(expected) <= tolerance
                || expected.saturating_sub(next) <= tolerance
        );
        assert_eq!(next_alpha, expected_alpha.to_num::<u64>());
        assert_invariants();
    });
}

#[test]
fn every_setter_is_root_only() {
    new_test_ext().execute_with(|| {
        let signed = || RuntimeOrigin::signed(alice());
        assert_noop!(
            Lending::set_is_shorting_enabled(signed(), true),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_short_params(signed(), ShortParams::default()),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_lending_params(signed(), LendingParams::default()),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_is_shorting_enabled(RuntimeOrigin::none(), true),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_is_longing_enabled(signed(), true),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_is_longing_enabled(RuntimeOrigin::none(), true),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_long_params(signed(), LongParams::default()),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_short_yield_per_root_proportion(signed(), 3),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_long_yield_per_root_proportion(signed(), 3),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_short_yield_per_root_proportion(RuntimeOrigin::none(), 3),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::set_long_yield_per_root_proportion(RuntimeOrigin::none(), 3),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn set_short_yield_per_root_proportion_applies_and_emits_its_event() {
    new_test_ext().execute_with(|| {
        assert_eq!(crate::ShortYieldPerRootProportion::<Test>::get(), 2);
        System::reset_events();
        assert_ok!(Lending::set_short_yield_per_root_proportion(
            RuntimeOrigin::root(),
            5
        ));
        assert_eq!(crate::ShortYieldPerRootProportion::<Test>::get(), 5);
        // The long multiplier is unchanged.
        assert_eq!(crate::LongYieldPerRootProportion::<Test>::get(), 2);
        assert_eq!(
            lending_events(),
            vec![Event::ShortYieldPerRootProportionSet { old: 2, new: 5 }]
        );
    });
}

#[test]
fn set_long_yield_per_root_proportion_applies_and_emits_its_event() {
    new_test_ext().execute_with(|| {
        assert_eq!(crate::LongYieldPerRootProportion::<Test>::get(), 2);
        System::reset_events();
        assert_ok!(Lending::set_long_yield_per_root_proportion(
            RuntimeOrigin::root(),
            7
        ));
        assert_eq!(crate::LongYieldPerRootProportion::<Test>::get(), 7);
        assert_eq!(crate::ShortYieldPerRootProportion::<Test>::get(), 2);
        assert_eq!(
            lending_events(),
            vec![Event::LongYieldPerRootProportionSet { old: 2, new: 7 }]
        );
    });
}

#[test]
fn yield_per_root_proportion_setters_refuse_out_of_range_values() {
    new_test_ext().execute_with(|| {
        let max = crate::params::MAX_YIELD_PER_ROOT_PROPORTION;
        assert_ok!(Lending::set_short_yield_per_root_proportion(
            RuntimeOrigin::root(),
            0
        ));
        assert_ok!(Lending::set_short_yield_per_root_proportion(
            RuntimeOrigin::root(),
            max
        ));
        assert_noop!(
            Lending::set_short_yield_per_root_proportion(RuntimeOrigin::root(), max + 1),
            Error::<Test>::InvalidParams
        );
        assert_ok!(Lending::set_long_yield_per_root_proportion(
            RuntimeOrigin::root(),
            0
        ));
        assert_ok!(Lending::set_long_yield_per_root_proportion(
            RuntimeOrigin::root(),
            max
        ));
        assert_noop!(
            Lending::set_long_yield_per_root_proportion(RuntimeOrigin::root(), max + 1),
            Error::<Test>::InvalidParams
        );
    });
}

#[test]
fn each_yield_multiplier_affects_only_its_own_side() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_root_proportion(netuid, 0.5);
        // Shorts use measured yield (seeded 2,000). Longs still use root-proportion ×
        // LongYieldPerRootProportion (default 2 → 10,000 bps at r = 0.5).
        set_measured_yield(netuid, 2_000);
        let market = Lending::market_view(netuid).unwrap();
        assert_eq!(
            (market.staker_yield_bps, market.long_staker_yield_bps),
            (2_000, 10_000)
        );
        assert_eq!(
            (market.base_rate_bps, market.long_base_rate_bps),
            (2_000, 10_000)
        );

        // With an EMA already stored, ShortYieldPerRootProportion does not move the
        // short yield or base (it only seeds the no-sample fallback).
        assert_ok!(Lending::set_short_yield_per_root_proportion(
            RuntimeOrigin::root(),
            4
        ));
        let market = Lending::market_view(netuid).unwrap();
        assert_eq!(market.staker_yield_bps, 2_000);
        assert_eq!(market.long_staker_yield_bps, 10_000);
        assert_eq!(market.base_rate_bps, 2_000);
        assert_eq!(market.long_base_rate_bps, 10_000);

        // Raise only the long multiplier: long yield and base move, short stays.
        assert_ok!(Lending::set_long_yield_per_root_proportion(
            RuntimeOrigin::root(),
            1
        ));
        let market = Lending::market_view(netuid).unwrap();
        assert_eq!(market.staker_yield_bps, 2_000);
        assert_eq!(market.long_staker_yield_bps, 5_000);
        assert_eq!(market.base_rate_bps, 2_000);
        // Long APR is 1,800: max(1,800, 5,000) = 5,000 under the 20,000 long cap.
        assert_eq!(market.long_base_rate_bps, 5_000);

        // Measured yield still drives the short base when it changes.
        set_measured_yield(netuid, 7_500);
        let market = Lending::market_view(netuid).unwrap();
        assert_eq!(market.staker_yield_bps, 7_500);
        assert_eq!(market.base_rate_bps, 7_500);
        assert_eq!(market.long_base_rate_bps, 5_000);
    });
}

#[test]
fn the_two_switches_are_set_apart_and_each_emits_its_own_event() {
    new_test_ext().execute_with(|| {
        for enabled in [true, true, false, true] {
            System::reset_events();
            assert_ok!(Lending::set_is_longing_enabled(
                RuntimeOrigin::root(),
                enabled
            ));
            assert_eq!(IsLongingEnabled::<Test>::get(), enabled);
            // The shorting switch does not follow it.
            assert!(!IsShortingEnabled::<Test>::get());
            assert_eq!(
                lending_events(),
                vec![Event::IsLongingEnabledSet { enabled }]
            );
        }
        assert_ok!(Lending::set_is_longing_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert!(IsShortingEnabled::<Test>::get() && !IsLongingEnabled::<Test>::get());
    });
}

#[test]
fn with_both_switches_off_no_position_opens_and_every_other_call_finds_none() {
    new_test_ext().execute_with(|| {
        // The state after genesis and after the upgrade: both switches off. Make a subnet
        // that would take positions of either side.
        let netuid = long_subnet();
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(Lending::set_is_longing_enabled(
            RuntimeOrigin::root(),
            false
        ));
        let signed = || RuntimeOrigin::signed(alice());
        // Every short call fails with a clear error.
        assert_noop!(
            Lending::open_short(signed(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::ShortingDisabled
        );
        assert_noop!(
            Lending::close_short(signed(), netuid, u64::MAX),
            Error::<Test>::NoPosition
        );
        // Every long call fails with a clear error.
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::LongingDisabled
        );
        assert_noop!(
            Lending::close_long(signed(), netuid),
            Error::<Test>::NoPosition
        );
        // The quotes fail as the opens do.
        assert_noop!(
            Lending::quote_open_short(netuid, Q),
            Error::<Test>::ShortingDisabled
        );
        assert_noop!(
            Lending::quote_open_long(netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::LongingDisabled
        );
        assert_invariants();
    });
}

#[test]
fn set_long_params_applies_at_once_and_emits_its_event() {
    new_test_ext().execute_with(|| {
        let old = LongParamsStore::<Test>::get();
        let short = ShortParamsStore::<Test>::get();
        let new = LongParams {
            dump_cover_bps: 20_000,
            max_long_share_bps: 5_000,
            max_long_duration_blocks: 100_000,
            apr_bps: 1_800,
            rate_cap_bps: 1_800,
        };
        System::reset_events();
        assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), new.clone()));
        assert_eq!(LongParamsStore::<Test>::get(), new);
        // The short parameters are their own store.
        assert_eq!(ShortParamsStore::<Test>::get(), short);
        assert_eq!(
            lending_events(),
            vec![Event::LongParamsSet {
                old,
                new: new.clone()
            }]
        );
        assert_invariants();
    });
}

#[test]
fn set_long_params_refuses_every_field_outside_its_bounds() {
    new_test_ext().execute_with(|| {
        let base = LongParams::default();
        let mut below_apr = base.clone();
        below_apr.rate_cap_bps = below_apr.apr_bps - 1;
        assert_noop!(
            Lending::set_long_params(RuntimeOrigin::root(), below_apr),
            Error::<Test>::InvalidParams
        );
        // The dump cover starts at zero, which turns the check off: it has no lower bound.
        let bounds: [(fn(&mut LongParams, u32), u32, u32); 5] = [
            (|p, v| p.dump_cover_bps = v, 0, 100_000),
            (|p, v| p.max_long_share_bps = v, 1, 90_000),
            (|p, v| p.max_long_duration_blocks = v, 7_200, u32::MAX),
            (|p, v| p.apr_bps = v, 1, 10_000),
            (|p, v| p.rate_cap_bps = v, 1_800, 10_000_000),
        ];
        for (field, (set, min, max)) in bounds.into_iter().enumerate() {
            for (value, ok) in [
                (Some(min), true),
                (Some(max), true),
                (min.checked_sub(1), false),
                (max.checked_add(1), false),
                (Some(u32::MAX), max == u32::MAX),
            ] {
                let Some(value) = value else { continue };
                let mut params = base.clone();
                set(&mut params, value);
                if field != 4 {
                    params.rate_cap_bps = params.rate_cap_bps.max(params.apr_bps);
                }
                if ok {
                    assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), params));
                } else {
                    assert_noop!(
                        Lending::set_long_params(RuntimeOrigin::root(), params),
                        Error::<Test>::InvalidParams
                    );
                }
            }
        }
    });
}

#[test]
fn set_is_shorting_enabled_sets_the_switch_and_emits_its_event() {
    new_test_ext().execute_with(|| {
        for enabled in [true, true, false, true] {
            System::reset_events();
            assert_ok!(Lending::set_is_shorting_enabled(
                RuntimeOrigin::root(),
                enabled
            ));
            assert_eq!(IsShortingEnabled::<Test>::get(), enabled);
            assert_eq!(
                lending_events(),
                vec![Event::IsShortingEnabledSet { enabled }]
            );
        }
    });
}

#[test]
fn set_short_params_applies_at_once_and_emits_its_event() {
    new_test_ext().execute_with(|| {
        let old = ShortParamsStore::<Test>::get();
        let new = ShortParams {
            cover_bps: 20_000,
            max_short_share_bps: 5_000,
            max_short_duration_blocks: 100_000,
        };
        System::reset_events();
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            new.clone()
        ));
        assert_eq!(ShortParamsStore::<Test>::get(), new);
        assert_eq!(
            lending_events(),
            vec![Event::ShortParamsSet {
                old,
                new: new.clone()
            }]
        );
        assert_invariants();
    });
}

#[test]
fn set_short_params_refuses_every_field_outside_its_bounds() {
    new_test_ext().execute_with(|| {
        let base = ShortParams::default();
        let bounds: [(fn(&mut ShortParams, u32), u32, u32); 3] = [
            (|p, v| p.cover_bps = v, 10_000, 100_000),
            (|p, v| p.max_short_share_bps = v, 1, u32::MAX),
            (|p, v| p.max_short_duration_blocks = v, 7_200, u32::MAX),
        ];
        for (set, min, max) in bounds {
            for (value, ok) in [
                (Some(min), true),
                (Some(max), true),
                (min.checked_sub(1), false),
                (max.checked_add(1), false),
                (Some(u32::MAX), max == u32::MAX),
            ] {
                let Some(value) = value else { continue };
                let mut params = base.clone();
                set(&mut params, value);
                if ok {
                    assert_ok!(Lending::set_short_params(RuntimeOrigin::root(), params));
                } else {
                    assert_noop!(
                        Lending::set_short_params(RuntimeOrigin::root(), params),
                        Error::<Test>::InvalidParams
                    );
                }
            }
        }
    });
}

#[test]
fn set_lending_params_refuses_every_field_outside_its_bounds() {
    new_test_ext().execute_with(|| {
        let base = LendingParams::default();
        assert_eq!(lending(), base);
        // Every accepted value is live when the call returns.
        let check = |params: LendingParams, ok: bool| {
            if ok {
                assert_ok!(Lending::set_lending_params(
                    RuntimeOrigin::root(),
                    params.clone()
                ));
                assert_eq!(lending(), params);
            } else {
                assert_noop!(
                    Lending::set_lending_params(RuntimeOrigin::root(), params),
                    Error::<Test>::InvalidParams
                );
            }
        };
        for (value, ok) in [
            (RAO / 10, true),
            (10_000 * RAO, true),
            (RAO / 10 - 1, false),
            (10_000 * RAO + 1, false),
            (0, false),
        ] {
            check(
                LendingParams {
                    min_notional: value,
                    ..base.clone()
                },
                ok,
            );
        }
        for (value, ok) in [(1, true), (10_000, true), (0, false), (10_001, false)] {
            check(
                LendingParams {
                    apr_bps: value,
                    ..base.clone()
                },
                ok,
            );
        }
        for (value, ok) in [(0, true), (10_000, true), (10_001, false)] {
            check(
                LendingParams {
                    yield_margin_bps: value,
                    ..base.clone()
                },
                ok,
            );
        }
        // The cap's lower bound is the APR of the same group. Its upper bound is
        // 10,000,000 bps: 100,000% a year.
        for (apr, cap, ok) in [
            (2_000, 2_000, true),
            (2_000, 1_999, false),
            (2_000, 1_000_000, true),
            (2_000, 10_000_000, true),
            (2_000, 10_000_001, false),
            (2_000, u32::MAX, false),
            (10_000, 9_999, false),
            (1, 1, true),
        ] {
            check(
                LendingParams {
                    apr_bps: apr,
                    rate_cap_bps: cap,
                    ..base.clone()
                },
                ok,
            );
        }
        for (value, ok) in [(1, true), (7_200, true), (0, false), (7_201, false)] {
            check(
                LendingParams {
                    charge_interval_blocks: value,
                    ..base.clone()
                },
                ok,
            );
        }
        assert_invariants();
    });
}

// There is no delay on any parameter change. A change that raises a rate is live in the
// call that makes it, as a change that lowers one is: nothing waits and nothing is pending.
#[test]
fn every_change_of_the_lending_parameters_applies_at_once() {
    let changes: [fn(&mut LendingParams); 8] = [
        |p| p.apr_bps += 1,
        |p| p.apr_bps -= 1,
        |p| p.yield_margin_bps += 1,
        |p| p.yield_margin_bps -= 1,
        |p| p.rate_cap_bps += 1,
        |p| p.rate_cap_bps -= 1,
        |p| p.min_notional += 1,
        |p| p.charge_interval_blocks = 360,
    ];
    for change in changes {
        new_test_ext().execute_with(|| {
            let old = lending();
            let mut new = old.clone();
            change(&mut new);
            System::set_block_number(100);
            System::reset_events();
            assert_ok!(Lending::set_lending_params(
                RuntimeOrigin::root(),
                new.clone()
            ));
            assert_eq!(lending(), new);
            assert_eq!(
                lending_events(),
                vec![Event::LendingParamsSet {
                    old,
                    new: new.clone()
                }]
            );
            // Later blocks change nothing: no group was waiting.
            System::reset_events();
            run_lending_to(100 + 21_601);
            assert_eq!(lending(), new);
            assert!(lending_events().is_empty());
            assert_invariants();
        });
    }
}

// A higher measured yield applies to an open short from the next block: the charge that
// follows the change accrues the blocks after it at the new rate.
#[test]
fn a_raise_of_the_rate_is_charged_from_the_next_block() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        open_standard(alice(), netuid);
        run_lending_to(901);
        // Short base tracks measured yield, not apr_bps.
        set_measured_yield(netuid, 4_000);
        assert_eq!(Lending::market_view(netuid).unwrap().base_rate_bps, 4_000);
        let pos = position(alice(), netuid).unwrap();
        // 900 blocks at this fixture's 20% and 900 blocks at 40%, at the live slow price.
        let price = Lending::short_interest_price(netuid);
        let mut sums = flat_sums_at(2_000, 900, price);
        sums.step(4_000, 20_000, 900, price);
        let owed = crate::math::accrue(pos.opening_tao(), pos.q, pos.holdings(), &sums, 0).owed;
        System::reset_events();
        run_lending_to(1_801);
        let charged: Vec<(U256, u64)> = lending_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::InterestCharged { who, tao, .. } => Some((who, tao)),
                _ => None,
            })
            .collect();
        assert_eq!(charged, vec![(alice(), owed)]);
        assert_invariants();
    });
}

#[test]
fn an_invalid_group_changes_nothing() {
    new_test_ext().execute_with(|| {
        let live = lending();
        assert_noop!(
            Lending::set_lending_params(
                RuntimeOrigin::root(),
                LendingParams {
                    apr_bps: 0,
                    ..live.clone()
                }
            ),
            Error::<Test>::InvalidParams
        );
        assert_eq!(lending(), live);
    });
}

// The per-block work budgets are gone: no position waits for a later block because a block
// is full. A chain that ran an earlier build may still store them; the start-up step of the
// next upgrade removes them and touches nothing else.
#[test]
fn an_upgrade_removes_the_work_budgets_of_an_earlier_build() {
    new_test_ext().execute_with(|| {
        let key = frame_support::storage::storage_prefix(
            <Lending as frame_support::traits::PalletInfoAccess>::name().as_bytes(),
            b"WorkBudgetsStore",
        );
        frame_support::storage::unhashed::put(&key, &(32u32, 16u32));
        let short = ShortParamsStore::<Test>::get();
        Lending::on_runtime_upgrade();
        assert!(!frame_support::storage::unhashed::exists(&key));
        assert_eq!(ShortParamsStore::<Test>::get(), short);
        assert_invariants();
    });
}
