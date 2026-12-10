//! Interest: the rate, the accrual per block at the spot price, the charge once in every
//! window, all in the block the draw picks, and the default (spec sections 7 and 8; invariants 6
//! to 9).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_ok, traits::Hooks};
use pallet_subtensor::{SubnetAlphaIn, SubnetAlphaOutEmission, SubtokenEnabled};
use sp_core::U256;
use substrate_fixed::types::U96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::types::ShortKind;
use crate::{
    DebtIndexes, Event, LendingParamsStore, TotalPositions, WeightInfo,
    math::{DebtSums, accrue, rate_bps, value_floor},
    params::LendingParams,
    positions::Fee,
};

/// The `InterestCharged` events deposited since the last reset, as `(who, tao, rate)`.
fn charges() -> Vec<(U256, u64, u32)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::InterestCharged {
                who, tao, rate_bps, ..
            } => Some((who, tao, rate_bps)),
            _ => None,
        })
        .collect()
}

fn set_lending(change: impl FnOnce(&mut LendingParams)) {
    let mut params = LendingParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), params));
}

/// Runs the lending hooks to block `end`, with the spot price of `netuid` multiplied by
/// `factor` for `blocks` blocks from block `from`: the hooks of those blocks read the pumped
/// price, and the hooks before and after read the price as it was.
fn run_with_pump(netuid: NetUid, from: u64, blocks: u64, factor: u64, end: u64) {
    run_lending_to(from - 1);
    let alpha = pool_alpha(netuid);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / factor));
    run_lending_to(from + blocks - 1);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha));
    run_lending_to(end);
}

/// The block of the first charge of the standard short of the tests, opened at block 1:
/// the same block in every run, under the hashes of the tests. It is in the second charge
/// window, the blocks 1,800 to 3,599.
fn first_charge_block() -> u64 {
    let mut at = 0;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        at = short_charge_block(alice(), netuid);
    });
    assert!((1_800..=3_599).contains(&at));
    at
}

/// The interest the standard short pays at its first charge, with the spot price multiplied
/// by 4 for `pumped` blocks from block 301 on, before the charge.
fn first_charge_with_pump(pumped: u64) -> u64 {
    let mut burned = 0;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let at = short_charge_block(alice(), netuid);
        System::reset_events();
        if pumped == 0 {
            run_lending_to(at);
        } else {
            run_with_pump(netuid, 301, pumped, 4, at);
        }
        let charged = charges();
        assert_eq!(charged.len(), 1);
        // The pump is over at the charge: the rate of the charge block is the base rate.
        assert_eq!(charged[0].2, 2_000);
        burned = charged[0].1;
        assert_invariants();
    });
    burned
}

// Interest of a short (decision of 2026-12-07): the TAO is taken from the collateral in
// custody, and from nothing else, and is burned. It leaves total issuance. The pool is
// not touched: no TAO goes into it and no alpha leaves it. The debt of the short is not
// lowered by it.
#[test]
fn interest_is_charged_every_interval_and_burned_as_tao() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        // The short starts from the subnet's sums at its open: it pays from the next block.
        assert_eq!(opened.accrual.seen, DebtSums::default());
        let custody_account = custody(alice(), netuid);
        let held = balance(&custody_account);
        assert_eq!(held, COLLATERAL + opened.proceeds);
        let tao_issued = tao_issuance();
        let subtensor_issued = subtensor_issuance();
        let alpha_issued = alpha_issuance(netuid);
        let pool = (pool_tao(netuid), pool_alpha(netuid));
        let price = spot(netuid);
        let holder = balance(&alice());
        let author = balance(&U256::from(BLOCK_AUTHOR));

        let mut total = 0;
        let mut last = 1;
        for n in 1..=8u64 {
            // One charge in every charge window after the one of the open: the window
            // `n` is the blocks `n * 1,800` to `n * 1,800 + 1,799`.
            let due_at = short_charge_block(alice(), netuid);
            assert_eq!(due_at / 1_800, n, "charge {n}");
            // Nothing before that block.
            System::reset_events();
            run_lending_to(due_at - 1);
            assert!(charges().is_empty(), "charge {n}");
            // Every block since the charge before, on the debt at the spot price, at the
            // base rate. No charge moves the price.
            let step = flat_interest(
                &position(alice(), netuid).unwrap(),
                netuid,
                2_000,
                due_at - last,
            );
            last = due_at;
            assert!(step.owed > 0);
            run_lending_to(due_at);
            total += step.owed;
            assert_eq!(
                lending_events(),
                vec![Event::InterestCharged {
                    who: alice(),
                    netuid,
                    tao: step.owed,
                    rate_bps: 2_000,
                }],
                "charge {n}"
            );

            let pos = position(alice(), netuid).unwrap();
            assert_eq!(pos.collateral, COLLATERAL - total);
            // The position has accrued to the subnet's sums: one term per block so far.
            assert_eq!(pos.accrual.seen, debt_sums(netuid));
            assert_eq!(pos.accrual.remainder, step.remainder);
            assert_eq!(pos.accrual.due, 0);
            // The next charge is in the next window, and it is the position's one entry.
            assert_eq!(pos.charge_by, charge_window_end(due_at) + 1_800);
            assert!(Lending::charge_is_scheduled(
                Side::Short,
                netuid,
                &alice(),
                pos.charge_by
            ));
            assert_eq!(scheduled_charges(), 1);
            // The debt and the proceeds are as they were: `q` is not lowered.
            assert_eq!((pos.q, pos.proceeds), (Q, opened.proceeds));
            assert_eq!(books(netuid), (Q, 0, opened.proceeds));

            // Custody fell by exactly the interest: it came from the collateral alone.
            assert_eq!(balance(&custody_account), held - total);
            // Invariant 7. The interest is burned: it left total issuance, in the
            // balances and in the chain's own count, to the rao.
            assert_eq!(tao_issuance(), tao_issued - total);
            assert_eq!(subtensor_issuance(), subtensor_issued - total);
            // The pool is not touched: its TAO, its alpha and its price are as they were,
            // and no alpha was minted or burned.
            assert_eq!((pool_tao(netuid), pool_alpha(netuid)), pool);
            assert_eq!(spot(netuid), price);
            assert_eq!(alpha_issuance(netuid), alpha_issued);
            // No account was credited: not the holder, and not the block author.
            assert_eq!(balance(&alice()), holder);
            assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
            assert_invariants();
        }
        // The eight charges are every block since the open, once: 20% a year on the debt
        // of about 100 TAO, at a price that did not move.
        let debt = value_floor(Q, Lending::spot_price(netuid));
        let blocks = u128::from(last - 1);
        let all = u128::from(debt) * 2_000 * blocks / (10_000 * 2_628_000);
        assert!(u128::from(total).abs_diff(all) <= 8, "{total} {all}");
    });
}

