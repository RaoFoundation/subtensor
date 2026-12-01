//! Root setters (I26): origins, bounds at the edges and the pending-apply cycle.

use frame_support::{assert_noop, assert_ok, dispatch::DispatchResult};
use sp_runtime::DispatchError;

use super::mock::*;
use crate::{
    DeregParamsStore, Error, Event, IsShortingEnabled, LendingParamsStore, LongParamsStore,
    LongsEnabled, PendingDeregParams, PendingLendingParams, PendingLongParams, PendingShortParams,
    ShortParamsStore,
    params::{DeregParams, LendingParams, LongParams, RAO, ShortParams},
};

fn root() -> RuntimeOrigin {
    RuntimeOrigin::root()
}

fn set_lending(p: LendingParams) -> DispatchResult {
    Lending::set_lending_params(root(), p)
}
fn set_short(p: ShortParams) -> DispatchResult {
    Lending::set_short_params(root(), p)
}
fn set_long(p: LongParams) -> DispatchResult {
    Lending::set_long_params(root(), p)
}
fn set_dereg(p: DeregParams) -> DispatchResult {
    Lending::set_dereg_params(root(), p)
}

/// Through the setter, `field` accepts exactly `[min, max]` around an otherwise valid `base`.
fn check_edges<P: Clone>(
    name: &str,
    base: &P,
    (min, max): (u64, u64),
    field: impl Fn(&mut P, u64),
    call: impl Fn(P) -> DispatchResult,
) {
    let with = |v: u64| {
        let mut p = base.clone();
        field(&mut p, v);
        call(p)
    };
    assert_eq!(with(min), Ok(()), "{name} min");
    assert_eq!(with(max), Ok(()), "{name} max");
    assert_noop!(with(max + 1), Error::<Test>::InvalidParams);
    if min > 0 {
        assert_noop!(with(min - 1), Error::<Test>::InvalidParams);
    }
}

#[test]
fn every_root_call_rejects_signed_and_unsigned_origins() {
    migrated_ext().execute_with(|| {
        for origin in [RuntimeOrigin::signed(1), RuntimeOrigin::none()] {
            assert_noop!(
                Lending::set_is_shorting_enabled(origin.clone(), true),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Lending::set_longs_enabled(origin.clone(), true),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Lending::set_lending_params(origin.clone(), LendingParams::default()),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Lending::set_short_params(origin.clone(), ShortParams::default()),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Lending::set_long_params(origin.clone(), LongParams::default()),
                DispatchError::BadOrigin
            );
            assert_noop!(
                Lending::set_dereg_params(origin, DeregParams::default()),
                DispatchError::BadOrigin
            );
        }
        assert!(!IsShortingEnabled::<Test>::get());
        assert!(!LongsEnabled::<Test>::get());
        assert!(lending_events().is_empty());
    });
}

#[test]
fn set_lending_params_bounds_at_the_edges() {
    migrated_ext().execute_with(|| {
        let base = LendingParams::default();
        let c = set_lending;
        // The base APR's upper edge needs a cap that admits it.
        let wide = LendingParams {
            rate_cap_bps: 1_000_000,
            ..Default::default()
        };
        check_edges(
            "apr_bps",
            &wide,
            (1, 10_000),
            |p, v| p.apr_bps = v as u32,
            c,
        );
        check_edges("rate_k", &base, (1, 8), |p, v| p.rate_k = v as u8, c);
        // The cap's lower edge is the base APR of the same value (2,000 at launch).
        check_edges(
            "rate_cap_bps",
            &base,
            (2_000, 1_000_000),
            |p, v| p.rate_cap_bps = v as u32,
            c,
        );
        check_edges(
            "rate_delay_blocks",
            &base,
            (0, 216_000),
            |p, v| p.rate_delay_blocks = v as u32,
            c,
        );
        check_edges(
            "charge_interval_blocks",
            &base,
            (1, 7_200),
            |p, v| p.charge_interval_blocks = v as u32,
            c,
        );
        check_edges(
            "min_pool_tao",
            &base,
            (100 * RAO, 100_000 * RAO),
            |p, v| p.min_pool_tao = v,
            c,
        );
        check_edges(
            "min_notional",
            &base,
            (RAO / 10, 10_000 * RAO),
            |p, v| p.min_notional = v,
            c,
        );
        check_edges("deposit", &base, (0, 10 * RAO), |p, v| p.deposit = v, c);
    });
}

/// The launch group with the three rate terms set; every other field is at its launch value.
fn with_terms(apr_bps: u32, rate_k: u8, rate_cap_bps: u32) -> LendingParams {
    LendingParams {
        apr_bps,
        rate_k,
        rate_cap_bps,
        ..Default::default()
    }
}

