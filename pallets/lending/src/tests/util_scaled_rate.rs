//! Utilisation-scaled short interest: the short rate rises linearly with open-interest
//! utilisation of the short cap, from the floor base at empty to `rate_cap_bps` at full.
//! Longs are unchanged. Accrual re-prices every block via the per-subnet debt index.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::{
    LendingParamsStore, ShortParamsStore,
    math::{BPS, utilisation_scaled_rate_bps},
    params::LendingParams,
};

fn set_lending(change: impl FnOnce(&mut LendingParams)) {
    let mut params = LendingParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), params));
}

fn set_share(share_bps: u32) {
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        crate::params::ShortParams {
            max_short_share_bps: share_bps,
            ..ShortParamsStore::<Test>::get()
        }
    ));
}

fn expected_short_rate(netuid: NetUid) -> u32 {
    let lending = LendingParamsStore::<Test>::get();
    let short = ShortParamsStore::<Test>::get();
    utilisation_scaled_rate_bps(
        Lending::base_rate_bps(netuid, &lending),
        lending.rate_cap_bps,
        Lending::short_cap_counted(netuid),
        Lending::short_cap_pool_tao(netuid),
        short.max_short_share_bps,
    )
}

#[test]
fn empty_books_pay_the_floor_base() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_lending(|p| {
            p.apr_bps = 2_000;
            p.rate_cap_bps = 20_000;
        });
        set_measured_yield(netuid, 2_000);
        let market = Lending::market_view(netuid).unwrap();
        assert_eq!(market.base_rate_bps, 2_000);
        assert_eq!(expected_short_rate(netuid), 2_000);
        assert_eq!(Lending::short_cap_counted(netuid), 0);
        assert_invariants();
    });
}

#[test]
fn half_cap_utilisation_pays_the_midpoint() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_lending(|p| {
            p.apr_bps = 2_000;
            p.rate_cap_bps = 20_000;
        });
        set_measured_yield(netuid, 2_000);
        // Cap = 1% of the pool = 500 TAO. Half = 250 TAO of counted open interest.
        set_share(100);
        let pool_before = Lending::short_cap_pool_tao(netuid);
        let share = ShortParamsStore::<Test>::get().max_short_share_bps;
        let half = u128::from(share)
            .saturating_mul(u128::from(pool_before))
            .saturating_div(BPS.saturating_mul(2));
        assert_eq!(half, 250 * u128::from(RAO));

        // Mint funding: counted is B alone (no L), so we can hit half exactly.
        crate::ShortFunding::<Test>::put(crate::types::ShortKind::Mint);
        // Size so protected principal ≈ half. Spot is 0.1; q = half / spot.
        let q = (half as u64) * 10;
        open_min(alice(), netuid, q);
        let counted = Lending::short_cap_counted(netuid);
        let rate = Lending::market_view(netuid).unwrap().base_rate_bps;
        assert_eq!(rate, expected_short_rate(netuid));
        // With counted near half the midpoint is 11_000; tolerate ±1% of the span for
        // the open's B vs the target half (swap fees / floor / pool shrink).
        assert!(
            rate.abs_diff(11_000) <= 180,
            "rate {rate} counted {counted} half {half}"
        );
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            rate,
            "a covered short pays the util-scaled rate with no stretch"
        );
        assert_invariants();
    });
}

