//! `close_long` (`SPEC-longs.md` section 6; invariants 5 and 13): the interest is settled
//! from the collateral first, the pool gets back exactly what was lifted, the holder gets
//! back the collateral that is left. Excess alpha restored over the open's lifted alpha
//! (including interest sales) is burned (Karl / Jacob, 2026-12-10–11).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use pallet_subtensor::{SubnetTAO, TotalStake};
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{DebtIndexes, Error, Event, HolderPositions, TotalPositions, views::LongCloseQuote};

fn close(who: U256, netuid: NetUid) -> frame_support::dispatch::DispatchResult {
    Lending::close_long(RuntimeOrigin::signed(who), netuid)
}

#[test]
fn a_close_settles_the_interest_and_puts_back_exactly_what_was_lifted() {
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
        let author_held = balance(&U256::from(BLOCK_AUTHOR));
        // The interest of 500 blocks, and the collateral whose sale pays it.
        let due = interest_at(LIFT, 2_000, 500);
        let sell = least_alpha_for(netuid, LONG_COLLATERAL, due);
        let proceeds = sale(netuid, sell);
        assert!(proceeds >= due && proceeds <= due + 2);
        let quote = Lending::quote_close_long(&alice(), netuid).unwrap();
        assert_eq!(
            quote,
            LongCloseQuote {
                interest_burned: proceeds,
                alpha_sold: sell,
                lifted_tao: LIFT,
                lifted_alpha: pos.lifted_alpha,
                collateral_returned: LONG_COLLATERAL - sell,
            }
        );

        System::reset_events();
        assert_ok!(close(alice(), netuid));
        let alpha_burned = lending_events()
            .iter()
            .find_map(|event| match event {
                Event::LongAlphaSqueezeBurned { alpha, .. } => Some(*alpha),
                _ => None,
            })
            .expect("interest sales restore alpha above the lift; the excess burns");
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: proceeds,
                    alpha_sold: sell,
                    rate_bps: 2_000,
                },
                Event::LongAlphaSqueezeBurned {
                    who: alice(),
                    netuid,
                    alpha: alpha_burned,
                },
                Event::LongClosed {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: pos.lifted_alpha,
                    interest_burned: proceeds,
                    collateral_returned: LONG_COLLATERAL - sell,
                },
            ]
        );
        // Invariant 13: the pool got back exactly the stored lift, TAO and alpha, at
        // whatever the price is now, then lost the excess-alpha burn. The interest sale
        // pays no swap fee: the block author got nothing.
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author_held);
        assert_eq!(pool_tao(netuid), pool + LIFT - proceeds);
        assert_eq!(
            pool_alpha(netuid),
            pool_a + pos.lifted_alpha + sell - alpha_burned
        );
        assert_eq!(
            TotalStake::<Test>::get().to_u64(),
            total_stake + LIFT - proceeds
        );
        // The holder paid the lifted TAO and got back all the collateral the interest left.
        assert_eq!(balance(&alice()), held - LIFT);
        assert_eq!(stake(alice(), netuid), staked + LONG_COLLATERAL - sell);
        // Excess alpha left issuance; the only TAO that left issuance is the interest.
        assert_eq!(alpha_issuance(netuid), alpha_issued - alpha_burned);
        assert_eq!(alpha_out(netuid), outside - pos.lifted_alpha - sell);
        assert_eq!(tao_issuance(), tao_issued - proceeds);
        // Every record of the position is gone.
        assert!(long(alice(), netuid).is_none());
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(lift_total(netuid), 0);
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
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
        System::reset_events();
        assert_ok!(close(alice(), netuid));
        // No block passed: no interest accrued, and no collateral was sold.
        assert_eq!(
            lending_events(),
            vec![Event::LongClosed {
                who: alice(),
                netuid,
                lifted_tao: LIFT,
                lifted_alpha: 1_000 * RAO,
                interest_burned: 0,
                collateral_returned: LONG_COLLATERAL,
            }]
        );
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
        // The quote does not look at the free balance: it still prints the close.
        let quote = Lending::quote_close_long(&alice(), netuid).unwrap();
        assert_eq!(quote.lifted_tao, LIFT);
        assert!(quote.collateral_returned > 0);
        fund(&alice(), EXISTENTIAL_DEPOSIT);
        assert_ok!(close(alice(), netuid));
        assert_eq!(balance(&alice()), EXISTENTIAL_DEPOSIT);
        assert_invariants();
    });
}