#[test]
fn the_rate_curve_is_set_within_its_bounds() {
    migrated_ext().execute_with(|| {
        // Lower terms do not tighten: the group is queued for the next block.
        assert_ok!(set_lending(with_terms(1_000, 1, 2_000)));
        assert_eq!(
            PendingLendingParams::<Test>::get(),
            Some((with_terms(1_000, 1, 2_000), 2))
        );
        // The widest terms raise the rate: queued for the launch delay of 21,600 blocks.
        assert_ok!(set_lending(with_terms(10_000, 8, 1_000_000)));
        assert_eq!(
            PendingLendingParams::<Test>::get(),
            Some((with_terms(10_000, 8, 1_000_000), 1 + 21_600))
        );
        // Each rejected call writes nothing: the pending group is the last accepted one.
        for rejected in [
            with_terms(2_000, 0, 20_000),
            with_terms(2_000, 9, 20_000),
            with_terms(0, 1, 20_000),
            with_terms(10_001, 1, 20_000),
            with_terms(2_000, 2, 1_000_001),
            // The cap may not be below the base APR, whichever of the two moved.
            with_terms(2_000, 2, 1_999),
            with_terms(10_000, 2, 9_999),
            with_terms(2_001, 2, 2_000),
        ] {
            assert_noop!(set_lending(rejected), Error::<Test>::InvalidParams);
        }
        assert_eq!(
            PendingLendingParams::<Test>::get(),
            Some((with_terms(10_000, 8, 1_000_000), 1 + 21_600))
        );
    });
}

#[test]
fn the_cap_admits_the_base_apr_under_the_live_and_the_new_group() {
    migrated_ext().execute_with(|| {
        set_live_lending(|p| {
            p.apr_bps = 5_000;
            p.rate_cap_bps = 5_000;
        });
        // Lowering both in one call leaves a cap below the live base APR: refused.
        assert_noop!(
            set_lending(with_terms(1_000, 1, 1_000)),
            Error::<Test>::InvalidParams
        );
        // Lowering the APR first, with the cap still at 5,000, is accepted.
        assert_ok!(set_lending(with_terms(1_000, 1, 5_000)));
        next_block();
        assert_eq!(
            LendingParamsStore::<Test>::get(),
            with_terms(1_000, 1, 5_000)
        );
        assert_ok!(set_lending(with_terms(1_000, 1, 1_000)));
    });
}

#[test]
fn the_launch_curve_is_the_spec_table() {
    migrated_ext().execute_with(|| {
        let live = LendingParamsStore::<Test>::get();
        assert_eq!(
            (live.apr_bps, live.rate_k, live.rate_cap_bps),
            (2_000, 1, 20_000)
        );
        // A raised rate waits three days.
        assert_eq!(live.rate_delay_blocks, 21_600);
        assert_eq!(PendingLendingParams::<Test>::get(), None);
    });
}

#[test]
fn set_short_params_bounds_at_the_edges() {
    migrated_ext().execute_with(|| {
        let base = ShortParams::default();
        let c = set_short;
        check_edges(
            "cover_bps",
            &base,
            (10_000, 100_000),
            |p, v| p.cover_bps = v as u32,
            c,
        );
        check_edges(
            "open_limit_bps",
            &base,
            (1, 1_000),
            |p, v| p.open_limit_bps = v as u32,
            c,
        );
    });
}

#[test]
fn set_long_params_bounds_at_the_edges_and_the_stress_floor_cross_check() {
    migrated_ext().execute_with(|| {
        let c = set_long;
        // Floor at its minimum, so `stress_bps` meets its own fixed bounds.
        let low_floor = LongParams {
            stress_floor_bps: 10_000,
            ..Default::default()
        };
        check_edges(
            "stress_bps",
            &low_floor,
            (10_000, 100_000),
            |p, v| p.stress_bps = v as u32,
            c,
        );
        // Stress at its maximum, so `stress_floor_bps` meets its own fixed bounds.
        let high_stress = LongParams {
            stress_bps: 100_000,
            ..Default::default()
        };
        check_edges(
            "stress_floor_bps",
            &high_stress,
            (10_000, 100_000),
            |p, v| p.stress_floor_bps = v as u32,
            c,
        );
        let base = LongParams::default();
        check_edges(
            "lift_cap_bps",
            &base,
            (1, 5_000),
            |p, v| p.lift_cap_bps = v as u32,
            c,
        );
        check_edges(
            "open_limit_bps",
            &base,
            (1, 1_000),
            |p, v| p.open_limit_bps = v as u32,
            c,
        );

        let with = |stress_bps, stress_floor_bps| {
            set_long(LongParams {
                stress_bps,
                stress_floor_bps,
                ..Default::default()
            })
        };
        assert_ok!(with(15_000, 15_000));
        assert_noop!(with(14_999, 15_000), Error::<Test>::InvalidParams);
        assert_noop!(with(20_000, 20_001), Error::<Test>::InvalidParams);
    });
}

#[test]
fn set_dereg_params_bounds_at_the_edges() {
    migrated_ext().execute_with(|| {
        let base = DeregParams::default();
        let c = set_dereg;
        // The upper edge is the runtime's `MaxLongPositionsCeiling` (1,024).
        check_edges(
            "max_long_positions_per_subnet",
            &base,
            (0, 1_024),
            |p, v| p.max_long_positions_per_subnet = v as u32,
            c,
        );
    });
}

