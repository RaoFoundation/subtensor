//! The maximum duration and the chain's close (spec section 9; invariants 6 and 10): an
//! end is a full close, all of `q` or nothing. Most of these tests run on the block
//! hashes that end a short at the first block of its end window, `opened_at + duration`
//! (`setup`); the ends on a chain with ordinary hashes are in `schedule`. A short the chain cannot close stays
//! open, overdue and at the rate cap, and each of its scheduled charges tries the close
//! again, until it goes through or the short defaults.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use pallet_subtensor::{LendingInterface, SubnetAlphaIn};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    Error, Event, ShortParamsStore, TotalPositions, WorkBudgetsStore,
    math::{DebtSums, RATE_DEN, accrue_at_cap},
    params::{ShortParams, WorkBudgets},
    positions::Fee,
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
/// `(who, alpha_bought, tao_spent, refund)`.
fn expiries() -> Vec<(U256, u64, u64, u64)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ShortExpired {
                who,
                alpha_bought,
                tao_spent,
                refund,
                ..
            } => Some((who, alpha_bought, tao_spent, refund)),
            _ => None,
        })
        .collect()
}

/// The holders of the `ShortOverdue` events since the last reset.
fn overdue() -> Vec<U256> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ShortOverdue { who, .. } => Some(who),
            _ => None,
        })
        .collect()
}

/// The `InterestCharged` events since the last reset, as `(tao, rate_bps)`.
fn charges() -> Vec<(u64, u32)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::InterestCharged { tao, rate_bps, .. } => Some((tao, rate_bps)),
            _ => None,
        })
        .collect()
}

/// The price of the pool of `netuid` times `factor`, by its alpha reserve. Returns the
/// reserve as it was, to put back.
fn pump(netuid: NetUid, factor: u64) -> u64 {
    let alpha = pool_alpha(netuid);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / factor));
    alpha
}

/// Puts the alpha reserve of `netuid` back to `alpha`: the price before a [`pump`].
fn unpump(netuid: NetUid, alpha: u64) {
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha));
}

/// The standard short of Alice, with a duration of 7,200 blocks, on a pool whose price
/// rose six times at its open: its proceeds and collateral cannot buy `q` back. The chain
/// tried to close it at block 7,201, the first block of its end window, and could not.
/// Its charge of that charge window ran in the next block and tried the close again, and
/// could not: the short is at block 7,202, overdue, with its next charge in the window
/// that starts at block 9,000. Returns the alpha reserve of the pool before the rise.
fn underwater_at_expiry(netuid: NetUid) -> u64 {
    open_standard(alice(), netuid);
    set_duration(7_200);
    let reserve = pump(netuid, 6);
    run_lending_to(7_201);
    assert!(position(alice(), netuid).is_some_and(|pos| pos.overdue));
    run_lending_to(7_202);
    let pos = position(alice(), netuid).expect("the short is still open");
    assert!(pos.overdue);
    assert_eq!(pos.charge_by, 10_799);
    reserve
}

/// What a short of `q` owes for `blocks` blocks at the rate cap of 200% a year on the pool
/// of `netuid` as it is now.
fn interest_at_cap(netuid: NetUid, q: u64, blocks: u64, remainder: u128) -> u64 {
    let mut sums = DebtSums::default();
    sums.step(spot(netuid), 2_000, 20_000, blocks);
    accrue_at_cap(q, &sums, remainder).owed
}

