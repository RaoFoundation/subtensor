//! The root setters: the bounds of every parameter, the events, the rate-tightening delay and
//! the clamp of the work budgets (spec sections 7 and 12, invariant 13).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok, traits::Hooks};
use sp_runtime::{BuildStorage, DispatchError};

use super::{mock::*, setup::*};
use crate::{
    Error, Event, IsLongingEnabled, IsShortingEnabled, LendingParamsStore, LongParamsStore,
    PendingLendingParams, ShortParamsStore, WorkBudgetsStore, migrations,
    params::{LendingParams, LongParams, ShortParams, WorkBudgets},
};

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
            }
        );
        assert_eq!(
            lending(),
            LendingParams {
                min_notional: 10 * RAO,
                apr_bps: 2_000,
                yield_margin_bps: 500,
                rate_cap_bps: 20_000,
                rate_delay_blocks: 21_600,
                charge_interval_blocks: 1_800,
            }
        );
        assert_eq!(
            Lending::work_budgets(),
            WorkBudgets {
                max_charges_per_block: 32,
                max_expiries_per_block: 16,
            }
        );
        assert!(PendingLendingParams::<Test>::get().is_none());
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
        assert!(WorkBudgetsStore::<Test>::exists());
        assert!(IsShortingEnabled::<Test>::exists());
        assert!(IsLongingEnabled::<Test>::exists());
    });
    // A chain that gets the pallet in an upgrade: nothing is stored before it.
    let storage = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();
    sp_io::TestExternalities::new(storage).execute_with(|| {
        assert!(!ShortParamsStore::<Test>::exists());
        assert!(!LongParamsStore::<Test>::exists());
        assert!(!LendingParamsStore::<Test>::exists());
        assert!(!WorkBudgetsStore::<Test>::exists());
        assert!(!IsShortingEnabled::<Test>::exists());
        assert!(!IsLongingEnabled::<Test>::exists());
        Lending::on_runtime_upgrade();
        assert_eq!(ShortParamsStore::<Test>::get(), ShortParams::default());
        assert_eq!(LongParamsStore::<Test>::get(), LongParams::default());
        assert_eq!(LendingParamsStore::<Test>::get(), LendingParams::default());
        assert_eq!(WorkBudgetsStore::<Test>::get(), WorkBudgets::default());
        // The first upgrade writes the dump cover at its launch value.
        assert_eq!(LongParamsStore::<Test>::get().dump_cover_bps, 10_000);
        // Both switches are stored, and off, after the upgrade.
        assert!(IsShortingEnabled::<Test>::exists() && !IsShortingEnabled::<Test>::get());
        assert!(IsLongingEnabled::<Test>::exists() && !IsLongingEnabled::<Test>::get());
    });
}