// The interest of a short is no trade, so it does not depend on the pool: on a pool that
// cannot trade at all the interest is burned all the same, and the pool is as it was.
#[test]
fn interest_on_a_pool_that_cannot_trade_is_burned_all_the_same() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let at = short_charge_block(alice(), netuid);
        run_lending_to(at - 1);
        let before = position(alice(), netuid).unwrap();
        let interest = flat_interest(&before, netuid, 2_000, at - 1).owed;
        // Step the index of the block of the charge on the pool as it is, then starve the
        // pool: the charge of that block finds a pool that holds less alpha than the
        // swap's minimum reserve, so no buy can execute.
        begin_block(at);
        Lending::step_debt_indexes(at);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(1_000));
        assert!(SubtensorModule::lending_sim_buy(netuid, interest.into(), true).is_none());
        let issued = (tao_issuance(), alpha_issuance(netuid));
        let pool = (pool_tao(netuid), pool_alpha(netuid));
        let held = balance(&custody(alice(), netuid));
        System::reset_events();
        let collected = Lending::collect_due(at);
        assert_eq!((collected.charges, collected.defaults), (1, 0));
        let events = lending_events();
        assert_eq!(events.len(), 1);
        let Event::InterestCharged { tao, .. } = events[0] else {
            panic!("{events:?}");
        };
        assert_eq!(tao, interest);
        // The interest left the collateral and total issuance. The pool is as it was.
        let after = position(alice(), netuid).unwrap();
        assert_eq!(after.collateral, before.collateral - interest);
        assert_eq!(after.accrual.due, 0);
        assert_eq!(balance(&custody(alice(), netuid)), held - interest);
        assert_eq!((pool_tao(netuid), pool_alpha(netuid)), pool);
        assert_eq!(
            (tao_issuance(), alpha_issuance(netuid)),
            (issued.0 - interest, issued.1)
        );
        // Nothing is carried: the next charge is the blocks after this one alone.
        assert_eq!(after.charge_by, charge_window_end(at) + 1_800);
        assert_eq!(after.accrual.seen, debt_sums(netuid));
        assert_invariants();
    });
}

// Every position is charged exactly once in every charge window after the one it was
// opened in, whatever its opening block, at a block of its own.
#[test]
fn every_position_is_charged_once_in_every_window() {
    new_test_ext().execute_with(|| {
        // Three concurrent Q=1000 lift shorts exceed the 1% L+P cap; mint so L=0 and the
        // charge-window scenario fits.
        minted_shorts();
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(500);
        open_standard(bob(), netuid);
        run_lending_to(1_200);
        open_standard(carol(), netuid);
        System::reset_events();
        // All three were opened in the first window, the blocks 0 to 1,799. No charge is
        // in that window.
        run_lending_to(1_799);
        assert!(charges().is_empty());
        for window in 1..=5u64 {
            // The blocks the helper of the tests gives: the block of each coin.
            let mut expected: Vec<(u64, U256)> = [alice(), bob(), carol()]
                .into_iter()
                .map(|who| (short_charge_block(who, netuid), who))
                .collect();
            expected.sort();
            let mut seen = Vec::new();
            for block in window * 1_800..(window + 1) * 1_800 {
                run_lending_to(block);
                for (who, _, _) in charges() {
                    seen.push((block, who));
                }
                System::reset_events();
            }
            // Each of the three once, in this window.
            seen.sort();
            assert_eq!(seen, expected, "window {window}");
            assert_eq!(seen.len(), 3, "window {window}");
        }
        assert_invariants();
    });
}

#[test]
fn a_late_charge_is_one_charge_and_the_next_is_in_the_next_window() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        assert_eq!(opened.charge_by, 3_599);
        let late = flat_interest(&opened, netuid, 2_000, 3_999).owed;
        // The hook does not run until block 4,000: the window of the charge has ended.
        System::reset_events();
        jump_lending_to(4_000);
        // One charge, for all 3,999 blocks, and the next is in the window after the one
        // of block 4,000: the blocks 5,400 to 7,199.
        assert_eq!(charges(), vec![(alice(), late, 2_000)]);
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.charge_by, 7_199);
        assert_eq!(pos.accrual.seen, debt_sums(netuid));
        assert_eq!(DebtIndexes::<Test>::get(netuid).unwrap().at, 4_000);
        System::reset_events();
        let at = short_charge_block(alice(), netuid);
        assert!((5_400..=7_199).contains(&at));
        run_lending_to(at - 1);
        assert!(charges().is_empty());
        // The blocks since the late charge, at the price its buy left.
        let second = flat_interest(&pos, netuid, 2_000, at - 4_000).owed;
        run_lending_to(at);
        assert_eq!(charges(), vec![(alice(), second, 2_000)]);
        assert_eq!(position(alice(), netuid).unwrap().charge_by, 8_999);
        assert_invariants();
    });
}