/// Opens a short of 120 alpha (about 12 TAO) for `who`.
fn open_small(who: U256, netuid: NetUid) {
    ensure_block_began(netuid);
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
        assert_eq!(Lending::ends_from(Side::Short, opened.opened_at), 50_401);
        // Seven days of charges on the way; no expiry before the block.
        System::reset_events();
        run_lending_to(50_400);
        assert!(expiries().is_empty());
        let before = position(alice(), netuid).unwrap();
        let tao_issued = tao_issuance();
        let alpha_issued = alpha_issuance(netuid);
        let author = balance(&U256::from(BLOCK_AUTHOR));
        let interest = flat_interest(&before, netuid, 2_000, 1_800).owed;
        let interest_alpha = interest_buys(netuid, interest);
        // The chain's close: its buy-back pays no swap fee, so it costs less than the
        // holder's own close would.
        let close = chain_close_next_block(alice(), netuid).unwrap();
        let cost = close.cost;
        assert_eq!(close.interest, interest);
        assert!(cost < Lending::buy_cost(netuid, Q, Fee::Normal).unwrap());
        System::reset_events();

        run_lending_to(50_401);

        // The expiry is a full close: the interest since the last charge first, then the
        // buy-back of all of `q`, with no slippage bound, and the refund.
        let refund = before.proceeds + before.collateral - interest - cost;
        assert_eq!(close.refund, refund);
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    tao: interest,
                    alpha_burned: interest_alpha,
                    rate_bps: 2_000,
                },
                Event::ShortExpired {
                    who: alice(),
                    netuid,
                    alpha_bought: Q,
                    tao_spent: cost,
                    refund,
                },
            ]
        );
        assert!(overdue().is_empty());
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(balance(&custody_account), 0);
        assert_eq!(balance(&alice()), START_BALANCE - COLLATERAL + refund);
        // Invariant 6: all of `q` was bought and burned, with the alpha the interest
        // bought. Invariant 7: no TAO left issuance, and no fee went to the block author.
        // The 27 charges on the way burned alpha too.
        assert!(alpha_issued < issued + Q);
        assert_eq!(alpha_issuance(netuid), alpha_issued - Q - interest_alpha);
        assert_eq!(tao_issuance(), tao_issued);
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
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
        assert_eq!(Lending::ends_from(Side::Short, 1), 100_001);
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
        // One open in each set of opening blocks, in an order that is not the order of
        // the account ids.
        for (index, who) in holders.iter().rev().enumerate() {
            System::set_block_number(100 + index as u64 * END_SET_BLOCKS);
            open_small(*who, netuid);
        }
        set_expiry_budget(3);
        run_lending_to(20_000);
        assert_eq!(TotalPositions::<Test>::get(), 10);
        // After a cut, the end window of all ten has ended. They are closed three a block,
        // oldest set of opening blocks first, and the rest carries over.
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
        // The hook has not run for a long time, and root cuts the duration: the end window
        // of every short has ended.
        System::set_block_number(15_000);
        set_duration(7_200);
        assert!(Lending::ends_by(Side::Short, 1) < 15_000);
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

// The expiry of a short whose proceeds and collateral cannot buy all of `q` back. The close
// is all or nothing: nothing is bought, nothing is burned and no part of `q` is written
// off. The short stays open and is overdue.
#[test]
fn an_underwater_expiry_buys_nothing_writes_nothing_off_and_leaves_the_short_open() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_duration(7_200);
        // The price rises six times: proceeds and collateral together cannot buy `q` back.
        pump(netuid, 6);
        run_lending_to(7_200);
        let before = position(alice(), netuid).unwrap();
        assert!(!before.overdue);
        let interest = flat_interest(&before, netuid, 2_000, 1_800).owed;
        let interest_alpha = interest_buys(netuid, interest);
        let funds = before.proceeds + before.collateral - interest;
        // Not even with no swap fee, as the chain's close buys.
        assert!(Lending::buy_cost(netuid, Q, Fee::None).unwrap() > funds);
        assert_eq!(
            chain_close_next_block(alice(), netuid),
            Err(Error::<Test>::CloseInsolvent.into())
        );
        // The rate of the short before its expiry: above the base rate, below the cap.
        let rate = Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        assert!(rate > 2_000 && rate < 20_000);
        let issued = (alpha_issuance(netuid), tao_issuance());
        let holder = balance(&alice());
        let pool = (pool_tao(netuid), pool_alpha(netuid));
        System::reset_events();

        run_lending_to(7_201);

        // The interest of the blocks up to the expiry is charged at the short's own rate.
        // Then the short is overdue. There is no `ShortExpired` and no default.
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    tao: interest,
                    alpha_burned: interest_alpha,
                    rate_bps: rate,
                },
                Event::ShortOverdue {
                    who: alice(),
                    netuid,
                },
            ]
        );
        // The position is as it was, less the interest, and flagged.
        let after = position(alice(), netuid).unwrap();
        assert!(after.overdue);
        assert_eq!(
            (after.q, after.proceeds, after.collateral, after.opened_at),
            (Q, before.proceeds, before.collateral - interest, 1)
        );
        assert_eq!(after.accrual.due, 0);
        assert_eq!(TotalPositions::<Test>::get(), 1);
        // None of `q` was bought back, no alpha is residual, and the holder was paid
        // nothing. The one trade is the interest: its TAO is in the pool, and the alpha it
        // bought is burned. No TAO left issuance.
        assert_eq!(books(netuid), (Q, 0, before.proceeds));
        assert_eq!(alpha_issuance(netuid), issued.0 - interest_alpha);
        assert_eq!(tao_issuance(), issued.1);
        assert_eq!(
            (pool_tao(netuid), pool_alpha(netuid)),
            (pool.0 + interest, pool.1 - interest_alpha)
        );
        assert_eq!(balance(&alice()), holder);
        assert_eq!(balance(&custody(alice(), netuid)), funds);
        // Its end is no longer scheduled; its charge of this charge window is still to
        // come, and there the chain tries the close again.
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(after.charge_by, 8_999);
        assert_eq!(scheduled_charges(), 1);
        // From here its rate is the cap.
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            20_000
        );
        assert_invariants();
    });
}

