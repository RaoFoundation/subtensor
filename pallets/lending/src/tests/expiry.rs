//! The maximum duration and the automatic close (spec section 9; invariants 6 and 10).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::SubnetAlphaIn;
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    Due, Event, Expiries, ShortParamsStore, TotalPositions, WorkBudgetsStore,
    math::accrue,
    params::{ShortParams, WorkBudgets},
};

fn set_duration(blocks: u32) {
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        ShortParams {
            max_short_duration_blocks: blocks,
            ..ShortParamsStore::<Test>::get()
        }
    ));
}

fn set_expiry_budget(budget: u32) {
    assert_ok!(Lending::set_work_budgets(
        RuntimeOrigin::root(),
        WorkBudgets {
            max_expiries_per_block: budget,
            ..WorkBudgetsStore::<Test>::get()
        }
    ));
}

/// The `ShortExpired` events since the last reset, as
/// `(who, alpha_bought, tao_spent, refund, residual_alpha)`.
fn expiries() -> Vec<(U256, u64, u64, u64, u64)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ShortExpired {
                who,
                alpha_bought,
                tao_spent,
                refund,
                residual_alpha,
                ..
            } => Some((who, alpha_bought, tao_spent, refund, residual_alpha)),
            _ => None,
        })
        .collect()
}

/// Opens a short of 120 alpha (about 12 TAO) for `who`.
fn open_small(who: U256, netuid: NetUid) {
    assert_ok!(Lending::open_short(
        RuntimeOrigin::signed(who),
        netuid,
        120 * RAO,
        48 * RAO,
        0
    ));
}

#[test]
fn a_short_expires_at_its_maximum_duration_and_closes_in_full() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let issued = alpha_issuance(netuid);
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let custody_account = custody(alice(), netuid);
        assert_eq!(Lending::expires_at(opened.opened_at), 50_401);
        // Seven days of charges on the way; no expiry before the block.
        System::reset_events();
        run_lending_to(50_400);
        assert!(expiries().is_empty());
        let before = position(alice(), netuid).unwrap();
        assert_eq!(before.accrual.last_accrued, 1 + 27 * 1_800);
        let cost = Lending::buy_cost(netuid, Q).unwrap();
        let tao_issued = tao_issuance();
        System::reset_events();

        run_lending_to(50_401);

        // The expiry is a full close: the interest since the last charge first, then the
        // buy-back of all of `q`, with no slippage bound, and the refund.
        let interest = accrue(
            before.notional(slow(netuid)),
            2_000,
            1_800,
            before.accrual.remainder,
        )
        .owed;
        let refund = before.proceeds + before.collateral - interest - cost;
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    burned: interest,
                    rate_bps: 2_000,
                },
                Event::ShortExpired {
                    who: alice(),
                    netuid,
                    alpha_bought: Q,
                    tao_spent: cost,
                    refund,
                    residual_alpha: 0,
                },
            ]
        );
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(Expiries::<Test>::iter().count(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(balance(&custody_account), 0);
        assert_eq!(balance(&alice()), START_BALANCE - COLLATERAL + refund);
        // Invariant 6: all of `q` was bought and burned. Invariant 7: only interest left
        // TAO issuance.
        assert_eq!(alpha_issuance(netuid), issued);
        assert_eq!(tao_issuance(), tao_issued - interest);
        assert_invariants();
    });
}

#[test]
fn raising_the_duration_extends_open_shorts() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(50_000);
        set_duration(100_000);
        assert_eq!(Lending::expires_at(1), 100_001);
        System::reset_events();
        run_lending_to(100_000);
        assert!(expiries().is_empty());
        assert!(position(alice(), netuid).is_some());
        run_lending_to(100_001);
        assert_eq!(expiries().len(), 1);
        assert_invariants();
    });
}

#[test]
fn lowering_the_duration_makes_older_shorts_overdue_at_once() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(9_000);
        open_standard(bob(), netuid);
        run_lending_to(10_000);
        // One day: Alice's short, 9,999 blocks old, is overdue; Bob's, 1,000 old, is not.
        set_duration(7_200);
        System::reset_events();
        run_lending_to(10_001);
        assert_eq!(expiries().len(), 1);
        assert_eq!(expiries()[0].0, alice());
        assert!(position(bob(), netuid).is_some());
        // Bob's expires on its own day.
        System::reset_events();
        run_lending_to(9_000 + 7_199);
        assert!(expiries().is_empty());
        run_lending_to(9_000 + 7_200);
        assert_eq!(expiries()[0].0, bob());
        assert_invariants();
    });
}

