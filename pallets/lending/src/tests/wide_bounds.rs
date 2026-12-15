//! The wide bounds of the caps and of the durations (decision of 2026-12-07): root can set
//! the open-interest cap of the shorts above all the TAO the pool has left, the lift cap
//! of the longs up to its hard bound, and both durations up to "never". These tests set
//! the largest values and check that nothing wraps, that a refusal is a refusal, and what
//! each large value does.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use sp_core::U256;
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::{
    Error, Event, LongParamsStore, ShortParamsStore, TotalPositions,
    math::{interest_at_cap, value_floor, within_share},
    params::{
        LongParams, MAX_DURATION_BLOCKS, MAX_LONG_SHARE_BPS, MAX_SHORT_SHARE_BPS, ShortParams,
    },
    schedule::{END_WINDOW_BLOCKS, Stage},
};

fn set_short(change: impl FnOnce(&mut ShortParams)) {
    let mut params = ShortParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_short_params(RuntimeOrigin::root(), params));
}

fn set_long(change: impl FnOnce(&mut LongParams)) {
    let mut params = LongParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), params));
}

/// A trader with `tao` TAO more than a trader starts with.
fn rich_trader(index: u64, tao: u64) -> U256 {
    let who = trader(index);
    fund(&who, tao);
    who
}

fn open_short(who: U256, netuid: NetUid, q: u64, collateral: u64) -> sp_runtime::DispatchResult {
    Lending::open_short(RuntimeOrigin::signed(who), netuid, q, collateral, 0)
}

// The largest values are the ones the setters take, and the launch values are unchanged.
#[test]
fn the_setters_take_the_largest_values_and_the_launch_values_are_as_they_were() {
    new_test_ext().execute_with(|| {
        assert_eq!(MAX_SHORT_SHARE_BPS, u32::MAX);
        assert_eq!(MAX_LONG_SHARE_BPS, 90_000);
        assert_eq!(MAX_DURATION_BLOCKS, u32::MAX);
        let short = ShortParams::default();
        assert_eq!(
            (short.max_short_share_bps, short.max_short_duration_blocks),
            (100, 50_400)
        );
        let long = LongParams::default();
        assert_eq!(
            (long.max_long_share_bps, long.max_long_duration_blocks),
            (100, 50_400)
        );
        set_short(|p| {
            p.max_short_share_bps = u32::MAX;
            p.max_short_duration_blocks = u32::MAX;
        });
        set_long(|p| {
            p.max_long_share_bps = 90_000;
            p.max_long_duration_blocks = u32::MAX;
        });
        // Above 100% of the pool TAO, and above a year, in between.
        set_short(|p| {
            p.max_short_share_bps = 10_001;
            p.max_short_duration_blocks = 2_628_001;
        });
        set_long(|p| {
            p.max_long_share_bps = 10_001;
            p.max_long_duration_blocks = 2_628_001;
        });
        assert_ok!(Lending::do_try_state());
        // The lift cap of the longs keeps a hard bound.
        for share in [90_001, 1_000_000, u32::MAX] {
            assert_noop!(
                Lending::set_long_params(
                    RuntimeOrigin::root(),
                    LongParams {
                        max_long_share_bps: share,
                        ..LongParamsStore::<Test>::get()
                    }
                ),
                Error::<Test>::InvalidParams
            );
        }
    });
}