// An overdue short accrues at the rate cap, whatever its utilisation: 200% a year on its
// debt value, ten times the base rate of 20%.
#[test]
fn an_overdue_short_is_charged_at_the_rate_cap() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        underwater_at_expiry(netuid);
        let before = position(alice(), netuid).unwrap();
        // The blocks from its last charge, at block 7,202, to its next, at block 9,001.
        let at_cap = interest_at_cap(netuid, Q, 1_799, before.accrual.remainder);
        // 200% a year on `q * spot` for 1,799 blocks.
        let by_hand =
            (u128::from(before.notional(spot(netuid))) * 20_000 * 1_799 / RATE_DEN) as u64;
        assert!(at_cap.abs_diff(by_hand) <= 1, "{at_cap} against {by_hand}");
        // The rate rule of a short that is not overdue gives far less on the same state.
        let own_rate = flat_interest(&before, netuid, 2_000, 1_799).owed;
        assert!(at_cap > 8 * own_rate);
        let at_cap_alpha = interest_buys(netuid, at_cap);
        let issued = (tao_issuance(), alpha_issuance(netuid));
        System::reset_events();

        // No charge and no retry before its next charge.
        run_lending_to(9_000);
        assert!(lending_events().is_empty());
        run_lending_to(9_001);

        // The short is charged at the cap. The retry of the close fails again: the short
        // stays open.
        assert_eq!(
            lending_events(),
            vec![Event::InterestCharged {
                who: alice(),
                netuid,
                tao: at_cap,
                alpha_burned: at_cap_alpha,
                rate_bps: 20_000,
            }]
        );
        let after = position(alice(), netuid).unwrap();
        assert!(after.overdue);
        assert_eq!(after.collateral, before.collateral - at_cap);
        assert_eq!(after.charge_by, 12_599);
        assert_eq!(
            (tao_issuance(), alpha_issuance(netuid)),
            (issued.0, issued.1 - at_cap_alpha)
        );
        assert_eq!(books(netuid), (Q, 0, before.proceeds));
        assert_invariants();
    });
}

