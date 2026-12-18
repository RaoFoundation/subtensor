//! Slow cover price (`ShortSlowPrice`): half-life 25 blocks, used only at short open.
//! Always-on block walk (auditor finding 6): updates every block for every active trading
//! subnet, independent of lending switches and position counts.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used
)]

use frame_support::{assert_noop, assert_ok};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    Error, Positions, ShortParamsStore, ShortSlowPrice, SyntheticOutstanding,
    math::{Price, short_cover, short_slow_price_weight, value_floor},
};

/// Turns every lending switch off. Opens stay blocked; ShortSlowPrice still steps.
fn pause_all_lending() {
    assert_ok!(Lending::set_is_shorting_enabled(
        RuntimeOrigin::root(),
        false
    ));
    assert_ok!(Lending::set_is_longing_enabled(
        RuntimeOrigin::root(),
        false
    ));
    assert_ok!(Lending::set_is_buy_longing_enabled(
        RuntimeOrigin::root(),
        false
    ));
}

fn enable_shorting() {
    assert_ok!(Lending::set_is_shorting_enabled(
        RuntimeOrigin::root(),
        true
    ));
}

fn open(
    who: U256,
    netuid: NetUid,
    q: u64,
    collateral: u64,
) -> frame_support::dispatch::DispatchResult {
    Lending::open_short(RuntimeOrigin::signed(who), netuid, q, collateral, 0)
}

fn pump(netuid: NetUid, index: u64, tao: u64) -> (U256, U256) {
    let cold = stake_external(netuid, index, tao);
    (cold, U256::from(30_000 + index))
}

fn dump(netuid: NetUid, who: U256, alpha: u64) {
    assert_ok!(SubtensorModule::remove_stake(
        RuntimeOrigin::signed(who),
        long_hotkey(),
        netuid,
        AlphaBalance::from(alpha)
    ));
}

fn slow(netuid: NetUid) -> Price {
    ShortSlowPrice::<Test>::get(netuid).expect("slow cover price is seeded")
}

/// (a) A dump in the previous block no longer lowers the collateral required next block.
#[test]
fn a_prior_block_dump_does_not_lower_next_block_cover() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        step_lending(1);
        let high = spot(netuid);
        let high_slow = slow(netuid);
        assert_eq!(high_slow, high);

        dump(netuid, bob(), 50_000 * RAO);
        step_lending(1);
        let low = spot(netuid);
        assert!(low < high);
        let lagged = slow(netuid);
        // One step toward the dump: still far above the new spot.
        assert!(lagged > low);
        assert!(lagged > high.saturating_mul(Price::from_num(0.9)));

        let cover_bps = ShortParamsStore::<Test>::get().cover_bps;
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        let cover_at_slow = short_cover(
            Q,
            quote.proceeds,
            Lending::cover_spot(netuid, low),
            cover_bps,
        )
        .unwrap();
        let cover_at_low = short_cover(Q, quote.proceeds, low, cover_bps).unwrap();
        assert!(cover_at_slow > cover_at_low);
        assert_eq!(quote.cover, cover_at_slow);

        // Collateral that would meet cover at the dumped spot alone is refused.
        assert_noop!(
            open(
                alice(),
                netuid,
                Q,
                cover_at_low.saturating_sub(quote.proceeds)
            ),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open(
            alice(),
            netuid,
            Q,
            cover_at_slow.saturating_sub(quote.proceeds)
        ));
        assert_invariants();
    });
}

/// (b) A one-block price spike barely raises the slow price.
#[test]
fn a_one_block_spike_barely_raises_the_slow_price() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        step_lending(1);
        let before = slow(netuid);
        let calm_spot = spot(netuid);

        pump(netuid, 1, 20_000 * RAO);
        let spiked = spot(netuid);
        assert!(spiked > calm_spot.saturating_mul(Price::from_num(1.2)));
        step_lending(1);

        let after = slow(netuid);
        let a = short_slow_price_weight();
        let expected = a
            .saturating_mul(spiked)
            .saturating_add(Price::from_num(1).saturating_sub(a).saturating_mul(before));
        assert_eq!(after, expected);
        // Far closer to the old price than to the spike.
        assert!(after.saturating_sub(before) < spiked.saturating_sub(after));
        assert!(
            after
                < before.saturating_add(
                    spiked
                        .saturating_sub(before)
                        .saturating_mul(Price::from_num(0.05))
                )
        );
    });
}

/// (c) After a real drop the slow price approaches the new price over tens of minutes.
#[test]
fn after_a_drop_the_slow_price_approaches_over_tens_of_minutes() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        step_lending(1);
        let high = slow(netuid);

        dump(netuid, bob(), 50_000 * RAO);
        step_lending(1);
        let low = spot(netuid);
        let after_one = slow(netuid);
        assert!(after_one > low);
        assert!(after_one < high);

        // ~10 minutes: 50 blocks ≈ two half-lives.
        step_lending(49);
        let later = slow(netuid);
        assert!(later < after_one);
        assert!(later.saturating_sub(low) < after_one.saturating_sub(low));
        // Within a few percent of the new spot after two half-lives.
        assert!(
            later < low.saturating_mul(Price::from_num(1.05))
                || later.saturating_sub(low) < high.saturating_mul(Price::from_num(0.05))
        );
    });
}