#[test]
fn an_interval_change_applies_from_each_position_s_next_charge() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(100);
        // The cadence is not a rate term: the change is live at once.
        set_lending(|params| params.charge_interval_blocks = 700);
        // The charge already scheduled keeps the last block of its window. It is in play
        // from the first block of the new window that holds that block: 3,500.
        assert_eq!(position(alice(), netuid).unwrap().charge_by, 3_599);
        let at = short_charge_block(alice(), netuid);
        assert!((3_500..=3_599).contains(&at), "{at}");
        System::reset_events();
        run_lending_to(at - 1);
        assert!(charges().is_empty());
        run_lending_to(at);
        assert_eq!(charges().len(), 1);
        // From there the windows are 700 blocks: the next charge is in the window after
        // the one of this charge, the blocks 4,200 to 4,899.
        assert_eq!(position(alice(), netuid).unwrap().charge_by, 4_899);
        let next = short_charge_block(alice(), netuid);
        assert!((4_200..=4_899).contains(&next), "{next}");
        run_lending_to(next);
        assert_eq!(position(alice(), netuid).unwrap().charge_by, 5_599);
        // A short opened now starts on the new interval.
        open_standard(bob(), netuid);
        assert_eq!(
            position(bob(), netuid).unwrap().charge_by,
            charge_window_end(next) + 700
        );
        assert_invariants();
    });
}

// There is no per-block budget: every charge that fires in a block runs in that block.
#[test]
fn every_charge_that_fires_runs_in_its_block() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let holders: Vec<U256> = (0..10).map(trader).collect();
        for who in &holders {
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(*who),
                netuid,
                120 * RAO,
                48 * RAO,
                0
            ));
        }
        let opened = position(holders[0], netuid).unwrap();
        assert_eq!(opened.charge_by, 3_599);
        // The hook first runs at the last block of the window: all ten fire there and all
        // ten are charged there.
        System::reset_events();
        jump_lending_to(3_599);
        let now = charges();
        assert_eq!(now.len(), 10);
        let mut charged = Vec::new();
        for (who, paid, _) in now {
            // The buys of the charges before it moved the price of the block by a hair.
            let flat = flat_interest(&opened, netuid, 2_000, 3_598).owed;
            assert!(paid.abs_diff(flat) <= 8, "{paid} against {flat}");
            assert!(!charged.contains(&who));
            charged.push(who);
            assert_eq!(position(who, netuid).unwrap().charge_by, 3_599 + 1_800);
        }
        assert_eq!(scheduled_in(Lane::Charge, 3_599), 0);
        assert_eq!(scheduled_charges(), 10);
        assert_invariants();
    });
}

// A hook that did not run for a long time charges each position once, for all the blocks
// it missed, however many windows have gone by.
#[test]
fn a_hook_that_did_not_run_for_long_charges_each_position_once() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(3_000);
        open_standard(bob(), netuid);
        // Alice was charged once, in the second window. Both have their next charge in
        // the window that ends at 5,399.
        assert_eq!(position(alice(), netuid).unwrap().charge_by, 5_399);
        assert_eq!(position(bob(), netuid).unwrap().charge_by, 5_399);
        // The hook does not run until block 10,000.
        System::reset_events();
        jump_lending_to(10_000);
        let mut charged: Vec<U256> = charges().into_iter().map(|(who, _, _)| who).collect();
        charged.sort();
        assert_eq!(charged, vec![alice(), bob()]);
        for who in [alice(), bob()] {
            assert_eq!(position(who, netuid).unwrap().charge_by, 12_599);
        }
        // Nothing more until the next window.
        System::reset_events();
        run_lending_to(10_799);
        assert!(charges().is_empty());
        assert_invariants();
    });
}

#[test]
fn the_rate_is_linear_in_u_above_one_and_stops_at_the_cap() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        let held = u128::from(pos.collateral + pos.proceeds);
        // The regimes by hand, on the fresh position: covered, covered, 2x and the cap.
        let at = |price: f64| {
            set_spot(netuid, price);
            Lending::position_view(&alice(), netuid).unwrap().rate_bps
        };
        assert_eq!(at(0.1), 2_000);
        assert_eq!(at(0.4), 2_000);
        // u is a little over 2: the debt is 1,000 TAO against a little under 500 held.
        assert_eq!(
            at(1.0),
            rate_bps(
                2_000,
                20_000,
                u128::from(value_floor(Q, spot(netuid))),
                held
            )
        );
        assert!((4_000..4_010).contains(&at(1.0)));
        assert_eq!(at(40.0), 20_000);
        // The spot price of all the blocks from one charge to the next.
        let mut last = 1;
        for price in [0.1, 0.6, 1.0, 3.0, 40.0] {
            set_spot(netuid, price);
            let block = short_charge_block(alice(), netuid);
            let blocks = block - last;
            last = block;
            let before = position(alice(), netuid).unwrap();
            let debt = value_floor(Q, spot(netuid));
            let rate = rate_bps(
                2_000,
                20_000,
                u128::from(debt),
                u128::from(before.collateral + before.proceeds),
            );
            // The price does not move between the two charges, so the short is in one
            // branch of the rate for all the blocks: the charge is those blocks at that
            // rate.
            let burned = flat_interest(&before, netuid, 2_000, blocks).owed;
            let by_rate =
                u128::from(debt) * u128::from(rate) * u128::from(blocks) / (10_000 * 2_628_000);
            // The rate of the event is whole bps, rounded down.
            assert!(
                u128::from(burned).abs_diff(by_rate) <= by_rate / 2_000 + 2,
                "price {price}: {burned} / {by_rate}"
            );
            System::reset_events();
            run_lending_to(block);
            assert_eq!(charges(), vec![(alice(), burned, rate)], "price {price}");
            // Invariant 9.
            assert!((2_000..=20_000).contains(&rate));
        }
        assert_invariants();
    });
}

#[test]
fn at_the_cap_a_year_of_interest_is_twice_the_debt() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        // The debt at the spot price is far above the holdings: the rate is the cap, 200%.
        set_spot(netuid, 50.0);
        let debt = value_floor(Q, spot(netuid));
        assert!(debt.abs_diff(50_000 * RAO) < RAO);
        let before = position(alice(), netuid).unwrap();
        let at = short_charge_block(alice(), netuid);
        let blocks = at - 1;
        let at_the_cap = flat_interest(&before, netuid, 2_000, blocks).owed;
        System::reset_events();
        run_lending_to(at);
        let (_, burned, rate) = charges()[0];
        assert_eq!(rate, 20_000);
        // 200% a year on 50,000 TAO for the blocks since the open, of 2,628,000 in a
        // year: about 68.5 TAO for every 1,800 blocks.
        assert_eq!(burned, at_the_cap);
        let by_hand = u128::from(debt) * 20_000 * u128::from(blocks) / (10_000 * 2_628_000);
        assert!(
            u128::from(burned).abs_diff(by_hand) <= 2,
            "{burned} {by_hand}"
        );
        let per_interval = u128::from(burned) * 1_800 / u128::from(blocks);
        assert!(per_interval.abs_diff(68_493_150_684) < u128::from(RAO / 100));
        // No price raises it further.
        set_spot(netuid, 5_000.0);
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            20_000
        );
        assert_invariants();
    });
}