// Decision of 2026-12-03: a close of a long never takes interest from the holder's free
// balance, and is never refused for interest. The interest sale always counts as done: if
// the collateral does not sell for the interest, all of it is sold, the interest is paid,
// and the close goes on. The holder pays the lifted TAO and nothing more.
#[test]
fn a_close_never_takes_unpaid_interest_from_the_holder() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let pos = long(alice(), netuid).unwrap();
        // Interest sales have left the long a collateral that sells for next to nothing.
        set_long_collateral(netuid, alice(), 1_000_000);
        run_lending_to(901);
        // Such a collateral pays the rate cap: 900 blocks at 200% on the lifted TAO.
        let due = interest_at(LIFT, 20_000, 900);
        let worth = sale(netuid, 1_000_000);
        assert!(worth > 0 && worth < due / 100);
        let held = balance(&alice());
        let staked = stake(alice(), netuid);
        let issued = tao_issuance();
        assert_eq!(
            Lending::quote_close_long(&alice(), netuid),
            Ok(LongCloseQuote {
                interest_burned: worth,
                alpha_sold: 1_000_000,
                lifted_tao: LIFT,
                lifted_alpha: pos.lifted_alpha,
                collateral_returned: 0,
            })
        );
        System::reset_events();
        assert_ok!(close(alice(), netuid));
        let alpha_burned = lending_events()
            .iter()
            .find_map(|event| match event {
                Event::LongAlphaSqueezeBurned { alpha, .. } => Some(*alpha),
                _ => None,
            })
            .expect("collateral sold for interest counts toward the excess cap");
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: worth,
                    alpha_sold: 1_000_000,
                    rate_bps: 20_000,
                },
                Event::LongAlphaSqueezeBurned {
                    who: alice(),
                    netuid,
                    alpha: alpha_burned,
                },
                Event::LongClosed {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: pos.lifted_alpha,
                    interest_burned: worth,
                    collateral_returned: 0,
                },
            ]
        );
        // The holder paid the lifted TAO, to the rao: the interest the collateral did not
        // pay is not taken from the free balance.
        assert_eq!(balance(&alice()), held - LIFT);
        assert_eq!(stake(alice(), netuid), staked);
        assert_eq!(tao_issuance(), issued - worth);
        assert!(long(alice(), netuid).is_none());
        assert_invariants();
    });
}

// A close on a pool that takes no sale at all. The collateral sells for nothing, so all of
// it is put up for the interest, and the pool takes none of it as a trade. The sale counts
// as done all the same: the alpha goes into the pool, and the close goes through. Excess
// over the open's lifted alpha is then burned.
#[test]
fn a_close_goes_through_when_the_pool_takes_no_sale() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let pos = long(alice(), netuid).unwrap();
        run_lending_to(901);
        // The pool has no TAO to pay a sale with.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
        assert_eq!(sale(netuid, LONG_COLLATERAL), 0);
        let held = balance(&alice());
        let staked = stake(alice(), netuid);
        let pool_a = pool_alpha(netuid);
        let issued = tao_issuance();
        let alpha_issued = alpha_issuance(netuid);
        System::reset_events();
        assert_ok!(close(alice(), netuid));
        let alpha_burned = lending_events()
            .iter()
            .find_map(|event| match event {
                Event::LongAlphaSqueezeBurned { alpha, .. } => Some(*alpha),
                _ => None,
            })
            .expect("interest alpha above the lift burns");
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: 0,
                    alpha_sold: LONG_COLLATERAL,
                    rate_bps: 20_000,
                },
                Event::LongAlphaSqueezeBurned {
                    who: alice(),
                    netuid,
                    alpha: alpha_burned,
                },
                Event::LongClosed {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: pos.lifted_alpha,
                    interest_burned: 0,
                    collateral_returned: 0,
                },
            ]
        );
        assert_eq!(balance(&alice()), held - LIFT);
        assert_eq!(stake(alice(), netuid), staked);
        assert_eq!(
            pool_alpha(netuid),
            pool_a + LONG_COLLATERAL + pos.lifted_alpha - alpha_burned
        );
        assert_eq!(alpha_issuance(netuid), alpha_issued - alpha_burned);
        assert_eq!(pool_tao(netuid), LIFT);
        assert_eq!(tao_issuance(), issued);
        assert!(long(alice(), netuid).is_none());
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
        for who in [alice(), bob(), carol()] {
            open_standard_long(who, netuid);
        }
        assert_ok!(Lending::set_is_longing_enabled(
            RuntimeOrigin::root(),
            false
        ));
        // No new long opens.
        assert_noop!(
            open_long(dave(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::LongingDisabled
        );
        // Interest is charged from every open long: here at the last block of their
        // charge window.
        System::reset_events();
        jump_lending_to(3_599);
        assert_eq!(long_charges().len(), 3);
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
        System::reset_events();
        // The two longs that are left end in the first two blocks of their end window.
        run_lending_to(7_202);
        assert_eq!(
            lending_events()
                .iter()
                .filter(|event| matches!(event, Event::LongExpired { .. }))
                .count(),
            2
        );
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
        assert_ok!(open_long(alice(), netuid, most, 50_000 * RAO));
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
