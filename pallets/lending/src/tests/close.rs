//! `close_short` and `add_collateral` (spec section 6; invariants 3, 6 and 7).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok, traits::GetCallName};
use pallet_subtensor::{SubnetAlphaIn, TotalStake};
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{Due, Error, Event, Expiries, HolderPositions, TotalPositions};

fn close(who: U256, netuid: NetUid, max_tao_in: u64) -> frame_support::dispatch::DispatchResult {
    Lending::close_short(RuntimeOrigin::signed(who), netuid, max_tao_in)
}

fn top_up(who: U256, netuid: NetUid, amount: u64) -> frame_support::dispatch::DispatchResult {
    Lending::add_collateral(RuntimeOrigin::signed(who), netuid, amount)
}

/// Makes alpha scarce in the pool of `netuid`: the same TAO against a sixth of the alpha, so
/// the spot price is six times what it was.
fn pump(netuid: NetUid) {
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) / 6));
}

#[test]
fn a_close_settles_interest_buys_back_burns_and_refunds() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let issued = alpha_issuance(netuid);
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let custody_account = custody(alice(), netuid);
        step_lending(100);
        let quote = Lending::quote_close_short(&alice(), netuid).unwrap();
        let tao_issued = tao_issuance();
        let author_before = balance(&U256::from(BLOCK_AUTHOR));
        let pool_before = pool_tao(netuid);
        let stake_before = TotalStake::<Test>::get().to_u64();
        // 100 blocks of interest at the base rate on the debt at the spot price.
        let interest = flat_interest(&opened, netuid, 2_000, 100).owed;
        System::reset_events();

        assert_ok!(close(alice(), netuid, quote.cost));

        assert!(interest > 0);
        assert_eq!(quote.interest, interest);
        let refund = opened.proceeds + opened.collateral - interest - quote.cost;
        assert_eq!(quote.refund, refund);
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    burned: interest,
                    rate_bps: 2_000,
                },
                Event::PositionClosed {
                    who: alice(),
                    netuid,
                    alpha: Q,
                    cost: quote.cost,
                    refund,
                },
            ]
        );
        // The buy-back cost a little more than the sale paid: the round trip pays two fees.
        assert!(quote.cost > opened.proceeds);

        // Every record of the position is gone and custody is empty.
        assert!(position(alice(), netuid).is_none());
        assert!(!Due::<Test>::contains_key(
            opened.charge_at,
            (Side::Short, netuid, alice())
        ));
        assert!(!Expiries::<Test>::contains_key((
            Side::Short,
            opened.opened_at.to_be_bytes(),
            netuid,
            alice()
        )));
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(balance(&custody_account), 0);
        assert_eq!(
            balance(&alice()),
            START_BALANCE - interest - (quote.cost - opened.proceeds)
        );

        // Invariant 6: the alpha bought is burned, all of `q`.
        assert_eq!(alpha_issuance(netuid), issued);
        // Invariant 7: only the interest left TAO issuance. The cost went to the pool, less
        // the author's fee.
        assert_eq!(tao_issuance(), tao_issued - interest);
        let author_fee = balance(&U256::from(BLOCK_AUTHOR)) - author_before;
        assert!(author_fee > 0);
        assert_eq!(pool_tao(netuid), pool_before + quote.cost - author_fee);
        assert_eq!(
            TotalStake::<Test>::get().to_u64(),
            stake_before + quote.cost - author_fee
        );
        assert_invariants();
    });
}

#[test]
fn a_close_needs_a_position_and_a_signed_origin() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_noop!(close(alice(), netuid, u64::MAX), Error::<Test>::NoPosition);
        open_standard(alice(), netuid);
        assert_noop!(close(bob(), netuid, u64::MAX), Error::<Test>::NoPosition);
        assert_noop!(
            close(alice(), NetUid::from(77), u64::MAX),
            Error::<Test>::NoPosition
        );
        assert_noop!(
            Lending::close_short(RuntimeOrigin::root(), netuid, u64::MAX),
            DispatchError::BadOrigin
        );
        assert_ok!(close(alice(), netuid, u64::MAX));
        // The whole position closes: there is nothing left to close again.
        assert_noop!(close(alice(), netuid, u64::MAX), Error::<Test>::NoPosition);
    });
}

#[test]
fn a_close_respects_max_tao_in_to_the_rao() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let cost = Lending::quote_close_short(&alice(), netuid).unwrap().cost;
        assert_noop!(
            close(alice(), netuid, cost - 1),
            Error::<Test>::SlippageExceeded
        );
        assert_noop!(close(alice(), netuid, 0), Error::<Test>::SlippageExceeded);
        assert_ok!(close(alice(), netuid, cost));
        assert_invariants();
    });
}