// A pump before a charge is charged for the blocks it lasts, and no more. The standard
// short stays covered at four times the price, so every block is at the base rate and the
// interest follows the debt value block by block.
#[test]
fn a_one_block_pump_adds_one_block_of_the_pumped_debt() {
    // The blocks the first charge covers: from the open at block 1 to the charge.
    let blocks = first_charge_block() - 1;
    let flat = first_charge_with_pump(0);
    let one_block = first_charge_with_pump(1);
    // A pump of all those blocks would add three times their interest. One block of it
    // adds one part in `blocks` of that.
    let pumped_all = 3 * flat;
    let added = one_block - flat;
    assert!(
        added.abs_diff(pumped_all / blocks) <= 2,
        "{added} against {}",
        pumped_all / blocks
    );
    // That is three parts in `blocks` of the interest of the charge.
    assert!(added * (blocks / 3 - 100) < flat && added * (blocks / 3 + 100) > flat);
}

#[test]
fn a_pump_of_hours_raises_the_interest_in_proportion_to_its_length() {
    let all = first_charge_block() - 1;
    let flat = first_charge_with_pump(0);
    // 2 hours, 4 hours and all the blocks of the charge at four times the price.
    for blocks in [600, 1_200, all] {
        let added = first_charge_with_pump_of(blocks) - flat;
        let expected = 3 * flat * blocks / all;
        assert!(
            added.abs_diff(expected) <= blocks + 2,
            "{blocks} blocks: {added} against {expected}"
        );
    }
    // Twice as long is twice as much.
    let two = first_charge_with_pump_of(600) - flat;
    let four = first_charge_with_pump_of(1_200) - flat;
    assert!(four.abs_diff(2 * two) <= 4);
}

/// [`first_charge_with_pump`] for a pump that may run to the charge block itself.
fn first_charge_with_pump_of(pumped: u64) -> u64 {
    if pumped < 1_500 {
        return first_charge_with_pump(pumped);
    }
    let mut burned = 0;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let at = short_charge_block(alice(), netuid);
        // The pump runs from the block after the open to the charge block at the most.
        assert!(pumped < at);
        System::reset_events();
        run_with_pump(netuid, 2, pumped, 4, at);
        burned = charges()[0].1;
        assert_invariants();
    });
    burned
}

// The charge reads the sums of its blocks, not the price at the charge: a pump that ends
// one block before the charge costs the short the pumped blocks, and a pump that starts at
// the charge block costs it that one block.
#[test]
fn the_price_at_the_charge_block_counts_for_that_block_alone() {
    let blocks = first_charge_block() - 1;
    let flat = first_charge_with_pump(0);
    let mut burned = 0;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let at = short_charge_block(alice(), netuid);
        System::reset_events();
        // The pump covers the charge block and nothing before it.
        run_with_pump(netuid, at, 1, 4, at);
        burned = charges()[0].1;
    });
    assert!((burned - flat).abs_diff(3 * flat / blocks) <= 2);
}

// A short that the pump stretches (its debt worth more than its holdings) pays `base * u`
// on the pumped blocks: more than in proportion to the price.
#[test]
fn a_pump_that_stretches_a_thin_short_raises_its_rate_for_the_pumped_blocks() {
    let charge = |pumped: bool| {
        let mut burned = 0;
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet();
            // Holdings just above the debt: u is a little under 1.
            open_thin(alice(), netuid, 50 * RAO);
            let at = short_charge_block(alice(), netuid);
            System::reset_events();
            if pumped {
                // A third of the blocks the charge covers.
                run_with_pump(netuid, 301, (at - 1) / 3, 4, at);
            } else {
                run_lending_to(at);
            }
            burned = charges()[0].1;
            assert_invariants();
        });
        burned
    };
    let flat = charge(false);
    let pumped = charge(true);
    // A covered short pays twice the flat interest for this pump: a third of its blocks
    // at four times the debt. This short also pays a higher rate on the pumped blocks (u is
    // about 2.7 of the 150 TAO held), so it pays about four times the flat interest. Block
    // by block it would be 4.2 times: the blocks are charged on their average u.
    assert!(
        pumped > 3 * flat && pumped < 43 * flat / 10,
        "{pumped} / {flat}"
    );
}

// The staker yield lending reads is twice the subnet's root proportion, and the short base
// rate is `min(max(apr, y), cap)`. The stored margin is retained but ignored.
#[test]
fn the_base_rate_follows_twice_the_root_proportion_without_a_margin() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let base = |netuid| Lending::market_view(netuid).unwrap().base_rate_bps;
        let y = |netuid| SubtensorModule::lending_staker_yield_bps(netuid);
        // No TAO on the root subnet: the root proportion is zero, the yield is zero and
        // the base is the APR.
        assert_eq!(
            SubtensorModule::root_proportion(netuid),
            U96F32::from_num(0)
        );
        assert_eq!(y(netuid), 0);
        assert_eq!(base(netuid), 2_000);

        // A root proportion of about 12.83%: the yield and base are 25.66%.
        set_root_proportion(netuid, 0.1283);
        let r = SubtensorModule::root_proportion(netuid).to_num::<f64>();
        assert!((r - 0.1283).abs() < 1e-6, "{r}");
        let yield_bps = y(netuid);
        assert_eq!(yield_bps, 2_566);
        assert_eq!(yield_bps, (2.0 * r * 10_000.0).round() as u32);
        assert_eq!(base(netuid), 2_566);
        assert_eq!(
            Lending::market_view(netuid).unwrap().staker_yield_bps,
            2_566
        );

        // The charge reads it, and the compatibility margin does not change it.
        System::reset_events();
        run_lending_to(short_charge_block(alice(), netuid));
        assert_eq!(charges()[0].2, 2_566);
        set_lending(|params| params.yield_margin_bps = 0);
        assert_eq!(base(netuid), 2_566);
        set_lending(|params| params.yield_margin_bps = 500);

        // A root proportion of 96%: the yield and base are 192%.
        set_root_proportion(netuid, 0.96);
        assert_eq!(y(netuid), 19_200);
        assert_eq!(base(netuid), 19_200);
        // Close to one the base stops at the cap.
        set_root_proportion(netuid, 0.999);
        assert_eq!(y(netuid), 19_980);
        assert_eq!(base(netuid), 19_980);

        // The yield reads the root proportion and nothing else: not the emission set, not
        // the alpha outside the pool and not the last block's emission.
        set_root_proportion(netuid, 0.1283);
        SubtokenEnabled::<Test>::insert(netuid, false);
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(1_000 * RAO));
        assert_eq!(y(netuid), 2_566);
        assert_eq!(base(netuid), 2_566);
        assert_invariants();
    });
}