// The underwater expiry that later closes. The price comes back after the failed expiry.
// The chain does not close the short at once: it tries again at the short's next scheduled
// charge, and there the close goes through, in full.
#[test]
fn an_underwater_expiry_stays_open_at_the_rate_cap_and_closes_at_a_later_retry() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let reserve = underwater_at_expiry(netuid);
        let custody_account = custody(alice(), netuid);
        // The price is back where it was: a full close can be paid from now on.
        unpump(netuid, reserve);
        let before = position(alice(), netuid).unwrap();
        assert!(
            Lending::buy_cost(netuid, Q, Fee::None).unwrap() < before.proceeds + before.collateral
        );
        System::reset_events();

        // The chain retries on the schedule of the short's charges and not in between.
        run_lending_to(9_000);
        assert!(lending_events().is_empty());
        let open = position(alice(), netuid).unwrap();
        assert!(open.overdue);
        assert_eq!(open.charge_by, 10_799);
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            20_000
        );
        let holder = balance(&alice());
        let issued = (tao_issuance(), alpha_issuance(netuid));
        let interest = interest_at_cap(netuid, Q, 1_799, before.accrual.remainder);
        let interest_alpha = interest_buys(netuid, interest);
        // The close the chain makes at the next block: the interest at the cap, and the
        // buy-back with no swap fee.
        let close = chain_close_next_block(alice(), netuid).unwrap();
        assert_eq!(close.interest, interest);
        let cost = close.cost;

        run_lending_to(9_001);

        // The retry is a full close: the interest since the expiry at the rate cap, then
        // the buy-back of all of `q`, and the refund.
        let refund = before.proceeds + before.collateral - interest - cost;
        assert_eq!(close.refund, refund);
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    tao: interest,
                    alpha_burned: interest_alpha,
                    rate_bps: 20_000,
                },
                Event::ShortExpired {
                    who: alice(),
                    netuid,
                    alpha_bought: Q,
                    tao_spent: cost,
                    refund,
                },
            ]
        );
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        // All of `q` was bought and burned, with the alpha the interest bought. Nothing is
        // residual, and no TAO left issuance.
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(alpha_issuance(netuid), issued.1 - Q - interest_alpha);
        assert_eq!(balance(&custody_account), 0);
        assert_eq!(balance(&alice()), holder + refund);
        assert_eq!(tao_issuance(), issued.0);
        assert_invariants();
    });
}

// The underwater expiry that later defaults. The price stays up. Every scheduled charge
// tries the close, fails, and charges the short at the rate cap, until a charge takes the
// last of the collateral with interest still due. The short then defaults as any short
// does: its proceeds buy back what they can, and only then is the rest of `q` residual.
#[test]
fn an_underwater_expiry_stays_open_at_the_rate_cap_and_defaults_by_the_normal_path() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        underwater_at_expiry(netuid);
        // The collateral pays one charge at the cap and half of the next.
        let at_cap = interest_at_cap(netuid, Q, 1_799, 0);
        leave_collateral(alice(), netuid, at_cap + at_cap / 2);
        let before = position(alice(), netuid).unwrap();
        let issued = (alpha_issuance(netuid), tao_issuance());
        System::reset_events();

        // The first charge after the expiry: the close fails, the short pays and goes on.
        run_lending_to(9_001);
        let first = charges();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].1, 20_000);
        assert!(first[0].0.abs_diff(at_cap) <= 1);
        let open = position(alice(), netuid).unwrap();
        assert!(open.overdue && open.collateral > 0);
        assert_eq!(books(netuid), (Q, 0, before.proceeds));
        assert!(expiries().is_empty());
        assert_invariants();

        // The second: the collateral runs out with interest still due.
        let left = open.collateral;
        let buys = interest_buys(netuid, before.proceeds);
        assert!(buys > 0 && buys < Q);
        let holder = balance(&alice());
        let interest_alpha = issued.0 - alpha_issuance(netuid);
        System::reset_events();
        run_lending_to(10_801);

        let events = lending_events();
        assert_eq!(events.len(), 2, "{events:?}");
        let Event::InterestCharged {
            tao,
            alpha_burned,
            rate_bps,
            ..
        } = events[0]
        else {
            panic!("{events:?}");
        };
        assert_eq!((tao, rate_bps), (left, 20_000));
        // The default: all the proceeds are spent in one buy with no fee, and the rest of
        // `q` is residual. Nothing goes back to the holder.
        let Event::ShortDefaulted {
            alpha_bought,
            tao_spent,
            tao_to_pool,
            residual_alpha,
            ..
        } = events[1]
        else {
            panic!("{events:?}");
        };
        assert_eq!((tao_spent, tao_to_pool), (before.proceeds, 0));
        // The buy is the one priced before, moved a little by the interest buy of the
        // same charge.
        assert!(
            alpha_bought.abs_diff(buys) <= buys / 10_000,
            "{alpha_bought}"
        );
        assert!(alpha_bought > 0 && alpha_bought < Q);
        assert_eq!(residual_alpha, Q - alpha_bought);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(books(netuid), (0, residual_alpha, 0));
        assert_eq!(
            alpha_issuance(netuid),
            issued.0 - interest_alpha - alpha_burned - alpha_bought
        );
        assert_eq!(tao_issuance(), issued.1);
        assert_eq!(balance(&alice()), holder);
        assert_invariants();
    });
}