// `dump_cover_bps` is the first field of the stored long parameters. The cover multiple of
// the first design (40,000 at launch) was in that place. A chain that stored the long
// parameters under that design reads the old value as the dump cover until root sets it:
// the initialisation never rewrites stored parameters. No live chain has the pallet. A
// genesis and the first upgrade write 10,000.
#[test]
fn a_chain_with_the_first_long_parameters_reads_its_cover_multiple_as_the_dump_cover() {
    new_test_ext().execute_with(|| {
        // A genesis writes the launch value.
        assert_eq!(LongParamsStore::<Test>::get().dump_cover_bps, 10_000);
        // The stored bytes of the first design: the cover multiple, the lift cap and the
        // duration, each a `u32`.
        frame_support::storage::unhashed::put(
            &LongParamsStore::<Test>::hashed_key(),
            &(40_000u32, 100u32, 50_400u32),
        );
        Lending::on_runtime_upgrade();
        assert_eq!(
            LongParamsStore::<Test>::get(),
            LongParams {
                dump_cover_bps: 40_000,
                max_long_share_bps: 100,
                max_long_duration_blocks: 50_400,
            }
        );
        // Root sets the launch value.
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            LongParams::default()
        ));
        assert_eq!(LongParamsStore::<Test>::get().dump_cover_bps, 10_000);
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
        // A loosening, so it is live at once.
        let params = LendingParams {
            min_notional: RAO,
            apr_bps: 100,
            yield_margin_bps: 0,
            rate_cap_bps: 100,
            rate_delay_blocks: 30_000,
            charge_interval_blocks: 1,
        };
        let budgets = WorkBudgets {
            max_charges_per_block: 3,
            max_expiries_per_block: 2,
        };
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            short.clone()
        ));
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            params.clone()
        ));
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            budgets.clone()
        ));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        let long = LongParams {
            dump_cover_bps: 30_000,
            max_long_share_bps: 2_500,
            max_long_duration_blocks: 9_000,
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
        assert_eq!(WorkBudgetsStore::<Test>::get(), budgets);
        // A switch root turned on stays on.
        assert!(IsShortingEnabled::<Test>::get());
        assert!(IsLongingEnabled::<Test>::get());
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
            Lending::set_work_budgets(signed(), WorkBudgets::default()),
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
        // The dump cover starts at zero, which turns the check off: it has no lower bound.
        let bounds: [(fn(&mut LongParams, u32), u32, u32); 3] = [
            (|p, v| p.dump_cover_bps = v, 0, 100_000),
            (|p, v| p.max_long_share_bps = v, 1, 10_000),
            (|p, v| p.max_long_duration_blocks = v, 7_200, 2_628_000),
        ];
        for (set, min, max) in bounds {
            for (value, ok) in [
                (Some(min), true),
                (Some(max), true),
                (min.checked_sub(1), false),
                (Some(max + 1), false),
                (Some(u32::MAX), false),
            ] {
                let Some(value) = value else { continue };
                let mut params = base.clone();
                set(&mut params, value);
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
            (|p, v| p.max_short_share_bps = v, 1, 10_000),
            (|p, v| p.max_short_duration_blocks = v, 7_200, 2_628_000),
        ];
        for (set, min, max) in bounds {
            for (value, ok) in [
                (min, true),
                (max, true),
                (min - 1, false),
                (max + 1, false),
                (u32::MAX, false),
            ] {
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
        // With no delay in force every accepted value applies at once.
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            LendingParams {
                rate_delay_blocks: 0,
                ..LendingParams::default()
            }
        ));
        // Loosen first: the delay just cut still waits its old value.
        Lending::on_initialize(1 + 21_600);
        let base = LendingParams {
            rate_delay_blocks: 0,
            ..LendingParams::default()
        };
        assert_eq!(lending(), base);
        let check = |params: LendingParams, ok: bool| {
            if ok {
                assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), params));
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
        // The cap's lower bound is the APR of the same group.
        for (apr, cap, ok) in [
            (2_000, 2_000, true),
            (2_000, 1_999, false),
            (2_000, 1_000_000, true),
            (2_000, 1_000_001, false),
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
        for (value, ok) in [(0, true), (216_000, true), (216_001, false)] {
            check(
                LendingParams {
                    rate_delay_blocks: value,
                    ..base.clone()
                },
                ok,
            );
            // Back to no delay; that cut waits the delay just set.
            if ok && value > 0 {
                assert_ok!(Lending::set_lending_params(
                    RuntimeOrigin::root(),
                    base.clone()
                ));
                Lending::on_initialize(System::block_number() + u64::from(value));
                assert_eq!(lending(), base);
            }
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

#[test]
fn a_loosening_applies_at_once() {
    new_test_ext().execute_with(|| {
        let old = lending();
        let new = LendingParams {
            min_notional: RAO,
            apr_bps: 1_000,
            yield_margin_bps: 100,
            rate_cap_bps: 10_000,
            // A longer delay is not a tightening.
            rate_delay_blocks: 30_000,
            charge_interval_blocks: 360,
        };
        assert!(!new.tightens(&old));
        System::reset_events();
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            new.clone()
        ));
        assert_eq!(lending(), new);
        assert!(PendingLendingParams::<Test>::get().is_none());
        assert_eq!(
            lending_events(),
            vec![Event::LendingParamsSet {
                old,
                new: new.clone()
            }]
        );
        assert_invariants();
    });
}

#[test]
fn each_tightening_waits_the_delay_and_applies_at_its_block() {
    let tightenings: [fn(&mut LendingParams); 4] = [
        |p| p.apr_bps += 1,
        |p| p.yield_margin_bps += 1,
        |p| p.rate_cap_bps += 1,
        |p| p.rate_delay_blocks -= 1,
    ];
    for tighten in tightenings {
        new_test_ext().execute_with(|| {
            let old = lending();
            let mut new = old.clone();
            tighten(&mut new);
            assert!(new.tightens(&old));
            System::set_block_number(100);
            System::reset_events();
            assert_ok!(Lending::set_lending_params(
                RuntimeOrigin::root(),
                new.clone()
            ));
            // Three days: the delay in force at the call.
            let apply_at = 100 + 21_600;
            assert_eq!(
                lending_events(),
                vec![Event::LendingParamsScheduled {
                    old: old.clone(),
                    new: new.clone(),
                    apply_at
                }]
            );
            assert_eq!(lending(), old);
            assert_eq!(
                PendingLendingParams::<Test>::get(),
                Some((new.clone(), apply_at))
            );
            assert_invariants();

            // Never before its block.
            System::reset_events();
            run_lending_to(apply_at - 1);
            assert_eq!(lending(), old);
            assert!(lending_events().is_empty());
            assert_invariants();

            run_lending_to(apply_at);
            assert_eq!(lending(), new);
            assert!(PendingLendingParams::<Test>::get().is_none());
            assert_eq!(
                lending_events(),
                vec![Event::LendingParamsSet {
                    old,
                    new: new.clone()
                }]
            );
            assert_invariants();
        });
    }
}

#[test]
fn a_cut_of_the_delay_waits_the_old_delay() {
    new_test_ext().execute_with(|| {
        let old = lending();
        let new = LendingParams {
            rate_delay_blocks: 0,
            ..old.clone()
        };
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            new.clone()
        ));
        // Still the three days, so a raise cannot be rushed through a shortened delay.
        let raise = LendingParams {
            apr_bps: 9_000,
            ..new.clone()
        };
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            raise.clone()
        ));
        assert_eq!(lending(), old);
        assert_eq!(
            PendingLendingParams::<Test>::get(),
            Some((raise.clone(), 1 + 21_600))
        );
        run_lending_to(21_600);
        assert_eq!(lending(), old);
        run_lending_to(21_601);
        assert_eq!(lending(), raise);
        // With no delay in force a tightening is live at once.
        let again = LendingParams {
            apr_bps: 9_500,
            ..raise.clone()
        };
        System::reset_events();
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            again.clone()
        ));
        assert_eq!(lending(), again);
        assert_eq!(
            lending_events(),
            vec![Event::LendingParamsSet {
                old: raise,
                new: again
            }]
        );
        assert_invariants();
    });
}