/// Open after start_call with the other emission flags off, then run a lifecycle outcome.
/// A separate helper removes FirstEmissionBlockNumber to test flips after an open.
fn with_emission_flags_off(run: impl FnOnce(NetUid)) {
    with_emission_flags_off_as(ShortKind::Lift, run);
}

/// [`with_emission_flags_off`] with a short of `kind`.
fn with_emission_flags_off_as(kind: ShortKind, run: impl FnOnce(NetUid)) {
    new_test_ext().execute_with(|| {
        crate::ShortFunding::<Test>::put(kind);
        let netuid = lending_subnet();
        SubtokenEnabled::<Test>::insert(netuid, false);
        pallet_subtensor::NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        open_standard(alice(), netuid);
        run(netuid);
    });
}

#[test]
fn a_short_opens_charges_and_closes_with_emission_flags_off() {
    with_emission_flags_off(|netuid| {
        let before = position(alice(), netuid).unwrap().collateral;
        run_lending_to(short_charge_block(alice(), netuid));
        let charged = position(alice(), netuid).unwrap();
        assert!(charged.collateral < before);
        let Event::InterestCharged { tao, .. } = last_event() else {
            panic!("the short was charged");
        };
        assert_eq!(tao, before - charged.collateral);
        let expected_refund = charged.proceeds + charged.collateral
            - Lending::buy_cost(netuid, Q, Fee::Normal).unwrap();
        let held = balance(&alice());
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        let Event::PositionClosed { refund, .. } = last_event() else {
            panic!("the short closed");
        };
        assert_eq!(balance(&alice()), held + refund);
        assert!(refund <= expected_refund);
        assert!(
            expected_refund - refund < 100_000,
            "refund {refund}, quoted refund {expected_refund}"
        );
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn flipping_emission_flags_after_open_does_not_stop_a_charge_or_close() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        SubtokenEnabled::<Test>::insert(netuid, false);
        pallet_subtensor::NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        run_lending_to(short_charge_block(alice(), netuid));
        assert_eq!(charges().len(), 1);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert!(position(alice(), netuid).is_none());
        assert_invariants();
    });
}

#[test]
fn a_short_expires_with_emission_flags_off() {
    with_emission_flags_off(|netuid| {
        run_lending_to(50_401);
        assert!(position(alice(), netuid).is_none());
        assert!(lending_events().iter().any(|event| matches!(
            event,
            Event::ShortExpired { who, .. } if *who == alice()
        )));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn a_short_defaults_with_emission_flags_off() {
    // A minted short: its default burns the alpha it buys back.
    with_emission_flags_off_as(ShortKind::Mint, |netuid| {
        let issuance = alpha_issuance(netuid);
        let opened = position(alice(), netuid).unwrap();
        let first_at = short_charge_block(alice(), netuid);
        let first = flat_interest(&opened, netuid, 2_000, first_at - 1);
        leave_collateral(alice(), netuid, first.owed + 1);
        run_lending_to(first_at);
        run_lending_to(short_charge_block(alice(), netuid));
        assert!(alpha_issuance(netuid) < issuance);
        assert!(position(alice(), netuid).is_none());
        assert!(lending_events().iter().any(|event| matches!(
            event,
            Event::ShortDefaulted { who, .. } if *who == alice()
        )));
        assert_invariants();
    });
}

#[test]
fn a_short_settles_on_dissolution_with_emission_flags_off() {
    with_emission_flags_off(|netuid| {
        // No average was stepped yet, so settlement falls back to the live pool spot.
        let expected_price = spot(netuid);
        let events = dissolve_to_completion(netuid);
        assert!(events.iter().any(|event| matches!(
            event,
            Event::ShortSettledOnDissolution { who, price, .. }
                if *who == alice() && *price == expected_price
        )));
        assert!(!has_lending_records(netuid));
        assert_invariants();
    });
}

// A default refunds nothing (decision of 2026-12-04). When the proceeds buy back all of
// `q` with TAO to spare, that TAO goes into the pool: it is counted in the pool's TAO, and
// the holder's balance does not move.
#[test]
fn a_default_that_buys_back_all_of_q_puts_the_spare_proceeds_into_the_pool() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO / 50);
        let custody_account = custody(alice(), netuid);
        // The price falls by half: the short is in the green.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) * 2));
        // The collateral pays the first charge at that price and one rao of the next.
        let first_at = short_charge_block(alice(), netuid);
        let first = flat_interest(
            &position(alice(), netuid).unwrap(),
            netuid,
            2_000,
            first_at - 1,
        );
        leave_collateral(alice(), netuid, first.owed + 1);
        let opened = position(alice(), netuid).unwrap();
        let holder = balance(&alice());

        // The first charge leaves collateral: no default.
        run_lending_to(first_at);
        assert_eq!(
            position(alice(), netuid).unwrap().collateral,
            opened.collateral - first.owed
        );
        // The second takes the rest and leaves interest due: the short defaults. The
        // buy-back of a default pays no swap fee: it costs less than a holder's close.
        let cost = Lending::buy_cost(netuid, Q, Fee::None).unwrap();
        assert!(cost < Lending::buy_cost(netuid, Q, Fee::Normal).unwrap());
        assert!(cost < opened.proceeds);
        let issued = (alpha_issuance(netuid), tao_issuance());
        let pool = pool_tao(netuid);
        let author = balance(&U256::from(BLOCK_AUTHOR));
        System::reset_events();
        run_lending_to(short_charge_block(alice(), netuid));

        let last = opened.collateral - first.owed;
        let events = lending_events();
        assert_eq!(events.len(), 2, "{events:?}");
        let Event::InterestCharged { tao, .. } = events[0] else {
            panic!("{events:?}");
        };
        assert_eq!(tao, last);
        // The proceeds bought all of `q`, to the rao, and nothing is residual. The cost is
        // the one priced before: the interest of the same block did not move the pool.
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
        assert_eq!((alpha_bought, residual_alpha), (Q, 0));
        let priced = crate::math::buy_back_with_margin(cost).unwrap();
        assert_eq!(tao_spent, priced);
        // The proceeds the buy-back did not spend went into the pool, to the rao.
        assert!(tao_to_pool > 0);
        assert_eq!(tao_to_pool, opened.proceeds - tao_spent);
        // The position is gone with its schedule and its expiry entry.
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        // The holder got nothing, although all of `q` was bought with TAO to spare. The
        // unpaid interest is forgiven.
        assert_eq!(balance(&alice()), holder);
        assert_eq!(balance(&custody_account), 0);
        // Invariant 6: the alpha bought is burned, and no other alpha.
        // Invariant 7: the interest is burned, and no other TAO. The pool gained the
        // buy-back's TAO and the spare proceeds: all the proceeds. No fee went to the
        // block author.
        assert_eq!(alpha_issuance(netuid), issued.0 - Q);
        assert_eq!(tao_issuance(), issued.1 - last);
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
        assert_eq!(pool_tao(netuid), pool + tao_spent + tao_to_pool);
        assert_eq!(pool_tao(netuid), pool + opened.proceeds);
        assert_invariants();
    });
}

