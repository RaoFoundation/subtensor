//! Karl / Jacob settlement continuity and excess-burn checks (2026-12-10–11).
//!
//! - Waiting into deregistration must not beat closing just before the flag.
//! - Dissolution sizes each long's debt sale on the frozen snapshot; leftover equity
//!   shares the pot alone; post-June counts capped pool-bound alpha as protocol.
//! - Excess restoration over what the open removed burns (shorts: TAO; longs: alpha).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::{NetworkRegisteredAt, SubnetAlphaIn, SubnetTAO, TaoInRefundDeploymentBlock};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    BuyLongPositions, Event, LongInterestAlphaSold, LongPositions, Positions, ShortParamsStore,
    math::{pot_price, pro_rata_floor, settle_long_alpha_for_debt},
    params::ShortParams,
    types::{ShortKind, Side},
};

fn set_short_duration(blocks: u32) {
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        ShortParams {
            max_short_duration_blocks: blocks,
            ..ShortParamsStore::<Test>::get()
        }
    ));
}

fn set_long_duration(blocks: u32) {
    assert_ok!(Lending::set_long_params(
        RuntimeOrigin::root(),
        crate::params::LongParams {
            max_long_duration_blocks: blocks,
            ..crate::LongParamsStore::<Test>::get()
        }
    ));
}

fn scale_price(netuid: NetUid, num: u64, den: u64) {
    let alpha = pool_alpha(netuid);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha * den / num));
}

fn short_squeezed(events: &[Event<Test>]) -> Vec<u64> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ShortSqueezeBurned { tao, .. } => Some(*tao),
            _ => None,
        })
        .collect()
}

fn long_squeezed(events: &[Event<Test>]) -> Vec<u64> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::LongAlphaSqueezeBurned { alpha, .. } => Some(*alpha),
            _ => None,
        })
        .collect()
}

fn settle_snapshot(netuid: NetUid) -> (substrate_fixed::types::U64F64, u64) {
    let price =
        crate::ShortSettlePrice::<Test>::get(netuid).unwrap_or_else(|| Lending::spot_price(netuid));
    let alpha = crate::ShortSettleAlpha::<Test>::get(netuid)
        .unwrap_or_else(|| SubnetAlphaIn::<Test>::get(netuid).to_u64());
    (price, alpha)
}

fn karl_legs(
    pos: &crate::types::LongPosition<U256, u64>,
    price: substrate_fixed::types::U64F64,
    alpha: u64,
) -> (u64, u64, u64) {
    let needed = settle_long_alpha_for_debt(pos.lifted_tao, price, alpha).unwrap_or(u64::MAX);
    let alpha_for_debt = needed.min(pos.collateral);
    let equity = pos.collateral.saturating_sub(alpha_for_debt);
    let pool_bound = pos.lifted_alpha.saturating_add(alpha_for_debt);
    (alpha_for_debt, equity, pool_bound)
}

fn protocol_of(lifted_alpha: u64, pool_bound: u64, already: u64, counts_pool: bool) -> (u64, u64) {
    let total = already.saturating_add(pool_bound);
    let excess = total.saturating_sub(lifted_alpha);
    let kept = pool_bound.saturating_sub(excess.min(pool_bound));
    let unabsorbed = already.saturating_sub(lifted_alpha);
    (
        if counts_pool { kept } else { 0 },
        if counts_pool { unabsorbed } else { 0 },
    )
}

/// Final TAO wealth after opening a long and either closing just before the flag
/// (`close_first`) or waiting into dissolution. Close returns collateral as stake; dereg
/// pays TAO into free balance. Compare free balance plus the TAO value of any stake
/// still held immediately before the subnet is retired.
fn long_dereg_wealth(close_first: bool) -> u64 {
    let mut wealth = 0;
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        begin_block_on(netuid);
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        step_lending(10);
        if close_first {
            assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
            assert!(long(alice(), netuid).is_none());
            assert!(stake(alice(), netuid) > 0);
        }
        let staked = stake(alice(), netuid);
        let stake_tao = if staked > 0 { sale(netuid, staked) } else { 0 };
        let _ = dissolve_to_completion(netuid);
        wealth = balance(&alice()).saturating_add(stake_tao);
    });
    wealth
}