#[test]
fn expiries_run_oldest_first_within_the_block_budget() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let holders: Vec<U256> = (0..10).map(trader).collect();
        // One open a block, in an order that is not the order of the account ids.
        for (index, who) in holders.iter().rev().enumerate() {
            System::set_block_number(100 + index as u64);
            open_small(*who, netuid);
        }
        set_expiry_budget(3);
        run_lending_to(20_000);
        assert_eq!(TotalPositions::<Test>::get(), 10);
        // A cut makes all ten overdue in one block. They are closed three a block, oldest
        // opening block first, and the rest carries over.
        set_duration(7_200);
        let mut order = Vec::new();
        for (block, expected) in [(20_001u64, 3usize), (20_002, 3), (20_003, 3), (20_004, 1)] {
            System::reset_events();
            run_lending_to(block);
            let now = expiries();
            assert_eq!(now.len(), expected, "block {block}");
            order.extend(now.into_iter().map(|expired| expired.0));
            assert_eq!(TotalPositions::<Test>::get() as usize, 10 - order.len());
            assert_invariants();
        }
        let oldest_first: Vec<U256> = holders.iter().rev().copied().collect();
        assert_eq!(order, oldest_first);
        System::reset_events();
        run_lending_to(20_010);
        assert!(expiries().is_empty());
    });
}

#[test]
fn a_cut_that_makes_many_shorts_overdue_is_spread_over_blocks() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..150 {
            open_small(trader(index), netuid);
        }
        run_lending_to(8_000);
        set_duration(7_200);
        // The default budget is 16 a block: 150 shorts take ten blocks, never more than 16.
        let mut left = 150u32;
        let mut blocks = 0;
        while left > 0 {
            System::reset_events();
            step_lending(1);
            blocks += 1;
            let taken = expiries().len() as u32;
            assert_eq!(taken, left.min(16));
            left -= taken;
            assert_eq!(TotalPositions::<Test>::get(), left);
        }
        assert_eq!(blocks, 10);
        assert_eq!(books(netuid).0, 0);
        assert_invariants();
    });
}

#[test]
fn an_expiry_that_cannot_buy_all_of_q_burns_what_it_buys_and_leaves_the_rest_residual() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_duration(7_200);
        // The price rises six times: proceeds and collateral together cannot buy `q` back.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) / 6));
        let issued = alpha_issuance(netuid);
        run_lending_to(7_200);
        let before = position(alice(), netuid).unwrap();
        let interest = accrue(
            before.notional(slow(netuid)),
            2_000,
            1_800,
            before.accrual.remainder,
        )
        .owed;
        let funds = before.proceeds + before.collateral - interest;
        assert!(Lending::buy_cost(netuid, Q).unwrap() > funds);
        let buys = SubtensorModule::lending_sim_buy(netuid, funds.into())
            .unwrap()
            .to_u64();
        assert!(buys > 0 && buys < Q);
        let holder = balance(&alice());
        let pool = pool_tao(netuid);
        let author = balance(&U256::from(BLOCK_AUTHOR));
        System::reset_events();

        run_lending_to(7_201);

        // All the funds were spent, what they bought is burned and the rest is residual.
        assert_eq!(expiries(), vec![(alice(), buys, funds, 0, Q - buys)]);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, Q - buys, 0));
        assert_eq!(alpha_issuance(netuid), issued - buys);
        assert_eq!(balance(&alice()), holder);
        let author_fee = balance(&U256::from(BLOCK_AUTHOR)) - author;
        assert_eq!(pool_tao(netuid), pool + funds - author_fee);
        assert_invariants();
    });
}

#[test]
fn an_expiry_has_no_slippage_bound() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_duration(7_200);
        run_lending_to(7_200);
        // The price triples in the block before the expiry. The holdings still pay for it,
        // so the close goes through at that price.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) / 3));
        let cost = Lending::buy_cost(netuid, Q).unwrap();
        let opened = position(alice(), netuid).unwrap();
        assert!(cost > 2 * opened.proceeds);
        System::reset_events();
        run_lending_to(7_201);
        let expired = expiries();
        assert_eq!(expired.len(), 1);
        assert_eq!((expired[0].1, expired[0].2, expired[0].4), (Q, cost, 0));
        assert_invariants();
    });
}

#[test]
fn an_expiry_on_a_pool_that_cannot_trade_buys_nothing_and_refunds_the_holdings() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_duration(7_200);
        run_lending_to(7_200);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(1_000));
        let before = position(alice(), netuid).unwrap();
        let holder = balance(&alice());
        System::reset_events();
        run_lending_to(7_201);
        // The walk is not held up: the short ends, `q` is residual and the TAO goes back.
        let expired = expiries();
        assert_eq!(expired.len(), 1);
        let (_, bought, spent, refund, residual) = expired[0];
        assert_eq!((bought, spent, residual), (0, 0, Q));
        assert!(refund > before.proceeds && refund < before.proceeds + before.collateral);
        assert_eq!(balance(&alice()), holder + refund);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, Q, 0));
        assert_invariants();
    });
}