#[test]
fn an_underwater_default_burns_what_the_proceeds_buy_and_leaves_the_rest_residual() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO / 50);
        let opened = position(alice(), netuid).unwrap();
        // The price rises six times: the proceeds cannot buy the alpha back.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) / 6));
        let issued = alpha_issuance(netuid);
        assert!(Lending::buy_cost(netuid, Q, Fee::None).unwrap() > opened.proceeds);
        let buys = SubtensorModule::lending_sim_buy(netuid, opened.proceeds.into(), true)
            .unwrap()
            .to_u64();
        assert!(buys > 0 && buys < Q);
        let holder = balance(&alice());
        let pool = pool_tao(netuid);
        let tao_issued = tao_issuance();
        let author = balance(&U256::from(BLOCK_AUTHOR));
        System::reset_events();
        // The debt is worth six times the holdings: the first charge takes the collateral
        // and leaves interest due.
        run_lending_to(short_charge_block(alice(), netuid));

        let Event::ShortDefaulted {
            alpha_bought,
            tao_spent,
            tao_to_pool,
            residual_alpha,
            ..
        } = last_event()
        else {
            panic!("{:?}", last_event());
        };
        // All the proceeds were spent in the one buy, and the rest of `q` is residual. The
        // buy is the one priced before: the interest of the same block did not move the
        // pool.
        assert_eq!((tao_spent, tao_to_pool), (opened.proceeds, 0));
        assert_eq!(alpha_bought, buys);
        assert!(alpha_bought < Q);
        assert_eq!(residual_alpha, Q - alpha_bought);
        assert!(position(alice(), netuid).is_none());
        // The residual moved from the outstanding book to the residual book.
        assert_eq!(books(netuid), (0, Q - alpha_bought, 0));
        // Invariant 6: issuance fell by the alpha bought alone; the residual is never burned.
        assert_eq!(alpha_issuance(netuid), issued - alpha_bought);
        // The holder gets nothing back.
        assert_eq!(balance(&alice()), holder);
        // The pool gained all the proceeds, and nothing else: the collateral was burned
        // as interest. A trade the chain makes pays no fee: the block author got nothing.
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
        assert_eq!(pool_tao(netuid), pool + opened.proceeds);
        assert_eq!(tao_issuance(), tao_issued - opened.collateral);
        assert_invariants();
        // The residual stays through later opens and closes on the subnet.
        thin_cover();
        open_min(bob(), netuid, 200 * RAO);
        let before_bob = alpha_issuance(netuid);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            u64::MAX
        ));
        assert_eq!(books(netuid), (0, Q - alpha_bought, 0));
        assert_eq!(alpha_issuance(netuid), before_bob - 200 * RAO);
    });
}

#[test]
fn collateral_that_exactly_pays_a_charge_does_not_default_until_the_next() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO);
        let first_at = short_charge_block(alice(), netuid);
        let one_charge = flat_interest(
            &position(alice(), netuid).unwrap(),
            netuid,
            2_000,
            first_at - 1,
        );
        leave_collateral(alice(), netuid, one_charge.owed);
        System::reset_events();
        run_lending_to(first_at);
        // The collateral is gone and nothing is due: the short stays open (invariant 8).
        let pos = position(alice(), netuid).unwrap();
        assert_eq!((pos.collateral, pos.accrual.due), (0, 0));
        assert!(
            !lending_events()
                .iter()
                .any(|event| matches!(event, Event::ShortDefaulted { .. }))
        );
        assert_invariants();
        // The next charge finds no collateral and interest due.
        System::reset_events();
        run_lending_to(short_charge_block(alice(), netuid));
        assert!(matches!(last_event(), Event::ShortDefaulted { .. }));
        // Nothing was burned: no `InterestCharged` for a charge of zero.
        assert!(charges().is_empty());
        assert!(position(alice(), netuid).is_none());
        assert_invariants();
    });
}