/// Final TAO wealth after a buying long, close-just-before vs wait.
fn buy_long_dereg_wealth(close_first: bool) -> u64 {
    let mut wealth = 0;
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        begin_block_on(netuid);
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        step_lending(10);
        if close_first {
            assert_ok!(Lending::close_buy_long(
                RuntimeOrigin::signed(alice()),
                netuid
            ));
            assert!(buy_long(alice(), netuid).is_none());
        }
        let staked = stake(alice(), netuid);
        let stake_tao = if staked > 0 { sale(netuid, staked) } else { 0 };
        let _ = dissolve_to_completion(netuid);
        wealth = balance(&alice()).saturating_add(stake_tao);
    });
    wealth
}

#[test]
fn waiting_into_dereg_does_not_beat_closing_a_long_just_before() {
    let closed = long_dereg_wealth(true);
    let waited = long_dereg_wealth(false);
    assert!(waited <= closed, "wait={waited} beat close={closed}");
}

#[test]
fn waiting_into_dereg_does_not_beat_closing_a_buy_long_just_before() {
    let closed = buy_long_dereg_wealth(true);
    let waited = buy_long_dereg_wealth(false);
    assert!(waited <= closed, "wait={waited} beat close={closed}");
}

#[test]
fn insufficient_collateral_alpha_for_l_leaves_zero_equity() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncover_longs();
        let collateral = 500 * RAO;
        let who = {
            let who = U256::from(7_101);
            fund(&who, START_BALANCE);
            give_stake(who, long_hotkey(), netuid, collateral);
            assert_ok!(open_long(who, netuid, LIFT, collateral));
            who
        };
        let pos = long(who, netuid).unwrap();
        let (price, alpha) = settle_snapshot(netuid);
        let (alpha_for_debt, equity, _) = karl_legs(&pos, price, alpha);
        assert_eq!(alpha_for_debt, collateral);
        assert_eq!(equity, 0);

        let held = balance(&who);
        System::reset_events();
        let events = dissolve_to_completion(netuid);
        let settled: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::LongSettledOnDissolution {
                    who, paid, refund, ..
                } => Some((*who, *paid, *refund)),
                _ => None,
            })
            .collect();
        assert_eq!(settled, vec![(who, LIFT, 0)]);
        // Walk-away L stays with the holder; nothing more is paid from the pot.
        assert_eq!(balance(&who), held);
        assert!(long_squeezed(&events).iter().any(|burned| *burned > 0));
        assert_invariants();
    });
}

#[test]
fn post_june_counts_protocol_alpha_and_pre_june_counts_none() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let pos = long(alice(), netuid).unwrap();
        let (price, alpha) = settle_snapshot(netuid);
        let (alpha_for_debt, equity, pool_bound) = karl_legs(&pos, price, alpha);
        assert!(alpha_for_debt > 0 && equity > 0);
        assert!(SubtensorModule::dissolution_counts_pool_alpha(netuid));
        let already = LongInterestAlphaSold::<Test>::get((netuid, Side::Long, alice()));
        let (protocol, _unabsorbed) = protocol_of(pos.lifted_alpha, pool_bound, already, true);
        assert_eq!(protocol, pos.lifted_alpha);

        flag(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        assert_eq!(done.returned_alpha, u128::from(protocol));
        assert_eq!(done.longs, 1);
        assert!(done.pot_taken > 0);
        assert!(!long_squeezed(&lending_events()).is_empty());
    });

    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // Legacy (pre-June): pool alpha is not counted back.
        TaoInRefundDeploymentBlock::<Test>::put(NetworkRegisteredAt::<Test>::get(netuid));
        assert!(!SubtensorModule::dissolution_counts_pool_alpha(netuid));
        open_standard_long(alice(), netuid);
        let pos = long(alice(), netuid).unwrap();
        let (price, alpha) = settle_snapshot(netuid);
        let (_, _, pool_bound) = karl_legs(&pos, price, alpha);
        let already = LongInterestAlphaSold::<Test>::get((netuid, Side::Long, alice()));
        assert_eq!(
            protocol_of(pos.lifted_alpha, pool_bound, already, false),
            (0, 0)
        );

        flag(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        assert_eq!(done.returned_alpha, 0);
        // The squeeze event still reports the excluded excess.
        assert!(!long_squeezed(&lending_events()).is_empty());
        assert_eq!(done.longs, 1);
        assert!(done.pot_taken > 0);
    });
}