#[test]
fn the_buy_back_cost_is_the_smallest_input_that_buys_q() {
    for weight in [10, 30, 50, 70, 90] {
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet_weighted(weight);
            for q in [Q, 137 * RAO + 1, 3_333 * RAO] {
                let cost = Lending::buy_cost(netuid, q).unwrap();
                let buys = |tao: u64| {
                    SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(tao))
                        .unwrap()
                        .to_u64()
                };
                assert!(buys(cost) >= q, "weight {weight} q {q}");
                assert!(buys(cost - 1) < q, "weight {weight} q {q}");
            }
            assert_eq!(Lending::buy_cost(netuid, 0), Some(0));
            // The pool cannot sell all of its alpha, or more.
            assert_eq!(Lending::buy_cost(netuid, pool_alpha(netuid)), None);
            assert_eq!(Lending::buy_cost(netuid, u64::MAX), None);
        });
    }
}

#[test]
fn closes_trade_on_weighted_pools_as_the_swap_does() {
    for weight in [10, 30, 50, 70, 90] {
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet_weighted(weight);
            uncap(netuid);
            let issued = alpha_issuance(netuid);
            let pool = pool_alpha(netuid);
            open_min(alice(), netuid, Q);
            let quote = Lending::quote_close_short(&alice(), netuid).unwrap();
            System::reset_events();
            assert_ok!(close(alice(), netuid, quote.cost));
            // The quote is the close, to the rao, and exactly `q` left the pool again.
            assert_eq!(
                last_event(),
                Event::PositionClosed {
                    who: alice(),
                    netuid,
                    alpha: Q,
                    cost: quote.cost,
                    refund: quote.refund,
                },
                "weight {weight}"
            );
            assert_eq!(alpha_issuance(netuid), issued);
            assert_eq!(pool_alpha(netuid), pool);
            assert_invariants();
        });
    }
}

#[test]
fn a_close_that_holdings_cannot_pay_is_insolvent() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        pump(netuid);
        let cost = Lending::buy_cost(netuid, Q).unwrap();
        assert!(cost > pos.proceeds + pos.collateral);
        assert_noop!(
            close(alice(), netuid, u64::MAX),
            Error::<Test>::CloseInsolvent
        );
        // The caller's own bound is checked first.
        assert_noop!(
            close(alice(), netuid, cost - 1),
            Error::<Test>::SlippageExceeded
        );
        assert_eq!(
            Lending::quote_close_short(&alice(), netuid),
            Err(Error::<Test>::CloseInsolvent.into())
        );
        // A top-up makes it payable: the buy-back spends the proceeds first, then collateral.
        let missing = cost - pos.proceeds - pos.collateral;
        assert_ok!(top_up(alice(), netuid, missing));
        System::reset_events();
        assert_ok!(close(alice(), netuid, u64::MAX));
        assert_eq!(
            last_event(),
            Event::PositionClosed {
                who: alice(),
                netuid,
                alpha: Q,
                cost,
                refund: 0,
            }
        );
        assert_invariants();
    });
}

#[test]
fn a_close_the_pool_cannot_fill_at_any_price_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        // Less alpha in the pool than the short owes.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(Q / 2));
        assert_noop!(
            close(alice(), netuid, u64::MAX),
            Error::<Test>::SlippageExceeded
        );
    });
}

#[test]
fn a_profitable_close_pays_from_the_proceeds_alone() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        // The price falls: twice the alpha against the same TAO.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) * 2));
        let cost = Lending::buy_cost(netuid, Q).unwrap();
        assert!(cost < pos.proceeds);
        assert_ok!(close(alice(), netuid, u64::MAX));
        // The holder keeps the collateral and the difference: the short's profit.
        assert_eq!(balance(&alice()), START_BALANCE + pos.proceeds - cost);
        assert_invariants();
    });
}

#[test]
fn close_and_top_up_work_with_shorting_off() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(top_up(alice(), netuid, RAO));
        assert_ok!(close(alice(), netuid, u64::MAX));
        assert_invariants();
    });
}

#[test]
fn close_and_top_up_are_refused_while_the_subnet_dissolves() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_noop!(
            close(alice(), netuid, u64::MAX),
            Error::<Test>::DissolutionInProgress
        );
        assert_noop!(
            top_up(alice(), netuid, RAO),
            Error::<Test>::DissolutionInProgress
        );
        // The dissolution check comes before the position: no short, same answer.
        assert_noop!(
            close(bob(), netuid, u64::MAX),
            Error::<Test>::DissolutionInProgress
        );
        assert_noop!(
            top_up(bob(), netuid, RAO),
            Error::<Test>::DissolutionInProgress
        );
    });
}