// Interest the collateral could not cover is forgiven at a close: the close charges what
// the collateral holds, and the buy-back is paid from the proceeds alone.
#[test]
fn a_close_with_interest_above_the_collateral_pays_what_the_collateral_holds() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Less collateral than 1,700 blocks of interest, also at half the price.
        open_thin(alice(), netuid, RAO / 500);
        let opened = position(alice(), netuid).unwrap();
        System::set_block_number(1_701);
        let holder = balance(&alice());
        let cost = Lending::buy_cost(netuid, Q, Fee::Normal).unwrap();
        // A close charges `min(due, C)` and does not default the short: only a scheduled
        // charge does. The buy-back needs a little more than the proceeds hold, so the close
        // is insolvent...
        assert!(cost > opened.proceeds);
        assert_eq!(
            Lending::quote_close_short(&alice(), netuid),
            Err(crate::Error::<Test>::CloseInsolvent.into())
        );
        // ...until the price has fallen enough for the proceeds to pay it.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) * 2));
        let quote = Lending::quote_close_short(&alice(), netuid).unwrap();
        assert_eq!(quote.interest, opened.collateral);
        assert_eq!(quote.refund, opened.proceeds - quote.cost);
        System::reset_events();
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert_eq!(charges(), vec![(alice(), opened.collateral, 2_000)]);
        // Interest beyond the collateral is forgiven: it is not taken from the proceeds
        // and not from the holder's free balance.
        assert_eq!(balance(&alice()), holder + opened.proceeds - quote.cost);
        assert!(position(alice(), netuid).is_none());
        assert_invariants();
    });
}

// A default whose buy-back the pool does not take (decision of 2026-12-03): the locked TAO
// goes into the pool, all of `q` is residual, and nothing is refunded to the holder.
#[test]
fn a_default_whose_pool_cannot_trade_sends_the_proceeds_into_the_pool_and_refunds_nothing() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO / 50);
        let opened = position(alice(), netuid).unwrap();
        let custody_account = custody(alice(), netuid);
        let holder = balance(&alice());
        // The pool holds less alpha than the swap's minimum reserve: no buy can execute.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(1_000));
        let issued = (alpha_issuance(netuid), tao_issuance());
        let pool = pool_tao(netuid);
        assert_eq!(Lending::buy_cost(netuid, Q, Fee::None), None);
        System::reset_events();
        run_lending_to(short_charge_block(alice(), netuid));
        let defaulted = lending_events()
            .into_iter()
            .find(|event| matches!(event, Event::ShortDefaulted { .. }))
            .expect("the short defaulted");
        // The charge did not stall: the short is gone and all of `q` is residual. The TAO
        // the buy-back could not spend is in the pool, and not with the holder.
        assert_eq!(
            defaulted,
            Event::ShortDefaulted {
                who: alice(),
                netuid,
                alpha_bought: 0,
                tao_spent: 0,
                tao_to_pool: opened.proceeds,
                residual_alpha: Q,
            }
        );
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, Q, 0));
        assert_eq!(balance(&alice()), holder);
        assert_eq!(balance(&custody_account), 0);
        // The pool has the proceeds. The collateral was burned as the interest of the
        // same charge, which needs no trade.
        assert_eq!(pool_tao(netuid), pool + opened.proceeds);
        // Nothing was bought, so no alpha was burned; the TAO burned is the interest.
        assert_eq!(
            (alpha_issuance(netuid), tao_issuance()),
            (issued.0, issued.1 - opened.collateral)
        );
        assert_invariants();
    });
}

#[test]
fn a_charge_of_a_dissolving_subnet_is_dropped() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let other = another_subnet(1);
        open_standard(bob(), other);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        // To the last block of the window of both charges.
        run_lending_to(3_599);
        // Bob's short on the live subnet is charged; Alice's is left to the dissolution.
        assert_eq!(charges().len(), 1);
        assert_eq!(charges()[0].0, bob());
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, COLLATERAL);
        assert_eq!(pos.accrual.seen, DebtSums::default());
        // Its interest still accrues on the subnet's index, for the settlement to charge.
        assert_eq!(DebtIndexes::<Test>::get(netuid).unwrap().at, 3_599);
        assert_eq!(scheduled_charges(), 1);
        assert_invariants();
    });
}

#[test]
fn the_hook_reports_the_weight_of_the_work_it_ran() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // The idle hook, and the record of the one subnet's pool at the start of the block.
        let idle =
            <() as WeightInfo>::on_initialize_idle().saturating_add(Lending::block_start_weight(1));
        // The walks of the schedule read a few keys in every block: at least the
        // first window of each of the three lanes. A lane reads at most one key for
        // each window it visits and one past them, two to start each arc, and one for
        // each entry: here one window of at most five entries in each lane.
        let walks = |weight: frame_support::weights::Weight,
                     work: frame_support::weights::Weight| {
            let least = work.saturating_add(Lending::schedule_reads_weight(3));
            let most = work.saturating_add(Lending::schedule_reads_weight(3 * (2 + 2 + 5)));
            assert!(weight.all_gte(least), "{weight:?} below {least:?}");
            assert!(weight.all_lte(most), "{weight:?} above {most:?}");
        };
        // No position: the idle hook, and the reads that find the schedule empty.
        assert_eq!(
            Lending::on_initialize(2),
            idle.saturating_add(Lending::schedule_reads_weight(3))
        );
        // The test stays in block 1, where the shorts below open.
        begin_block_on(netuid);
        for index in 0..5 {
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(trader(index)),
                netuid,
                120 * RAO,
                48 * RAO,
                0
            ));
        }
        // A charge of a short is weighed as the heavier of a charge that defaults and a
        // charge of an overdue short that is then closed. An end of a short is weighed
        // as the heavier of a full close and a close that fails.
        assert_eq!(
            Lending::short_charges_weight(5),
            <() as WeightInfo>::charge_due(5).max(<() as WeightInfo>::charge_due_overdue(5))
        );
        assert_eq!(
            Lending::short_expiries_weight(5),
            <() as WeightInfo>::expire_shorts(5)
                .max(<() as WeightInfo>::expire_shorts_underwater(5))
        );
        // The last block of the window of the five charges: the one debt index of the
        // subnet, and the five charges.
        begin_block(3_599);
        walks(
            Lending::on_initialize(3_599),
            idle.saturating_add(<() as WeightInfo>::step_debt_indexes(1))
                .saturating_add(Lending::short_charges_weight(5))
                .saturating_add(<Test as frame_system::Config>::DbWeight::get().reads_writes(5, 1)),
        );
        // The last block of the end window of the five shorts: the index and five ends.
        // The last end drops the subnet's index.
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            crate::params::ShortParams {
                max_short_duration_blocks: 7_200,
                ..crate::ShortParamsStore::<Test>::get()
            }
        ));
        let last = Lending::ends_by(Side::Short, 1);
        assert_eq!(last, 14_399);
        begin_block(last);
        let weight = Lending::on_initialize(last);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_eq!(
            Lending::on_initialize(last + 1),
            idle.saturating_add(Lending::schedule_reads_weight(3))
        );
        walks(
            weight,
            idle.saturating_add(<() as WeightInfo>::step_debt_indexes(1))
                .saturating_add(Lending::short_expiries_weight(5))
                .saturating_add(
                    <Test as frame_system::Config>::DbWeight::get().reads_writes(13, 1),
                ),
        );
    });
}