// The retries are at the short's own charges: one in every charge window. The end of this
// short is between two of them.
#[test]
fn the_chain_retries_the_close_at_each_scheduled_charge_of_the_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_duration(8_000);
        let reserve = pump(netuid, 6);
        System::reset_events();
        run_lending_to(8_001);
        // The end, between the charges of blocks 7,201 and 9,001.
        assert_eq!(overdue(), vec![alice()]);
        assert_eq!(position(alice(), netuid).unwrap().charge_by, 10_799);
        // The first retry fails, and so does the second.
        for block in [9_001u64, 10_801] {
            System::reset_events();
            run_lending_to(block - 1);
            assert!(lending_events().is_empty());
            run_lending_to(block);
            assert_eq!(charges().len(), 1);
            assert!(expiries().is_empty());
            assert_eq!(
                position(alice(), netuid).unwrap().charge_by,
                charge_window_end(block) + 1_800
            );
        }
        // The price comes back between two retries. The third closes the short.
        run_lending_to(11_000);
        unpump(netuid, reserve);
        System::reset_events();
        run_lending_to(12_600);
        assert!(expiries().is_empty());
        run_lending_to(12_601);
        let closed = expiries();
        assert_eq!(closed.len(), 1);
        assert_eq!((closed[0].0, closed[0].1), (alice(), Q));
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, 0, 0));
        assert_invariants();
    });
}

#[test]
fn the_holder_can_close_an_overdue_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let reserve = underwater_at_expiry(netuid);
        // Still under water: the holder's close is refused as the chain's was.
        assert_noop!(
            Lending::close_short(RuntimeOrigin::signed(alice()), netuid, u64::MAX),
            Error::<Test>::CloseInsolvent
        );
        unpump(netuid, reserve);
        run_lending_to(7_301);
        let before = position(alice(), netuid).unwrap();
        let interest = interest_at_cap(netuid, Q, 99, before.accrual.remainder);
        let interest_alpha = interest_buys(netuid, interest);
        let quote = Lending::quote_close_short(&alice(), netuid).unwrap();
        assert_eq!(quote.interest, interest);
        let cost = quote.cost;
        // The holder's close pays the swap fee on its buy-back: the chain's would not.
        assert!(cost > chain_close_quote(alice(), netuid).unwrap().cost);
        System::reset_events();
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        // The 99 blocks since its last charge are charged at the cap, and the close is the
        // holder's own.
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    tao: interest,
                    alpha_burned: interest_alpha,
                    rate_bps: 20_000,
                },
                Event::PositionClosed {
                    who: alice(),
                    netuid,
                    alpha: Q,
                    cost,
                    refund: before.proceeds + before.collateral - interest - cost,
                },
            ]
        );
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(scheduled_charges(), 0);
        assert_invariants();
    });
}

#[test]
fn an_overdue_short_stays_overdue_when_the_duration_is_raised() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        underwater_at_expiry(netuid);
        set_duration(100_000);
        System::reset_events();
        run_lending_to(9_001);
        // Its end is not scheduled again, it is still charged at the cap and the
        // chain still tries its close.
        let pos = position(alice(), netuid).unwrap();
        assert!(pos.overdue);
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(charges().len(), 1);
        assert_eq!(charges()[0].1, 20_000);
        assert_invariants();
    });
}