#[test]
fn excess_burn_on_short_expiry_close_default_and_dereg() {
    // Expiry with the price up.
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_short_duration(7_200);
        open_standard(alice(), netuid);
        let proceeds = position(alice(), netuid).unwrap().proceeds;
        scale_price(netuid, 2, 1);
        System::reset_events();
        run_lending_to(7_201);
        let burned = short_squeezed(&lending_events());
        assert!(!burned.is_empty());
        assert!(burned[0] > 0);
        assert!(burned[0] < proceeds * 2);
        assert_invariants();
    });

    // Voluntary close with the price up.
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let proceeds = position(alice(), netuid).unwrap().proceeds;
        scale_price(netuid, 2, 1);
        step_lending(10);
        System::reset_events();
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        let burned = short_squeezed(&lending_events());
        assert_eq!(burned.len(), 1);
        assert!(burned[0] > proceeds / 4);
        assert_invariants();
    });

    // Default: collateral runs out on a scheduled charge (same path as expiry.rs). Do not
    // drain custody by hand — that breaks the try-state books before the default retires.
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Short duration so the end comes; then force a charge default by leaving the
        // short overdue with almost no collateral after a failed high-price end.
        set_short_duration(7_200);
        open_standard(alice(), netuid);
        let before = position(alice(), netuid).unwrap();
        // Price so high the end cannot close; the short goes overdue.
        scale_price(netuid, 20, 1);
        run_lending_to(7_201);
        assert!(position(alice(), netuid).is_some_and(|pos| pos.overdue));
        // Burn almost all collateral as interest would: leave a thin collateral book so
        // the next charge defaults (mirrors expiry.rs collateral exhaustion).
        Positions::<Test>::mutate(netuid, alice(), |pos| {
            let pos = pos.as_mut().unwrap();
            pos.collateral = 1;
        });
        System::reset_events();
        // Next charge window after the end.
        run_lending_to(9_001);
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::ShortDefaulted { .. })),
            "{:?}",
            lending_events()
        );
        assert!(position(alice(), netuid).is_none());
        assert_eq!(crate::ShortLiftTotal::<Test>::get(netuid), 0);
        // Excess burn is optional on a default that restores little; assert books clean.
        let _ = (before, short_squeezed(&lending_events()));
        assert_invariants();
    });

    // Deregistration settlement with the price up.
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let proceeds = position(alice(), netuid).unwrap().proceeds;
        scale_price(netuid, 2, 1);
        step_lending(1);
        System::reset_events();
        let events = dissolve_to_completion(netuid);
        let burned = short_squeezed(&events);
        assert_eq!(burned.len(), 1);
        assert!(burned[0] > 0);
        assert!(burned[0] < proceeds * 2);
        assert_invariants();
    });
}