// The cap of the shorts is `proceeds total <= share * pool TAO left`. At 100% it still
// binds: the shorts cannot hold more than the pool has left. At the largest value it is
// no cap: shorts hold eleven times what the pool has left, and the check does not
// overflow.
#[test]
fn a_short_cap_at_its_largest_value_is_no_cap() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        thin_cover();
        // A short of more alpha than the pool holds: its sale takes more than half the
        // pool's TAO, so its proceeds are more than the TAO the pool has left.
        let big = rich_trader(0, 0);
        let q = 600_000 * RAO;
        let collateral = 40_000 * RAO;
        set_short(|p| p.max_short_share_bps = 10_000);
        begin_block_on(netuid);
        assert_noop!(
            open_short(big, netuid, q, collateral),
            Error::<Test>::ShortInterestCapExceeded
        );
        // 100% is a cap. 1,000% is a cap too: the room is ten elevenths of the pool.
        set_short(|p| p.max_short_share_bps = 100_000);
        let room = Lending::market_view(netuid).unwrap().cap_room;
        assert!(room.abs_diff(POOL_TAO / 11 * 10) < RAO, "{room}");

        set_short(|p| p.max_short_share_bps = u32::MAX);
        // The room under the largest cap is all of the pool but a few parts in a million.
        let room = Lending::market_view(netuid).unwrap().cap_room;
        assert!(room < POOL_TAO && room > POOL_TAO - POOL_TAO / 400_000);
        assert_ok!(open_short(big, netuid, q, collateral));
        let first = position(big, netuid).unwrap();
        assert!(first.proceeds > pool_tao(netuid));

        // A second short, in the next block, of ten times the alpha the pool held: the
        // shorts now hold more than ten times the TAO the pool has left.
        let bigger = rich_trader(1, 200_000 * RAO);
        begin_block(2);
        begin_block_on(netuid);
        assert_ok!(open_short(bigger, netuid, 5_000_000 * RAO, 150_000 * RAO));
        let (_, _, proceeds_total) = books(netuid);
        assert!(proceeds_total > 10 * pool_tao(netuid));
        assert!(within_share(
            u128::from(proceeds_total),
            pool_tao(netuid),
            u32::MAX
        ));
        // The sale limited itself: the price fell more than a hundred times, and the
        // TAO it took is locked in custody.
        assert!(spot(netuid) < Lending::block_start_pool(netuid).unwrap().spot);
        assert!(value_floor(RAO, spot(netuid)) < RAO / 1_000);
        assert_eq!(
            balance(&custody(bigger, netuid)),
            position(bigger, netuid).unwrap().proceeds + 150_000 * RAO
        );
        assert_invariants();
    });
}

// The arithmetic of the caps at the largest share: no product wraps.
#[test]
fn the_share_check_does_not_overflow_at_the_largest_share() {
    assert!(within_share(u128::from(u64::MAX), u64::MAX, u32::MAX));
    assert!(within_share(
        u128::from(u64::MAX) * 400_000,
        u64::MAX,
        u32::MAX
    ));
    assert!(!within_share(
        u128::from(u64::MAX) * 430_000,
        u64::MAX,
        u32::MAX
    ));
    assert!(!within_share(u128::MAX, u64::MAX, u32::MAX));
    assert!(!within_share(1, 0, u32::MAX));
}

// The hard bound of the lift cap. A lift takes TAO and alpha out of the pool and does not
// move the price, so only the cap and the dump cover limit it. With the dump cover off
// and the cap at its bound, the longs lift nine tenths of the pool and not one rao more:
// the pool keeps a tenth of its TAO and of its alpha, and still trades.
#[test]
fn the_lift_cap_at_its_bound_leaves_a_tenth_of_the_pool() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncover_longs();
        set_long(|p| p.max_long_share_bps = MAX_LONG_SHARE_BPS);
        let price = spot(netuid);
        assert_eq!(
            (pool_tao(netuid), pool_alpha(netuid)),
            (POOL_TAO, POOL_ALPHA)
        );
        ensure_block_began(netuid);
        // One rao more than nine tenths of the pool is refused.
        let most = POOL_TAO / 10 * 9;
        assert_noop!(
            open_long(alice(), netuid, most + 1, LONG_COLLATERAL),
            Error::<Test>::LongInterestCapExceeded
        );
        assert_eq!(Lending::market_view(netuid).unwrap().long_cap_room, most);
        assert_ok!(open_long(alice(), netuid, most, LONG_COLLATERAL));
        // The pool keeps a tenth of each reserve, at the price it had.
        assert_eq!(pool_tao(netuid), POOL_TAO / 10);
        assert_eq!(pool_alpha(netuid), POOL_ALPHA / 10);
        assert_eq!(spot(netuid), price);
        // Nothing more can be lifted, in this block or in the next.
        assert_eq!(Lending::market_view(netuid).unwrap().long_cap_room, 0);
        begin_block(2);
        begin_block_on(netuid);
        assert_noop!(
            open_long(bob(), netuid, 10 * RAO, LONG_COLLATERAL),
            Error::<Test>::LongInterestCapExceeded
        );
        // The pool still trades, both ways.
        assert!(sale(netuid, 100 * RAO) > 0);
        assert!(fee_free_buy(netuid, RAO) > 0);
        assert_invariants();
    });
}

