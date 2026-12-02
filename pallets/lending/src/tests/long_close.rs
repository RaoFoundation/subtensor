//! `close_long` (`SPEC-longs.md` section 6; invariants 5 and 13): the pool gets back exactly
//! what was lifted, the holder gets the collateral back, and nothing is minted or burned
//! but the interest.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use pallet_subtensor::TotalStake;
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Due, Error, Event, Expiries, HolderPositions, TotalPositions, math::RATE_DEN,
    views::LongCloseQuote,
};

fn close(who: U256, netuid: NetUid) -> frame_support::dispatch::DispatchResult {
    Lending::close_long(RuntimeOrigin::signed(who), netuid)
}

/// The interest of `lifted` TAO over `blocks` blocks at `bps` a year, rounded down.
fn interest_at(lifted: u64, bps: u32, blocks: u64) -> u64 {
    (u128::from(lifted) * u128::from(bps) * u128::from(blocks) / RATE_DEN) as u64
}

#[test]
fn a_close_puts_back_exactly_what_was_lifted_and_returns_the_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let pos = long(alice(), netuid).unwrap();
        // The price doubles while the long is open, and 500 blocks pass.
        set_spot(netuid, 0.2);
        run_lending_to(501);
        let held = balance(&alice());
        let staked = stake(alice(), netuid);
        let (pool, pool_a) = (pool_tao(netuid), pool_alpha(netuid));
        let outside = alpha_out(netuid);
        let alpha_issued = alpha_issuance(netuid);
        let tao_issued = tao_issuance();
        let total_stake = TotalStake::<Test>::get().to_u64();
        let interest = interest_at(LIFT, 2_000, 500);
        let refund = LONG_INTEREST - interest;
        let quote = Lending::quote_close_long(&alice(), netuid).unwrap();
        assert_eq!(
            quote,
            LongCloseQuote {
                interest,
                lifted_tao: LIFT,
                lifted_alpha: pos.lifted_alpha,
                collateral: LONG_COLLATERAL,
                refund,
            }
        );

        System::reset_events();
        assert_ok!(close(alice(), netuid));
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: interest,
                    rate_bps: 2_000,
                },
                Event::LongClosed {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: pos.lifted_alpha,
                    interest_burned: interest,
                    refund,
                },
            ]
        );
        // Invariant 13: the pool got back exactly the stored lift, TAO and alpha, at
        // whatever the price is now.
        assert_eq!(pool_tao(netuid), pool + LIFT);
        assert_eq!(pool_alpha(netuid), pool_a + pos.lifted_alpha);
        assert_eq!(TotalStake::<Test>::get().to_u64(), total_stake + LIFT);
        // The holder paid the lifted TAO and got back all the collateral and what was left
        // of the interest balance.
        assert_eq!(balance(&alice()), held - LIFT + refund);
        assert_eq!(stake(alice(), netuid), staked + LONG_COLLATERAL);
        // Invariant 5: no alpha was minted or burned, and no TAO but the interest.
        assert_eq!(alpha_issuance(netuid), alpha_issued);
        assert_eq!(alpha_out(netuid), outside - pos.lifted_alpha);
        assert_eq!(tao_issuance(), tao_issued - interest);
        // Every record of the position is gone and custody is empty.
        assert!(long(alice(), netuid).is_none());
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(Expiries::<Test>::iter().count(), 0);
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(lift_total(netuid), 0);
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_eq!(
            balance(&Lending::long_custody_of(&alice(), netuid, pos.opened_at)),
            0
        );
        assert_invariants();
    });
}

#[test]
fn an_open_and_a_close_in_one_block_leave_the_pool_and_the_holder_as_they_were() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let before = (
            balance(&alice()),
            stake(alice(), netuid),
            pool_tao(netuid),
            pool_alpha(netuid),
            alpha_out(netuid),
            tao_issuance(),
            spot(netuid),
        );
        open_standard_long(alice(), netuid);
        assert_ok!(close(alice(), netuid));
        assert_eq!(
            before,
            (
                balance(&alice()),
                stake(alice(), netuid),
                pool_tao(netuid),
                pool_alpha(netuid),
                alpha_out(netuid),
                tao_issuance(),
                spot(netuid),
            )
        );
        // A closed long leaves room for a new one.
        open_standard_long(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn a_close_needs_the_accrued_interest_paid_from_the_interest_balance() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        run_lending_to(301);
        let owed = interest_at(LIFT, 2_000, 300);
        // The holder has the lifted TAO and far more, but the interest is paid from the
        // interest balance, and it is empty.
        assert!(balance(&alice()) > 1_000 * RAO);
        assert_noop!(close(alice(), netuid), Error::<Test>::InsufficientInterest);
        assert_noop!(
            Lending::quote_close_long(&alice(), netuid),
            Error::<Test>::InsufficientInterest
        );
        // A top-up that is one rao short still leaves interest due.
        assert_ok!(Lending::add_long_interest(
            RuntimeOrigin::signed(alice()),
            netuid,
            owed - 1
        ));
        assert_eq!(long(alice(), netuid).unwrap().accrual.due, 1);
        assert_noop!(close(alice(), netuid), Error::<Test>::InsufficientInterest);
        // Top up first, then close.
        assert_ok!(Lending::add_long_interest(
            RuntimeOrigin::signed(alice()),
            netuid,
            RAO
        ));
        assert_ok!(close(alice(), netuid));
        assert!(matches!(
            last_event(),
            Event::LongClosed {
                interest_burned: 0,
                refund,
                ..
            } if refund == RAO - 1
        ));
        assert_invariants();
    });
}