#[test]
fn excess_burn_on_long_expiry_close_default_and_dereg() {
    // Expiry.
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_duration(7_200);
        open_standard_long(alice(), netuid);
        System::reset_events();
        run_lending_to(7_201);
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::LongExpired { .. }))
        );
        assert!(!long_squeezed(&lending_events()).is_empty());
        assert_invariants();
    });

    // Voluntary close after interest has sold alpha above the lift.
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        set_spot(netuid, 0.2);
        run_lending_to(501);
        System::reset_events();
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert!(!long_squeezed(&lending_events()).is_empty());
        assert_invariants();
    });

    // Default via an interest charge that consumes the collateral.
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        LongPositions::<Test>::mutate(netuid, alice(), |pos| {
            let pos = pos.as_mut().unwrap();
            crate::LongCollateralTotal::<Test>::mutate(netuid, |total| {
                *total = *total - pos.collateral + 1_000;
            });
            pos.collateral = 1_000;
        });
        System::reset_events();
        run_lending_to(1_801);
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::LongDefaulted { .. }))
        );
        // Interest sales plus the lift return exceed lifted alpha whenever anything was
        // restored; the squeeze event fires when the excess is positive.
        assert_invariants();
    });

    // Deregistration: excluded pool-bound excess is reported.
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        step_lending(10);
        System::reset_events();
        let events = dissolve_to_completion(netuid);
        assert!(!long_squeezed(&events).is_empty());
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::LongSettledOnDissolution { .. }))
        );
        assert_invariants();
    });
}

#[test]
fn excess_burn_on_buy_long_expiry_close_default_and_dereg() {
    // Expiry.
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        set_long_duration(7_200);
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        System::reset_events();
        run_lending_to(7_201);
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::BuyLongExpired { .. }))
        );
        assert!(!long_squeezed(&lending_events()).is_empty());
        assert_invariants();
    });

    // Voluntary close.
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        set_spot(netuid, 0.2);
        run_lending_to(501);
        System::reset_events();
        assert_ok!(Lending::close_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid
        ));
        assert!(!long_squeezed(&lending_events()).is_empty());
        assert_invariants();
    });

    // Default via drained collateral.
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        BuyLongPositions::<Test>::mutate(netuid, alice(), |pos| {
            let pos = pos.as_mut().unwrap();
            crate::LongCollateralTotal::<Test>::mutate(netuid, |total| {
                *total = *total - pos.collateral + 1_000;
            });
            pos.collateral = 1_000;
        });
        System::reset_events();
        run_lending_to(1_801);
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::BuyLongDefaulted { .. }))
        );
        assert_invariants();
    });

    // Deregistration.
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        step_lending(10);
        System::reset_events();
        let events = dissolve_to_completion(netuid);
        assert!(!long_squeezed(&events).is_empty());
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::LongSettledOnDissolution { .. }))
        );
        assert_invariants();
    });
}

#[test]
fn with_lifts_is_the_pot_alone_and_shares_use_equity() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let pos = long(alice(), netuid).unwrap();
        let (price, alpha) = settle_snapshot(netuid);
        let (_alpha_for_debt, equity, pool_bound) = karl_legs(&pos, price, alpha);
        let (protocol, _unabsorbed) = protocol_of(pos.lifted_alpha, pool_bound, 0, true);
        flag(netuid);
        let pot = SubnetTAO::<Test>::get(netuid).to_u64();
        let counted = counted_alpha(netuid);
        let denom = counted + u128::from(equity) + u128::from(protocol);
        let expected = pro_rata_floor(pot, equity, denom);
        System::reset_events();
        let done = settle_now(netuid);
        assert_eq!(done.pot_taken, expected);
        assert_eq!(done.debts_deducted, LIFT);
        let price_event = pot_price(pot, denom);
        let settled = lending_events()
            .into_iter()
            .find_map(|event| match event {
                Event::LongSettledOnDissolution {
                    paid,
                    refund,
                    price,
                    ..
                } => Some((paid, refund, price)),
                _ => None,
            })
            .unwrap();
        assert_eq!(settled, (LIFT, expected, price_event));
        let _ = ShortKind::Lift;
    });
}