#[test]
fn a_coldkey_swap_moves_an_overdue_short_as_it_is() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let reserve = underwater_at_expiry(netuid);
        let new_key = U256::from(77_001);
        assert!(<Lending as LendingInterface<U256>>::on_coldkey_swap(&alice(), &new_key).is_ok());
        assert!(position(alice(), netuid).is_none());
        let moved = position(new_key, netuid).unwrap();
        assert!(moved.overdue);
        assert_eq!(moved.charge_by, 10_799);
        assert_eq!(scheduled_ends(), 0);
        assert_invariants();
        // The chain retries the close under the new key, and pays the new key.
        unpump(netuid, reserve);
        let held = balance(&new_key);
        System::reset_events();
        run_lending_to(9_001);
        let closed = expiries();
        assert_eq!(closed.len(), 1);
        assert_eq!((closed[0].0, closed[0].1), (new_key, Q));
        assert_eq!(balance(&new_key), held + closed[0].3);
        assert_invariants();
    });
}

#[test]
fn a_dissolution_settles_an_overdue_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        underwater_at_expiry(netuid);
        run_lending_to(7_400);
        let events = dissolve_to_completion(netuid);
        assert!(events.iter().any(|event| matches!(
            event,
            Event::ShortSettledOnDissolution { who, .. } if *who == alice()
        )));
        assert!(position(alice(), netuid).is_none());
        assert!(!has_lending_records(netuid));
        assert_eq!(TotalPositions::<Test>::get(), 0);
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
        let cost = chain_close_next_block(alice(), netuid).unwrap().cost;
        let opened = position(alice(), netuid).unwrap();
        assert!(cost > 2 * opened.proceeds);
        System::reset_events();
        run_lending_to(7_201);
        let expired = expiries();
        assert_eq!(expired.len(), 1);
        assert_eq!((expired[0].1, expired[0].2), (Q, cost));
        assert!(overdue().is_empty());
        assert_invariants();
    });
}

// A pool that cannot sell `q` at any price: the close fails, as it does for a short that
// is under water, and the short becomes overdue. Here the price of the pool is so high that
// the interest up to the end takes all the collateral and more. The end itself does not
// default the short. Its next charge does: here in the next block. No trade can be made
// on this pool: the interest and the proceeds go into the pool, and nothing goes back to
// the holder.
#[test]
fn an_expiry_on_a_pool_that_cannot_trade_leaves_the_short_to_its_scheduled_charge() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_duration(7_200);
        run_lending_to(7_200);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(1_000));
        assert!(Lending::buy_cost(netuid, Q, Fee::None).is_none());
        let before = position(alice(), netuid).unwrap();
        let holder = balance(&alice());
        let pool = pool_tao(netuid);
        System::reset_events();
        run_lending_to(7_201);
        assert_eq!(lending_events().len(), 2);
        run_lending_to(7_202);
        let events = lending_events();
        assert_eq!(events.len(), 3, "{events:?}");
        // The expiry: the interest takes the collateral, and the short is overdue. The
        // interest buys nothing on this pool: its TAO goes into the pool.
        assert!(matches!(
            events[0],
            Event::InterestCharged { tao, alpha_burned: 0, .. } if tao == before.collateral
        ));
        assert_eq!(
            events[1],
            Event::ShortOverdue {
                who: alice(),
                netuid
            }
        );
        // The charge of the next block: no collateral and interest still due.
        // The default buys nothing on this pool: the proceeds go into the pool.
        assert_eq!(
            events[2],
            Event::ShortDefaulted {
                who: alice(),
                netuid,
                alpha_bought: 0,
                tao_spent: 0,
                tao_to_pool: before.proceeds,
                residual_alpha: Q,
            }
        );
        assert!(expiries().is_empty());
        assert_eq!(balance(&alice()), holder);
        assert_eq!(pool_tao(netuid), pool + before.collateral + before.proceeds);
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
        assert_eq!(scheduled_ends(), 1);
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
        assert_eq!(scheduled_ends(), 1);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert_eq!(scheduled_ends(), 0);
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
fn the_schedule_iterates_sets_in_number_order_past_byte_boundaries() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Opening blocks whose sets have numbers whose little-endian bytes would sort the
        // other way round: the sets 255, 256, 511, 65,535, 65,536 and 70,000.
        let sets = [255u64, 256, 511, 65_535, 65_536, 70_000];
        for (index, set) in sets.iter().enumerate() {
            System::set_block_number(set * END_SET_BLOCKS + 7);
            open_small(trader(index as u64), netuid);
        }
        let stored: Vec<u64> = crate::Schedule::<Test>::iter_key_prefix((Lane::ShortEnd,))
            .map(|(set, _, _)| u64::from_be_bytes(set))
            .collect();
        assert_eq!(stored, sets.to_vec());
        set_duration(7_200);
        set_expiry_budget(1);
        // Every window has ended: one end a block, the oldest set first.
        let mut order = Vec::new();
        System::set_block_number(70_000 * END_SET_BLOCKS + 20_000);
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

