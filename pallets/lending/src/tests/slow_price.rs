//! Slow cover price (`ShortSlowPrice`): half-life 25 blocks, used only at short open.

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
    Error, ShortParamsStore, ShortSlowPrice,
    math::{Price, short_cover, short_slow_price_weight, value_floor},
};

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