#[test]
fn a_later_call_replaces_a_pending_group() {
    new_test_ext().execute_with(|| {
        let live = lending();
        let first = LendingParams {
            apr_bps: 3_000,
            ..live.clone()
        };
        assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), first));
        // A second tightening replaces the first and restarts the wait.
        System::set_block_number(500);
        let second = LendingParams {
            apr_bps: 4_000,
            min_notional: 20 * RAO,
            ..live.clone()
        };
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            second.clone()
        ));
        assert_eq!(
            PendingLendingParams::<Test>::get(),
            Some((second, 500 + 21_600))
        );
        assert_eq!(lending(), live);
        // A loosening applies at once and drops the pending group: the newest call is the
        // whole group root wants.
        let loosened = LendingParams {
            min_notional: 5 * RAO,
            ..live.clone()
        };
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            loosened.clone()
        ));
        assert_eq!(lending(), loosened);
        assert!(PendingLendingParams::<Test>::get().is_none());
        run_lending_to(500 + 21_600 + 5);
        assert_eq!(lending(), loosened);
        assert_invariants();
    });
}

#[test]
fn an_invalid_group_changes_nothing_even_with_a_group_pending() {
    new_test_ext().execute_with(|| {
        let live = lending();
        let pending = LendingParams {
            apr_bps: 3_000,
            ..live.clone()
        };
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            pending.clone()
        ));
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
        assert_eq!(
            PendingLendingParams::<Test>::get(),
            Some((pending, 1 + 21_600))
        );
    });
}

#[test]
fn work_budgets_are_clamped_to_their_hard_maxima() {
    new_test_ext().execute_with(|| {
        let within = WorkBudgets {
            max_charges_per_block: 7,
            max_expiries_per_block: 5,
        };
        System::reset_events();
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            within.clone()
        ));
        assert_eq!(WorkBudgetsStore::<Test>::get(), within);
        assert_eq!(Lending::work_budgets(), within);
        // The spec lists no event for the budgets.
        assert!(lending_events().is_empty());

        // The hard maxima themselves are accepted as they are.
        let at_max = WorkBudgets {
            max_charges_per_block: MAX_CHARGES_LIMIT,
            max_expiries_per_block: MAX_EXPIRIES_LIMIT,
        };
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            at_max.clone()
        ));
        assert_eq!(WorkBudgetsStore::<Test>::get(), at_max);

        // Above them, each budget is stored as its maximum.
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            WorkBudgets {
                max_charges_per_block: MAX_CHARGES_LIMIT + 1,
                max_expiries_per_block: u32::MAX,
            }
        ));
        assert_eq!(WorkBudgetsStore::<Test>::get(), at_max);
        assert_eq!(Lending::work_budgets(), at_max);

        // A stored budget above the maximum (a runtime that lowered its constant) is clamped
        // when it is read.
        WorkBudgetsStore::<Test>::put(WorkBudgets {
            max_charges_per_block: u32::MAX,
            max_expiries_per_block: u32::MAX,
        });
        assert_eq!(Lending::work_budgets(), at_max);
        assert_invariants();
    });
}

#[test]
fn a_work_budget_of_zero_is_refused() {
    new_test_ext().execute_with(|| {
        let base = WorkBudgets::default();
        for budgets in [
            WorkBudgets {
                max_charges_per_block: 0,
                ..base.clone()
            },
            WorkBudgets {
                max_expiries_per_block: 0,
                ..base.clone()
            },
        ] {
            assert_noop!(
                Lending::set_work_budgets(RuntimeOrigin::root(), budgets),
                Error::<Test>::InvalidParams
            );
        }
        assert_eq!(WorkBudgetsStore::<Test>::get(), base);
    });
}