// With the dump cover on, the cover and not the cap is what limits a large lift: a lift of
// half the pool asks for most of the subnet's alpha.
#[test]
fn the_dump_cover_limits_a_large_lift_before_the_cap_does() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long(|p| p.max_long_share_bps = MAX_LONG_SHARE_BPS);
        ensure_block_began(netuid);
        let half = POOL_TAO / 2;
        let quote = Lending::quote_open_long(netuid, half, START_STAKE).unwrap();
        // On an even pool: three quarters of the subnet's alpha, and the headroom.
        let supply = Lending::dumpable_alpha(netuid);
        assert!(u128::from(quote.required_alpha) > supply / 4 * 3);
        assert_noop!(
            open_long(alice(), netuid, half, START_STAKE),
            Error::<Test>::CoverageNotMet
        );
    });
}

// A short under the longest duration: the chain never ends it. Its end window starts
// after every block number a chain of 32-bit block numbers can reach, and nothing wraps.
#[test]
fn a_short_with_the_longest_duration_is_never_ended_by_the_chain() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_short(|p| p.max_short_duration_blocks = MAX_DURATION_BLOCKS);
        let never = u64::from(u32::MAX);
        assert_eq!(Lending::ends_from(Side::Short, 1), 1 + never);
        assert_eq!(
            Lending::ends_by(Side::Short, 1),
            never + END_WINDOW_BLOCKS - 1
        );
        // Eight days of blocks, past the end window of the launch duration: the short
        // is charged in every charge window and is still open.
        System::reset_events();
        run_lending_to(57_700);
        let events = lending_events();
        assert_eq!(events.len(), 32);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, Event::InterestCharged { .. }))
        );
        assert!(position(alice(), netuid).is_some());
        assert_eq!(scheduled_ends(), 1);
        // The walk of the ends reads one key of each end lane and stops: also at the
        // last block number of a 32-bit chain.
        for now in [57_701u64, 4_000_000_000, never - 1] {
            assert_eq!(
                Lending::stage(Lane::ShortEnd, Lending::end_set(1), now, 1_800),
                Stage::NotYet
            );
            let expired = Lending::expire_due(now);
            assert_eq!((expired.taken(), expired.reads), (0, 2), "block {now}");
        }
        assert_invariants();
        // Root cuts the duration back to a day: the window of the short has ended, and
        // the next block closes it.
        set_short(|p| p.max_short_duration_blocks = 7_200);
        System::reset_events();
        step_lending(1);
        assert!(matches!(last_event(), Event::ShortExpired { .. }));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