/// A property test of the ends: random opens over time, random changes of the duration and
/// of the budget, on a chain with ordinary block hashes. Every end is of a short whose end
/// window has started; a block takes never more than the budget, the oldest sets first;
/// every short whose window has ended is taken, up to the budget; and a block that ends
/// under its budget leaves no short behind whose window has ended (invariant 10).
#[test]
fn property_ends_are_in_their_window_ordered_and_bounded() {
    for seed in 1..=10u64 {
        new_test_ext().execute_with(|| {
            OrdinaryHashes::set(true);
            let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
            let netuid = lending_subnet();
            uncap(netuid);
            let mut next_trader = 0u64;
            let mut budget = 16u32;
            let mut burned_alpha = 0u64;
            let issued = alpha_issuance(netuid);
            let mut minted = 0u64;
            let mut ended_in_all = 0usize;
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
                // The shorts whose end window has started at `now`, with their set, and
                // those of them whose window has ended.
                let open: Vec<(u64, U256, bool)> = crate::Positions::<Test>::iter_prefix(netuid)
                    .filter(|(_, pos)| Lending::ends_from(Side::Short, pos.opened_at) <= now)
                    .map(|(who, pos)| {
                        (
                            Lending::end_set(pos.opened_at),
                            who,
                            Lending::ends_by(Side::Short, pos.opened_at) < now,
                        )
                    })
                    .collect();
                let past = open.iter().filter(|(_, _, ended)| *ended).count();
                System::reset_events();
                jump_lending_to(now);
                let expired = expiries();
                assert!(expired.len() <= budget as usize, "seed {seed}");
                assert!(expired.len() >= past.min(budget as usize), "seed {seed}");
                ended_in_all += expired.len();
                // The oldest set first; shorts of one set in the order of their tickets.
                let mut last_set = 0;
                for (who, bought, _, _) in &expired {
                    let (set, _, _) = open
                        .iter()
                        .find(|(_, holder, _)| holder == who)
                        .expect("the end window of the short had started");
                    assert!(last_set <= *set, "seed {seed}");
                    last_set = *set;
                    // Every end is a full close.
                    assert_eq!(*bought, 120 * RAO);
                    burned_alpha += bought;
                }
                // The interest of every charge and of every close buys alpha, which is
                // burned too.
                burned_alpha += lending_events()
                    .iter()
                    .filter_map(|event| match event {
                        Event::InterestCharged { alpha_burned, .. } => Some(*alpha_burned),
                        _ => None,
                    })
                    .sum::<u64>();
                // Invariant 10: under the budget, no short is left whose window ended.
                if expired.len() < budget as usize {
                    assert!(
                        crate::Positions::<Test>::iter_prefix(netuid)
                            .all(|(_, pos)| Lending::ends_by(Side::Short, pos.opened_at) >= now),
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
            assert!(ended_in_all > 0, "seed {seed}: no short ever ended");
        });
    }
}