#[test]
fn full_cap_utilisation_pays_the_rate_cap() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_lending(|p| {
            p.apr_bps = 2_000;
            p.rate_cap_bps = 20_000;
        });
        set_measured_yield(netuid, 2_000);
        set_share(100);
        crate::ShortFunding::<Test>::put(crate::types::ShortKind::Mint);
        let pool_before = Lending::short_cap_pool_tao(netuid);
        let share = ShortParamsStore::<Test>::get().max_short_share_bps;
        let full = u128::from(share)
            .saturating_mul(u128::from(pool_before))
            .saturating_div(BPS);
        // Fill to the boundary: open as much as cap_room allows, then the rate is cap.
        let room = Lending::market_view(netuid).unwrap().cap_room;
        assert!(room > 0);
        // Mint room ≈ full / (1 + share/BPS); open most of it.
        let q = room.saturating_mul(9) / 10 * 10; // ~0.9 of room as alpha at spot 0.1
        open_min(alice(), netuid, q.max(Q));
        let counted = Lending::short_cap_counted(netuid);
        assert!(counted > full / 2, "counted {counted} full {full}");
        assert_eq!(
            Lending::market_view(netuid).unwrap().base_rate_bps,
            expected_short_rate(netuid)
        );
        // Drive the rest of the room with a second short so u → 1.
        let room_left = Lending::market_view(netuid).unwrap().cap_room;
        if room_left > POOL_TAO / 10_000 {
            let q2 = room_left.saturating_mul(8) / 10 * 10;
            open_min(bob(), netuid, q2.max(Q / 10));
        }
        let counted = Lending::short_cap_counted(netuid);
        let rate = Lending::market_view(netuid).unwrap().base_rate_bps;
        assert_eq!(rate, expected_short_rate(netuid));
        // At or very near the openable boundary the rate is the cap (or one step under
        // from integer floor when a hair of room remains).
        assert!(
            rate >= 19_000,
            "near-full util rate {rate} counted {counted} full {full} room {}",
            Lending::market_view(netuid).unwrap().cap_room
        );
        assert_invariants();
    });
}

#[test]
fn an_open_short_reprices_when_another_short_fills_the_cap() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_lending(|p| {
            p.apr_bps = 2_000;
            p.rate_cap_bps = 20_000;
        });
        set_measured_yield(netuid, 2_000);
        set_share(100);
        crate::ShortFunding::<Test>::put(crate::types::ShortKind::Mint);

        // First short: small util, rate near the floor.
        open_min(alice(), netuid, Q);
        let rate_before = Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        let market_before = Lending::market_view(netuid).unwrap().base_rate_bps;
        assert_eq!(rate_before, market_before);
        assert!(rate_before > 2_000, "any open interest lifts the rate");
        assert!(
            rate_before < 11_000,
            "one standard short is below half util"
        );

        // Fill the rest of the cap with Bob.
        let room = Lending::market_view(netuid).unwrap().cap_room;
        let q_bob = room.saturating_mul(8) / 10 * 10;
        open_min(bob(), netuid, q_bob.max(Q / 10));

        let rate_after = Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        let market_after = Lending::market_view(netuid).unwrap().base_rate_bps;
        assert_eq!(rate_after, market_after);
        assert!(
            rate_after > rate_before,
            "alice's displayed rate rises with util: {rate_before} → {rate_after}"
        );
        assert_eq!(rate_after, expected_short_rate(netuid));

        // Accrual picks up the higher rate from the next block's debt-index step.
        let sums_at_open = crate::DebtIndexes::<Test>::get(netuid).unwrap().sums;
        let now = System::block_number();
        run_lending_to(now + 1);
        let sums_next = crate::DebtIndexes::<Test>::get(netuid).unwrap().sums;
        let window = sums_next.since(&sums_at_open);
        // One block at the new util-scaled rate (unit-price base sum).
        let unit = substrate_fixed::types::U64F64::from_num(1).to_bits();
        let added = window.base / sp_core::U256::from(unit);
        assert_eq!(
            u32::try_from(added.as_u128()).unwrap_or(u32::MAX),
            rate_after
        );
        assert_invariants();
    });
}

#[test]
fn longs_are_unchanged_by_short_cap_utilisation() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_lending(|p| {
            p.apr_bps = 2_000;
            p.rate_cap_bps = 20_000;
        });
        set_measured_yield(netuid, 2_000);
        set_share(100);
        open_standard_long(alice(), netuid);
        let long_before = Lending::long_position_view(&alice(), netuid)
            .unwrap()
            .rate_bps;
        assert_eq!(long_before, 2_000);
        crate::ShortFunding::<Test>::put(crate::types::ShortKind::Mint);
        open_min(bob(), netuid, Q);
        let room = Lending::market_view(netuid).unwrap().cap_room;
        if room > Q / 10 {
            open_min(carol(), netuid, room.saturating_mul(8) / 10 * 10);
        }
        assert!(Lending::market_view(netuid).unwrap().base_rate_bps > 2_000);
        assert_eq!(
            Lending::long_position_view(&alice(), netuid)
                .unwrap()
                .rate_bps,
            2_000,
            "long rate ignores short-cap utilisation"
        );
        assert_eq!(
            Lending::market_view(netuid).unwrap().long_base_rate_bps,
            2_000
        );
        assert_invariants();
    });
}