#[test]
fn a_close_needs_the_lifted_tao_in_the_holder_s_balance() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        // The holder spends the TAO: what is left is less than the lift.
        let held = balance(&alice());
        assert_ok!(Balances::transfer_allow_death(
            RuntimeOrigin::signed(alice()),
            bob(),
            TaoBalance::from(held - LIFT + 1)
        ));
        assert_noop!(close(alice(), netuid), Error::<Test>::InsufficientBalance);
        // The whole lift is not enough either: the holder's account must stay alive.
        fund(&alice(), 1);
        assert_eq!(balance(&alice()), LIFT);
        assert_noop!(close(alice(), netuid), Error::<Test>::InsufficientBalance);
        // The interest balance is not the holder's balance: it does not pay the lift.
        assert!(long(alice(), netuid).unwrap().interest > EXISTENTIAL_DEPOSIT);
        fund(&alice(), EXISTENTIAL_DEPOSIT);
        assert_ok!(close(alice(), netuid));
        assert_eq!(balance(&alice()), EXISTENTIAL_DEPOSIT + LONG_INTEREST);
        assert_invariants();
    });
}

#[test]
fn a_close_is_refused_without_a_long_and_during_a_dissolution() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_noop!(close(alice(), netuid), Error::<Test>::NoPosition);
        // A short is not a long.
        open_standard(alice(), netuid);
        assert_noop!(close(alice(), netuid), Error::<Test>::NoPosition);
        open_standard_long(alice(), netuid);
        assert_noop!(close(bob(), netuid), Error::<Test>::NoPosition);
        for origin in [RuntimeOrigin::none(), RuntimeOrigin::root()] {
            assert_noop!(
                Lending::close_long(origin, netuid),
                DispatchError::BadOrigin
            );
        }
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_noop!(close(alice(), netuid), Error::<Test>::DissolutionInProgress);
    });
}

#[test]
fn switching_longing_off_stops_new_opens_and_nothing_else() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        assert_ok!(open_long(bob(), netuid, LIFT, LONG_COLLATERAL, 0));
        assert_ok!(open_long(carol(), netuid, LIFT, LONG_COLLATERAL, 20 * RAO));
        assert_ok!(Lending::set_is_longing_enabled(
            RuntimeOrigin::root(),
            false
        ));
        // No new long opens.
        assert_noop!(
            open_long(dave(), netuid, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::LongingDisabled
        );
        // The top-ups work.
        assert_ok!(Lending::add_long_collateral(
            RuntimeOrigin::signed(alice()),
            netuid,
            RAO,
            long_hotkey()
        ));
        assert_ok!(Lending::add_long_interest(
            RuntimeOrigin::signed(alice()),
            netuid,
            RAO
        ));
        // Interest is charged, and a missed charge defaults: Bob has no interest balance.
        System::reset_events();
        run_lending_to(1_801);
        let events = lending_events();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::LongInterestCharged { .. }))
                .count(),
            2
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::LongDefaulted { who, .. } if *who == bob()))
        );
        // A close works.
        assert_ok!(close(alice(), netuid));
        // An expiry works.
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            crate::params::LongParams {
                max_long_duration_blocks: 7_200,
                ..crate::LongParamsStore::<Test>::get()
            }
        ));
        run_lending_to(7_201);
        assert!(matches!(last_event(), Event::LongExpired { who, .. } if who == carol()));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        // Shorting has its own switch: it is still on.
        open_standard(dave(), netuid);
        assert_invariants();
    });
}

#[test]
fn the_price_move_of_a_close_is_bounded_by_the_lift_cap() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // One long fills the 1% cap.
        let most = POOL_TAO / 101;
        assert_ok!(open_long(
            alice(),
            netuid,
            most,
            50_000 * RAO,
            LONG_INTEREST
        ));
        // The price halves during the loan.
        set_spot(netuid, 0.05);
        let before = spot(netuid).to_num::<f64>();
        assert_ok!(close(alice(), netuid));
        // The close puts back the TAO and the alpha of the open, at the old ratio: the
        // price moves up by about half a percent, and no more.
        let moved = spot(netuid).to_num::<f64>() / before - 1.0;
        assert!(moved > 0.004 && moved < 0.006, "{moved}");
        assert_invariants();
    });
}