/// (d) With a steady price, cover matches the old start-of-block-spot rule.
#[test]
fn a_steady_price_needs_the_same_collateral_as_before() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        step_lending(1);
        let start = Lending::block_start_pool(netuid).unwrap();
        assert_eq!(slow(netuid), start.spot);
        assert_eq!(Lending::cover_spot(netuid, start.spot), start.spot);

        let cover_bps = ShortParamsStore::<Test>::get().cover_bps;
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        let classic = short_cover(Q, quote.proceeds, start.spot, cover_bps).unwrap();
        assert_eq!(quote.cover, classic);
        assert_eq!(quote.min_collateral, classic.saturating_sub(quote.proceeds));
        // Notional still uses start-of-block spot alone.
        assert_eq!(quote.notional, value_floor(Q, start.spot));
        assert_ok!(open(alice(), netuid, Q, quote.min_collateral));
        assert_invariants();
    });
}

// PROTECTED_REGRESSION: ShortSlowPrice tracks spot during a full lending pause; changes require explicit human approval.
#[test]
fn during_a_full_pause_short_slow_price_tracks_market_changes() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        step_lending(1);
        let high = slow(netuid);
        pause_all_lending();
        // Pool record freezes; opens stay refused.
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL),
            Error::<Test>::ShortingDisabled
        );

        dump(netuid, bob(), 50_000 * RAO);
        let dumped = spot(netuid);
        assert!(dumped < high);
        step_lending(1);
        let after_one = slow(netuid);
        assert!(after_one < high);
        assert!(after_one > dumped);

        // Two half-lives while still fully paused.
        step_lending(49);
        let later = slow(netuid);
        assert!(later < after_one);
        assert!(
            later < dumped.saturating_mul(Price::from_num(1.05))
                || later.saturating_sub(dumped) < high.saturating_mul(Price::from_num(0.05))
        );
        // Switch-gated pool record is not refreshed while paused.
        match crate::BlockStartPools::<Test>::get(netuid) {
            None => {}
            Some(recorded) => assert!(recorded.at < System::block_number()),
        }
        assert_invariants();
    });
}

// PROTECTED_REGRESSION: open shorts see ShortSlowPrice moves while lending is paused; changes require explicit human approval.
#[test]
fn existing_short_interest_reflects_slow_price_during_and_after_pause() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Full-pool share so util-scaling is a no-op; this test guards slow-price stretch
        // while paused (Jacob util-scaled short rate, 2026-12-15, leaves that path alone).
        uncap(netuid);
        open_standard(alice(), netuid);
        leave_collateral(alice(), netuid, 20 * RAO);
        step_lending(1);
        let base_rate = Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        assert_eq!(base_rate, 2_000);

        pause_all_lending();
        // Sustained pump while paused: ShortSlowPrice walks up; the view stretches with it.
        pump(netuid, 1, 50_000 * RAO);
        step_lending(50);
        let elevated = slow(netuid);
        let stretched = Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        assert!(elevated > spot(netuid).saturating_mul(Price::from_num(0.5)));
        assert!(
            stretched > base_rate,
            "stretched {stretched} base {base_rate} slow {elevated}"
        );

        // After reopen the open short still marks above base on the walked average.
        enable_shorting();
        step_lending(1);
        let after_reopen = Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        assert!(
            after_reopen > base_rate,
            "after_reopen {after_reopen} base {base_rate}"
        );
        assert_invariants();
    });
}

// PROTECTED_REGRESSION: reopening after a pause uses a current ShortSlowPrice, not a frozen one; changes require explicit human approval.
#[test]
fn on_reopening_new_opens_use_a_current_average_not_a_stale_one() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        step_lending(1);
        let stale_high = slow(netuid);
        pause_all_lending();

        dump(netuid, bob(), 50_000 * RAO);
        let low = spot(netuid);
        assert!(low < stale_high);
        // Let the always-on EMA catch the dump while paused (~two half-lives).
        step_lending(50);
        let current_slow = slow(netuid);
        assert!(current_slow < stale_high);
        assert!(current_slow.saturating_sub(low) < stale_high.saturating_sub(low) / 2);

        enable_shorting();
        step_lending(1);
        let start_spot = Lending::block_start_pool(netuid).unwrap().spot;
        let cover_bps = ShortParamsStore::<Test>::get().cover_bps;
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        let cover_at_current = short_cover(
            Q,
            quote.proceeds,
            Lending::cover_spot(netuid, start_spot),
            cover_bps,
        )
        .unwrap();
        let cover_at_stale =
            short_cover(Q, quote.proceeds, stale_high.max(start_spot), cover_bps).unwrap();
        assert_eq!(quote.cover, cover_at_current);
        assert!(
            cover_at_current < cover_at_stale,
            "current {cover_at_current} stale {cover_at_stale}"
        );
        assert_ok!(open(
            alice(),
            netuid,
            Q,
            cover_at_current.saturating_sub(quote.proceeds)
        ));
        assert_invariants();
    });
}

// PROTECTED_REGRESSION: idle subnets (no positions) still step ShortSlowPrice; changes require explicit human approval.
#[test]
fn subnets_with_no_positions_still_update_short_slow_price() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let idle = another_subnet(7);
        step_lending(1);
        assert_eq!(SyntheticOutstanding::<Test>::get(netuid), 0);
        assert_eq!(SyntheticOutstanding::<Test>::get(idle), 0);
        assert!(Positions::<Test>::iter_prefix(idle).next().is_none());

        let before = slow(idle);
        pause_all_lending();
        set_spot(idle, 0.05);
        let dumped = spot(idle);
        assert!(dumped < before);
        step_lending(1);
        let after_one = slow(idle);
        assert_ne!(after_one, before);
        assert!(after_one < before);
        assert!(after_one > dumped);

        step_lending(49);
        let later = slow(idle);
        assert!(later < after_one);
        // The subnet that never had a position kept moving too.
        assert!(slow(netuid) > Price::from_num(0));
        assert_invariants();
    });
}