#[test]
fn a_short_of_a_dissolving_subnet_is_skipped() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let other = another_subnet(1);
        System::set_block_number(5);
        open_standard(bob(), other);
        set_duration(7_200);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        run_lending_to(7_201);
        // Alice's short is the oldest and is overdue, but its subnet is being dissolved: its
        // index entry is dropped and the position is left to the settlement.
        assert!(expiries().is_empty());
        assert!(position(alice(), netuid).is_some());
        assert_eq!(Expiries::<Test>::iter().count(), 1);
        // It does not hold up the shorts behind it.
        run_lending_to(7_205);
        assert_eq!(expiries().len(), 1);
        assert_eq!(expiries()[0].0, bob());
        assert!(position(alice(), netuid).is_some());
        assert_invariants();
    });
}

#[test]
fn a_closed_short_never_expires() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        assert_eq!(Expiries::<Test>::iter().count(), 1);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert_eq!(Expiries::<Test>::iter().count(), 0);
        // A short opened later on the same subnet has its own entry and its own clock.
        System::set_block_number(40_000);
        open_standard(alice(), netuid);
        System::reset_events();
        run_lending_to(50_401);
        assert!(expiries().is_empty());
        run_lending_to(40_000 + 50_400);
        assert_eq!(expiries().len(), 1);
        assert_invariants();
    });
}

#[test]
fn the_index_iterates_in_block_order_past_byte_boundaries() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Opening blocks whose little-endian bytes would sort the other way round.
        let blocks = [255u64, 256, 511, 65_535, 65_536, 70_000];
        for (index, block) in blocks.iter().enumerate() {
            System::set_block_number(*block);
            open_small(trader(index as u64), netuid);
        }
        let stored: Vec<u64> = Expiries::<Test>::iter_keys()
            .map(|(opened, _, _)| u64::from_be_bytes(opened))
            .collect();
        assert_eq!(stored, blocks.to_vec());
        set_duration(7_200);
        set_expiry_budget(1);
        let mut order = Vec::new();
        System::set_block_number(90_000);
        for _ in 0..6 {
            System::reset_events();
            step_lending(1);
            order.push(expiries()[0].0);
        }
        let expected: Vec<U256> = (0..6).map(trader).collect();
        assert_eq!(order, expected);
        assert_invariants();
    });
}

/// A property test of the expiry walk: random opens over time, random changes of the
/// duration and of the budget. Every expiry is of a short that was due, the walk takes them
/// oldest first and never more than the budget, and a block that ends under its budget
/// leaves no overdue short behind (invariant 10).
#[test]
fn property_expiries_are_due_ordered_and_bounded() {
    for seed in 1..=10u64 {
        new_test_ext().execute_with(|| {
            let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
            let netuid = lending_subnet();
            uncap(netuid);
            let mut next_trader = 0u64;
            let mut budget = 16u32;
            let mut burned_alpha = 0u64;
            let issued = alpha_issuance(netuid);
            let mut minted = 0u64;
            for _ in 0..120 {
                if rng.chance(60) && TotalPositions::<Test>::get() < 60 {
                    for _ in 0..rng.range(1, 4) {
                        open_small(trader(next_trader), netuid);
                        next_trader += 1;
                        minted += 120 * RAO;
                    }
                }
                if rng.chance(15) {
                    set_duration(rng.range(7_200, 60_000) as u32);
                }
                if rng.chance(15) {
                    budget = rng.range(1, 20) as u32;
                    set_expiry_budget(budget);
                }
                let now = System::block_number() + rng.range(1, 3_000);
                let duration = u64::from(ShortParamsStore::<Test>::get().max_short_duration_blocks);
                // The shorts that are due at `now`, oldest first.
                let mut due: Vec<(u64, U256)> = crate::Positions::<Test>::iter_prefix(netuid)
                    .filter(|(_, pos)| pos.opened_at + duration <= now)
                    .map(|(who, pos)| (pos.opened_at, who))
                    .collect();
                due.sort();
                System::reset_events();
                jump_lending_to(now);
                let expired = expiries();
                assert!(expired.len() <= budget as usize, "seed {seed}");
                assert_eq!(expired.len(), due.len().min(budget as usize), "seed {seed}");
                // Oldest opening block first; shorts of one block in any order.
                for (index, (who, bought, _, _, residual)) in expired.iter().enumerate() {
                    let opened_at = due.iter().find(|(_, holder)| holder == who).unwrap().0;
                    assert!(opened_at <= due[expired.len() - 1].0, "seed {seed}");
                    if index > 0 {
                        let previous = due
                            .iter()
                            .find(|(_, holder)| *holder == expired[index - 1].0)
                            .unwrap()
                            .0;
                        assert!(previous <= opened_at, "seed {seed}");
                    }
                    assert_eq!(bought + residual, 120 * RAO);
                    burned_alpha += bought;
                }
                // Invariant 10: under the budget, nothing overdue is left.
                if expired.len() < budget as usize {
                    assert!(
                        crate::Positions::<Test>::iter_prefix(netuid)
                            .all(|(_, pos)| pos.opened_at + duration > now),
                        "seed {seed}"
                    );
                }
                // Invariant 6.
                assert_eq!(
                    alpha_issuance(netuid),
                    issued + minted - burned_alpha,
                    "seed {seed}"
                );
                assert_invariants();
            }
        });
    }
}