#[test]
fn a_top_up_settles_interest_first_then_adds_to_the_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        step_lending(250);
        let tao_issued = tao_issuance();
        let pool = pool_tao(netuid);
        System::reset_events();

        assert_ok!(top_up(alice(), netuid, 7 * RAO));

        let interest = flat_interest(&opened, netuid, 2_000, 250).owed;
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    burned: interest,
                    rate_bps: 2_000,
                },
                Event::CollateralAdded {
                    who: alice(),
                    netuid,
                    amount: 7 * RAO,
                },
            ]
        );
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, COLLATERAL - interest + 7 * RAO);
        assert_eq!((pos.q, pos.proceeds), (opened.q, opened.proceeds));
        assert_eq!(pos.accrual.seen, debt_sums(netuid));
        assert_eq!(pos.accrual.seen, flat_sums(spot(netuid), 2_000, 250));
        assert_eq!(pos.accrual.due, 0);
        // The schedule and the expiry do not move.
        assert_eq!(
            (pos.charge_at, pos.opened_at),
            (opened.charge_at, opened.opened_at)
        );
        assert_eq!(balance(&alice()), START_BALANCE - COLLATERAL - 7 * RAO);
        // Invariant 7: the interest left issuance; no pool was credited.
        assert_eq!(tao_issuance(), tao_issued - interest);
        assert_eq!(pool_tao(netuid), pool);
        assert_invariants();
    });
}

#[test]
fn a_top_up_needs_a_position_an_amount_and_the_funds() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_noop!(top_up(alice(), netuid, RAO), Error::<Test>::NoPosition);
        open_standard(alice(), netuid);
        assert_noop!(top_up(bob(), netuid, RAO), Error::<Test>::NoPosition);
        assert_noop!(top_up(alice(), netuid, 0), Error::<Test>::InvalidAmount);
        assert_noop!(
            top_up(alice(), netuid, START_BALANCE),
            Error::<Test>::InsufficientBalance
        );
        // The holder keeps its existential deposit.
        let free = balance(&alice());
        assert_noop!(
            top_up(alice(), netuid, free),
            Error::<Test>::InsufficientBalance
        );
        assert_noop!(
            top_up(alice(), netuid, free - EXISTENTIAL_DEPOSIT + 1),
            Error::<Test>::InsufficientBalance
        );
        assert_noop!(
            Lending::add_collateral(RuntimeOrigin::root(), netuid, RAO),
            DispatchError::BadOrigin
        );
        assert_ok!(top_up(alice(), netuid, free - EXISTENTIAL_DEPOSIT));
        assert_eq!(balance(&alice()), EXISTENTIAL_DEPOSIT);
        assert_invariants();
    });
}

#[test]
fn a_top_up_that_would_overflow_the_books_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        // The books are `u64`: an amount that takes `C`, or `C + P`, past it is refused before
        // the balance is read.
        assert_noop!(top_up(alice(), netuid, u64::MAX), Error::<Test>::Overflow);
        let pos = position(alice(), netuid).unwrap();
        assert_noop!(
            top_up(
                alice(),
                netuid,
                u64::MAX - pos.collateral - pos.proceeds + 1
            ),
            Error::<Test>::Overflow
        );
        assert_noop!(
            top_up(alice(), netuid, u64::MAX - pos.collateral - pos.proceeds),
            Error::<Test>::InsufficientBalance
        );
    });
}

#[test]
fn there_is_no_withdrawal_of_collateral_or_proceeds() {
    // The pallet has three user calls for a short and four for a long, and none of them
    // takes funds out of an open position.
    let mut calls = crate::Call::<Test>::get_call_names().to_vec();
    calls.sort_unstable();
    assert_eq!(
        calls,
        vec![
            "add_collateral",
            "add_long_collateral",
            "add_long_interest",
            "close_long",
            "close_short",
            "open_long",
            "open_short",
            "set_is_longing_enabled",
            "set_is_shorting_enabled",
            "set_lending_params",
            "set_long_params",
            "set_short_params",
            "set_work_budgets",
        ]
    );
}

#[test]
fn a_surplus_sent_to_custody_goes_back_to_the_holder_at_the_close() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        // Anyone can send TAO to a custody account. The books do not count it.
        fund(&custody(alice(), netuid), 5 * RAO);
        assert_ok!(Lending::do_try_state());
        let cost = Lending::buy_cost(netuid, Q).unwrap();
        System::reset_events();
        assert_ok!(close(alice(), netuid, u64::MAX));
        assert_eq!(
            last_event(),
            Event::PositionClosed {
                who: alice(),
                netuid,
                alpha: Q,
                cost,
                refund: pos.proceeds + pos.collateral + 5 * RAO - cost,
            }
        );
        assert_invariants();
    });
}