/// A property test of the accrual: random shorts, random moves of the spot price and of the
/// clock. The test keeps its own sums of every block the chain runs. Every charge takes what
/// the short owes over the blocks since its last accrual by those sums, and what the
/// collateral holds; that amount is between the base-rate and the cap amounts of the same
/// blocks; the interest leaves total issuance, to the rao; and the pool gets none of it.
#[test]
fn property_every_charge_is_the_sum_of_its_blocks_and_is_burned() {
    for seed in 1..=12u64 {
        new_test_ext().execute_with(|| {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let netuid = lending_subnet();
            uncap(netuid);
            thin_cover();
            let lending = LendingParamsStore::<Test>::get();
            // The model: one term per block, as the chain reads the block.
            let mut model = DebtSums::default();
            let count = rng.range(2, 8);
            let holders: Vec<U256> = (0..count).map(trader).collect();
            for who in &holders {
                let q = rng.range(150, 2_000) * RAO;
                open_min(*who, netuid, q);
                leave_collateral(*who, netuid, rng.range(0, 30) * RAO / 10);
                let gap = rng.range(0, 40);
                if gap > 0 {
                    model.step(spot(netuid), 2_000, lending.rate_cap_bps, gap);
                    jump_lending_to(System::block_number() + gap);
                }
            }
            let mut burned_total = 0u64;
            let tao_issued = tao_issuance();
            let pool = pool_tao(netuid);
            let mut seen_stretched = false;
            let mut defaulted = false;
            for _ in 0..40 {
                // The spot price moves between 0.02 and 5.
                if rng.chance(50) {
                    set_spot(netuid, rng.range(20, 5_000) as f64 / 1_000.0);
                }
                // Every open short, taken before the block runs.
                let before: Vec<_> = holders
                    .iter()
                    .filter_map(|who| position(*who, netuid).map(|pos| (*who, pos)))
                    .collect();
                if before.is_empty() {
                    break;
                }
                let blocks = rng.range(1, 2_500);
                // The hook steps the index at the price it finds, before any charge.
                let spot_now = spot(netuid);
                System::reset_events();
                jump_lending_to(System::block_number() + blocks);
                model.step(spot_now, 2_000, lending.rate_cap_bps, blocks);
                // The index is the model: it does not depend on any position.
                if let Some(index) = DebtIndexes::<Test>::get(netuid) {
                    assert_eq!(index.sums, model, "seed {seed}");
                }
                // A charge makes no trade, so it does not move the price. A default buys
                // alpha back, which moves the price for the charges after it in the block.
                let mut price_moved = false;
                for event in lending_events() {
                    let (who, burned, rate) = match event {
                        Event::InterestCharged {
                            who, tao, rate_bps, ..
                        } => (who, tao, rate_bps),
                        Event::ShortDefaulted { .. } => {
                            price_moved = true;
                            continue;
                        }
                        _ => continue,
                    };
                    let (_, pos) = before.iter().find(|(holder, _)| *holder == who).unwrap();
                    let debt = value_floor(pos.q, spot_now);
                    let expected_rate = rate_bps(
                        2_000,
                        lending.rate_cap_bps,
                        u128::from(debt),
                        pos.holdings(),
                    );
                    // Invariant 9.
                    if !price_moved {
                        assert_eq!(rate, expected_rate, "seed {seed}");
                    }
                    assert!(rate >= expected_rate, "seed {seed}");
                    assert!((lending.apr_bps..=lending.rate_cap_bps).contains(&rate));
                    seen_stretched |= rate > 2_000;
                    let window = model.since(&pos.accrual.seen);
                    let accrued = accrue(pos.q, pos.holdings(), &window, pos.accrual.remainder);
                    // Never below the base rate on every block, never above the cap.
                    let at_base = accrue(pos.q, u128::MAX, &window, pos.accrual.remainder);
                    let at_cap = accrue(pos.q, 0, &window, pos.accrual.remainder);
                    assert!(at_base.owed <= accrued.owed && accrued.owed <= at_cap.owed);
                    let due = pos.accrual.due + accrued.owed;
                    assert_eq!(burned, due.min(pos.collateral), "seed {seed}");
                    burned_total += burned;
                    // Invariant 8: a short that could not pay is gone.
                    if due > pos.collateral {
                        assert!(position(who, netuid).is_none(), "seed {seed}");
                    }
                }
                // Invariant 7: the interest is burned as TAO, and nothing else is.
                assert_eq!(tao_issuance(), tao_issued - burned_total, "seed {seed}");
                defaulted |= lending_events()
                    .iter()
                    .any(|event| matches!(event, Event::ShortDefaulted { .. }));
                assert_invariants();
            }
            assert!(seen_stretched, "seed {seed}: no short was ever stretched");
            // None of the interest is in the pool: the pool's TAO only moves by the
            // defaults' buy-backs.
            assert!(burned_total > 0, "seed {seed}");
            if !defaulted {
                assert_eq!(pool_tao(netuid), pool, "seed {seed}");
            }
        });
    }
}