// The sums of the schedule at the largest duration and the largest block numbers: every
// one saturates, and none wraps to a small block.
#[test]
fn the_end_window_does_not_wrap_at_the_largest_duration_and_block() {
    new_test_ext().execute_with(|| {
        set_short(|p| p.max_short_duration_blocks = MAX_DURATION_BLOCKS);
        set_long(|p| p.max_long_duration_blocks = MAX_DURATION_BLOCKS);
        let never = u64::from(u32::MAX);
        for opened in [0u64, 1, 599, 600, never - 1, never, u64::MAX - 1, u64::MAX] {
            for side in [Side::Short, Side::Long, Side::BuyLong] {
                let from = Lending::ends_from(side, opened);
                let by = Lending::ends_by(side, opened);
                assert!(from >= opened, "{opened}");
                assert!(from >= never, "{opened}");
                assert!(by >= never, "{opened}");
                // The window of a position opened on a 32-bit chain is its day after.
                if opened <= never {
                    assert_eq!(from, opened + never);
                    assert!(by >= from && by - from < END_WINDOW_BLOCKS);
                }
                // No set of a 32-bit chain is in play at any of its blocks.
                if opened <= never {
                    let lane = Lane::end_of(side);
                    let set = Lending::end_set(opened);
                    for now in [0, opened.min(never - 1), never - 1] {
                        assert_eq!(Lending::stage(lane, set, now, 1_800), Stage::NotYet);
                    }
                }
            }
        }
    });
}

// The dump cover of a long holds the interest of the whole duration at the rate cap. So a
// longer duration asks for more alpha at the open. Under the longest duration that
// interest is 3,268 times the lifted TAO: more than this pool could pay after a dump, so
// the open is refused, with no wrong amount.
#[test]
fn the_cover_of_a_long_grows_with_the_duration_and_refuses_at_the_longest() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        ensure_block_began(netuid);
        let week = required_alpha(netuid, LIFT, LONG_COLLATERAL);
        let least_for_a_week = least_collateral_for(netuid, LIFT);
        // 864,000 blocks are 120 days.
        set_long(|p| p.max_long_duration_blocks = 864_000);
        let four_months = required_alpha(netuid, LIFT, LONG_COLLATERAL);
        set_long(|p| p.max_long_duration_blocks = 2_628_000);
        let year = required_alpha(netuid, LIFT, LONG_COLLATERAL);
        assert!(week < four_months && four_months < year);
        // The interest the cover holds: the lifted TAO at 200% a year for the duration.
        assert_eq!(interest_at_cap(LIFT, 20_000, 50_400), Some(3_835_616_439));
        assert_eq!(interest_at_cap(LIFT, 20_000, 2_628_000), Some(2 * LIFT));
        // A long that is covered for a year opens, with more collateral than for a week.
        let collateral = least_collateral_for(netuid, LIFT);
        assert!(collateral > least_for_a_week);
        assert_ok!(open_long(alice(), netuid, LIFT, collateral));

        // The longest duration: the interest of 1,634 years at the cap is more than this
        // pool could pay after a dump. No amount of alpha covers the lift.
        set_long(|p| p.max_long_duration_blocks = MAX_DURATION_BLOCKS);
        let most_interest = interest_at_cap(LIFT, 20_000, u32::MAX).unwrap();
        assert!(most_interest > 3_268 * LIFT && most_interest < 3_269 * LIFT);
        assert_eq!(
            Lending::quote_open_long(netuid, LIFT, START_STAKE)
                .unwrap()
                .required_alpha,
            u64::MAX
        );
        assert_noop!(
            open_long(bob(), netuid, LIFT, START_STAKE),
            Error::<Test>::CoverageNotMet
        );
        // An interest that does not fit is no interest of zero.
        assert_eq!(interest_at_cap(u64::MAX, 10_000_000, u32::MAX), None);
        assert_eq!(interest_at_cap(u64::MAX, 20_000, u32::MAX), None);

        // The long that is open is not ended: its end window never starts.
        assert_eq!(Lending::ends_from(Side::Long, 1), 1 + u64::from(u32::MAX));
        let expired = Lending::expire_due(4_000_000_000);
        assert_eq!(expired.taken(), 0);
        assert!(long(alice(), netuid).is_some());
        // With the dump cover off a long opens under the longest duration.
        uncover_longs();
        assert_ok!(open_long(bob(), netuid, LIFT, LONG_COLLATERAL));
        assert_invariants();
    });
}