#[test]
fn a_rejected_setter_writes_nothing() {
    migrated_ext().execute_with(|| {
        assert_noop!(
            set_lending(LendingParams {
                apr_bps: 0,
                ..Default::default()
            }),
            Error::<Test>::InvalidParams
        );
        assert_noop!(
            set_short(ShortParams {
                open_limit_bps: 0,
                ..Default::default()
            }),
            Error::<Test>::InvalidParams
        );
        assert_noop!(
            set_long(LongParams {
                lift_cap_bps: 0,
                ..Default::default()
            }),
            Error::<Test>::InvalidParams
        );
        assert_noop!(
            set_dereg(DeregParams {
                max_long_positions_per_subnet: 1_025,
            }),
            Error::<Test>::InvalidParams
        );
        assert_eq!(PendingLendingParams::<Test>::get(), None);
        assert_eq!(PendingShortParams::<Test>::get(), None);
        assert_eq!(PendingLongParams::<Test>::get(), None);
        assert_eq!(PendingDeregParams::<Test>::get(), None);
        next_block();
        assert!(lending_events().is_empty());
        assert_eq!(LendingParamsStore::<Test>::get(), LendingParams::default());
    });
}

#[test]
fn each_group_applies_in_the_next_block_with_exactly_one_event() {
    migrated_ext().execute_with(|| {
        // A lower base APR does not tighten: it is live in the next block.
        let lending = LendingParams {
            apr_bps: 1_500,
            ..Default::default()
        };
        let short = ShortParams {
            cover_bps: 30_000,
            ..Default::default()
        };
        let long = LongParams {
            lift_cap_bps: 500,
            ..Default::default()
        };
        let dereg = DeregParams {
            max_long_positions_per_subnet: 16,
        };
        assert_ok!(set_lending(lending.clone()));
        assert_ok!(set_short(short.clone()));
        assert_ok!(set_long(long.clone()));
        assert_ok!(set_dereg(dereg.clone()));

        // Nothing is live, and nothing is announced, in the block of the calls.
        assert_eq!(LendingParamsStore::<Test>::get(), LendingParams::default());
        assert_eq!(ShortParamsStore::<Test>::get(), ShortParams::default());
        assert_eq!(LongParamsStore::<Test>::get(), LongParams::default());
        assert_eq!(DeregParamsStore::<Test>::get(), DeregParams::default());
        assert!(lending_events().is_empty());

        next_block();
        assert_eq!(LendingParamsStore::<Test>::get(), lending);
        assert_eq!(ShortParamsStore::<Test>::get(), short);
        assert_eq!(LongParamsStore::<Test>::get(), long);
        assert_eq!(DeregParamsStore::<Test>::get(), dereg);
        assert_eq!(
            lending_events(),
            vec![
                Event::LendingParamsSet {
                    old: LendingParams::default(),
                    new: lending
                },
                Event::ShortParamsSet {
                    old: ShortParams::default(),
                    new: short
                },
                Event::LongParamsSet {
                    old: LongParams::default(),
                    new: long
                },
                Event::DeregParamsSet {
                    old: DeregParams::default(),
                    new: dereg
                },
            ]
        );
        assert_eq!(PendingLendingParams::<Test>::get(), None);
        assert_eq!(PendingShortParams::<Test>::get(), None);
        assert_eq!(PendingLongParams::<Test>::get(), None);
        assert_eq!(PendingDeregParams::<Test>::get(), None);
        assert_ok!(Lending::do_try_state());

        // Applied once: later blocks announce nothing.
        next_block();
        assert!(lending_events().is_empty());
    });
}

#[test]
fn two_sets_in_one_block_apply_the_last_with_one_event() {
    migrated_ext().execute_with(|| {
        let first = ShortParams {
            cover_bps: 30_000,
            ..Default::default()
        };
        let second = ShortParams {
            cover_bps: 50_000,
            ..Default::default()
        };
        assert_ok!(set_short(first));
        assert_ok!(set_short(second.clone()));
        next_block();
        assert_eq!(
            lending_events(),
            vec![Event::ShortParamsSet {
                old: ShortParams::default(),
                new: second
            }]
        );
    });
}

#[test]
fn enable_flags_are_set_immediately_with_an_event() {
    migrated_ext().execute_with(|| {
        assert_ok!(Lending::set_longs_enabled(root(), true));
        assert!(LongsEnabled::<Test>::get());
        assert_ok!(Lending::set_is_shorting_enabled(root(), true));
        assert!(IsShortingEnabled::<Test>::get());
        assert_ok!(Lending::set_is_shorting_enabled(root(), false));
        assert!(!IsShortingEnabled::<Test>::get());
        assert_eq!(
            lending_events(),
            vec![
                Event::LongsEnabledSet { enabled: true },
                Event::IsShortingEnabledSet { enabled: true },
                Event::IsShortingEnabledSet { enabled: false },
            ]
        );
    });
}
