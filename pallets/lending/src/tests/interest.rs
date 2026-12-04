//! Interest: the rate, the accrual per block at the spot price, the charge grid and its
//! per-block budget, and the default (spec sections 7 and 8; invariants 6 to 9).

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
use crate::{
    DebtIndexes, Due, Event, LendingParamsStore, NextDue, TotalPositions, WeightInfo,
    WorkBudgetsStore,
    interest::MAX_DUE_BUCKETS_PER_BLOCK,
    math::{DebtSums, accrue, rate_bps, value_floor},
    params::{LendingParams, WorkBudgets},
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

/// The alpha the `InterestCharged` events since the last reset burned.
fn alpha_burned_by_interest() -> u64 {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::InterestCharged { alpha_burned, .. } => Some(alpha_burned),
            _ => None,
        })
        .sum()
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

/// The interest the standard short pays at its first charge, with the spot price multiplied
/// by 4 for `pumped` blocks inside the interval.
fn first_charge_with_pump(pumped: u64) -> u64 {
    let mut burned = 0;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        System::reset_events();
        if pumped == 0 {
            run_lending_to(1_801);
        } else {
            run_with_pump(netuid, 301, pumped, 4, 1_801);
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

// Interest of a short (decision of 2026-12-03): the TAO taken from the collateral buys
// alpha from the pool, with no swap fee, and that alpha is burned. No TAO is burned. The
// debt of the short is not lowered by it.
#[test]
fn interest_is_charged_every_interval_and_buys_alpha_that_is_burned() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        // The short starts from the subnet's sums at its open: it pays from the next block.
        assert_eq!(opened.accrual.seen, DebtSums::default());
        let tao_issued = tao_issuance();
        let subtensor_issued = subtensor_issuance();
        let alpha_issued = alpha_issuance(netuid);
        let pool = (pool_tao(netuid), pool_alpha(netuid));
        let holder = balance(&alice());
        let author = balance(&U256::from(BLOCK_AUTHOR));

        let mut total = 0;
        let mut burned = 0;
        for n in 1..=8u64 {
            let due_at = 1 + n * 1_800;
            // Nothing before the grid block.
            System::reset_events();
            run_lending_to(due_at - 1);
            assert!(charges().is_empty(), "charge {n}");
            // 1,800 blocks on the debt at the spot price, at the base rate. The price has
            // not moved since the buy of the charge before.
            let step = flat_interest(&position(alice(), netuid).unwrap(), netuid, 2_000, 1_800);
            // What that TAO buys from the pool now, with no fee.
            let buys = SubtensorModule::lending_sim_buy(netuid, step.owed.into(), true)
                .unwrap()
                .to_u64();
            assert!(buys > 0);
            run_lending_to(due_at);
            total += step.owed;
            burned += buys;
            assert_eq!(
                lending_events(),
                vec![Event::InterestCharged {
                    who: alice(),
                    netuid,
                    tao: step.owed,
                    alpha_burned: buys,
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
            // The next charge is on the grid, and it is the position's one entry.
            assert_eq!(pos.charge_at, due_at + 1_800);
            assert!(Due::<Test>::contains_key(
                pos.charge_at,
                (Side::Short, netuid, alice())
            ));
            assert_eq!(Due::<Test>::iter().count(), 1);
            // The debt and the proceeds are as they were: `q` is not lowered.
            assert_eq!((pos.q, pos.proceeds), (Q, opened.proceeds));
            assert_eq!(books(netuid), (Q, 0, opened.proceeds));

            // Invariant 7. No TAO is burned: the interest is in the pool. The alpha it
            // bought left the pool and alpha issuance. No fee went to the block author,
            // and nothing to the holder.
            assert_eq!(tao_issuance(), tao_issued);
            assert_eq!(subtensor_issuance(), subtensor_issued);
            assert_eq!(pool_tao(netuid), pool.0 + total);
            assert_eq!(pool_alpha(netuid), pool.1 - burned);
            assert_eq!(alpha_issuance(netuid), alpha_issued - burned);
            assert_eq!(balance(&alice()), holder);
            assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
            assert_invariants();
        }
        // Four charges a day: eight are two days of 20% a year on the debt of about 100
        // TAO. Each buy raises the price a little, so the later charges are a little more.
        let debt = value_floor(Q, Lending::spot_price(netuid));
        let two_days = u128::from(debt) * 2_000 * 14_400 / (10_000 * 2_628_000);
        assert!(
            u128::from(total).abs_diff(two_days) <= two_days / 100_000,
            "{total} {two_days}"
        );
    });
}

// If the pool does not take the interest buy, the interest is paid all the same: the TAO
// leaves the collateral and goes into the pool, no alpha is burned, and nothing is retried.
#[test]
fn interest_whose_buy_the_pool_refuses_is_paid_into_the_pool() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(1_800);
        let before = position(alice(), netuid).unwrap();
        let interest = flat_interest(&before, netuid, 2_000, 1_800).owed;
        // Step the index of block 1,801 on the pool as it is, then starve the pool: the
        // charge of that block finds a pool that holds less alpha than the swap's minimum
        // reserve, so no buy can execute.
        System::set_block_number(1_801);
        Lending::step_debt_indexes(1_801);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(1_000));
        assert!(SubtensorModule::lending_sim_buy(netuid, interest.into(), true).is_none());
        let issued = (tao_issuance(), alpha_issuance(netuid));
        let pool = pool_tao(netuid);
        System::reset_events();
        let collected = Lending::collect_due(1_801);
        assert_eq!((collected.charges, collected.defaults), (1, 0));
        let events = lending_events();
        assert_eq!(events.len(), 1);
        let Event::InterestCharged {
            tao, alpha_burned, ..
        } = events[0]
        else {
            panic!("{events:?}");
        };
        assert_eq!((tao, alpha_burned), (interest, 0));
        // The interest left the collateral and is in the pool. Nothing was burned.
        let after = position(alice(), netuid).unwrap();
        assert_eq!(after.collateral, before.collateral - interest);
        assert_eq!(after.accrual.due, 0);
        assert_eq!(pool_tao(netuid), pool + interest);
        assert_eq!((tao_issuance(), alpha_issuance(netuid)), issued);
        // Nothing is carried: the next charge is the next interval alone.
        assert_eq!(after.charge_at, 3_601);
        assert_eq!(after.accrual.seen, debt_sums(netuid));
        assert_invariants();
    });
}

#[test]
fn each_position_has_its_own_grid() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(500);
        open_standard(bob(), netuid);
        run_lending_to(1_200);
        open_standard(carol(), netuid);
        System::reset_events();
        // Each is charged at its own `opened_at + n * 1,800`, not on a common boundary.
        let mut seen = Vec::new();
        for block in 1_201..=5_500u64 {
            run_lending_to(block);
            for (who, _, _) in charges() {
                seen.push((block, who));
            }
            System::reset_events();
        }
        assert_eq!(
            seen,
            vec![
                (1_801, alice()),
                (2_300, bob()),
                (3_000, carol()),
                (3_601, alice()),
                (4_100, bob()),
                (4_800, carol()),
                (5_401, alice()),
            ]
        );
        assert_invariants();
    });
}

#[test]
fn a_late_charge_rejoins_its_grid() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let late = flat_interest(&opened, netuid, 2_000, 3_999).owed;
        // The hook does not run until block 4,000: the charges of 1,801 and 3,601 are late.
        System::reset_events();
        jump_lending_to(4_000);
        // One charge, for all 3,999 blocks, and the next is back on the grid.
        assert_eq!(charges(), vec![(alice(), late, 2_000)]);
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.charge_at, 5_401);
        assert_eq!(pos.accrual.seen, debt_sums(netuid));
        assert_eq!(DebtIndexes::<Test>::get(netuid).unwrap().at, 4_000);
        System::reset_events();
        run_lending_to(5_400);
        assert!(charges().is_empty());
        // The blocks since the late charge, at the price its buy left.
        let second = flat_interest(&pos, netuid, 2_000, 1_401).owed;
        run_lending_to(5_401);
        assert_eq!(charges(), vec![(alice(), second, 2_000)]);
        assert_eq!(position(alice(), netuid).unwrap().charge_at, 7_201);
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
        // The charge already scheduled stays where it is.
        assert_eq!(position(alice(), netuid).unwrap().charge_at, 1_801);
        run_lending_to(1_801);
        // From there the grid is `opened_at + n * 700`: the first block after 1,801.
        assert_eq!(position(alice(), netuid).unwrap().charge_at, 2_101);
        run_lending_to(2_101);
        assert_eq!(position(alice(), netuid).unwrap().charge_at, 2_801);
        // A short opened now starts on the new interval.
        open_standard(bob(), netuid);
        assert_eq!(position(bob(), netuid).unwrap().charge_at, 2_101 + 700);
        assert_invariants();
    });
}

#[test]
fn charges_beyond_the_block_budget_carry_over() {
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
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            WorkBudgets {
                max_charges_per_block: 3,
                ..WorkBudgetsStore::<Test>::get()
            }
        ));
        let opened = position(holders[0], netuid).unwrap();
        run_lending_to(1_800);
        // All ten are due at 1,801: three a block, the last one three blocks late.
        let mut charged = Vec::new();
        for (block, expected) in [(1_801u64, 3usize), (1_802, 3), (1_803, 3), (1_804, 1)] {
            System::reset_events();
            run_lending_to(block);
            let now = charges();
            assert_eq!(now.len(), expected, "block {block}");
            for (who, paid, _) in now {
                // A late charge covers the blocks up to the block it ran in. The buys of
                // the charges before it moved the price of the last blocks by a hair.
                let flat = flat_interest(&opened, netuid, 2_000, block - 1).owed;
                assert!(paid.abs_diff(flat) <= 2, "{paid} against {flat}");
                assert!(!charged.contains(&who));
                charged.push(who);
                // And it is back on the grid.
                assert_eq!(position(who, netuid).unwrap().charge_at, 3_601);
            }
            // The cursor stays on the bucket until it is empty.
            let left = 10 - charged.len();
            assert_eq!(Due::<Test>::iter_key_prefix(1_801).count(), left);
            assert_eq!(
                NextDue::<Test>::get(),
                Some(if left > 0 { 1_801 } else { 1_805 })
            );
            assert_invariants();
        }
        assert_eq!(charged.len(), 10);
        System::reset_events();
        run_lending_to(3_600);
        assert!(charges().is_empty());
    });
}

#[test]
fn the_bucket_scan_is_bounded_and_catches_up() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(3_000);
        open_standard(bob(), netuid);
        // The cursor is one past the last block the hook ran in. Alice's next charge is at
        // 3,601 and Bob's first at 4,800.
        let start = NextDue::<Test>::get().unwrap();
        assert_eq!(start, 3_001);
        // The hook does not run until block 10,000. From then on the cursor moves at most 64
        // buckets a block, however far behind it is.
        let mut charged = Vec::new();
        let mut blocks = 0u64;
        while charged.len() < 2 {
            assert!(blocks < 100, "the cursor never reached the buckets");
            let now = 10_000 + blocks;
            let before = NextDue::<Test>::get().unwrap();
            System::set_block_number(now);
            System::reset_events();
            Lending::on_initialize(now);
            let after = NextDue::<Test>::get().unwrap();
            assert!(after - before <= u64::from(MAX_DUE_BUCKETS_PER_BLOCK));
            charged.extend(charges().into_iter().map(|(who, _, _)| who));
            blocks += 1;
        }
        assert_eq!(charged, vec![alice(), bob()]);
        // Bob's bucket is 1,799 past the cursor: 64 a block reach it in the 29th block.
        assert_eq!(blocks, (4_800 - start) / 64 + 1);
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
        // (the spot price of a whole interval, the block of the charge at its end)
        for (price, block) in [
            (0.1, 1_801u64),
            (0.6, 3_601),
            (1.0, 5_401),
            (3.0, 7_201),
            (40.0, 9_001),
        ] {
            set_spot(netuid, price);
            let before = position(alice(), netuid).unwrap();
            let debt = value_floor(Q, spot(netuid));
            let rate = rate_bps(
                2_000,
                20_000,
                u128::from(debt),
                u128::from(before.collateral + before.proceeds),
            );
            // The price does not move inside the interval, so the short is in one branch
            // of the rate for all of it: the charge is 1,800 blocks at that rate.
            let burned = flat_interest(&before, netuid, 2_000, 1_800).owed;
            let by_rate = u128::from(debt) * u128::from(rate) * 1_800 / (10_000 * 2_628_000);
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
        let at_the_cap = flat_interest(&before, netuid, 2_000, 1_800).owed;
        System::reset_events();
        run_lending_to(1_801);
        let (_, burned, rate) = charges()[0];
        assert_eq!(rate, 20_000);
        // 200% a year on 50,000 TAO for 1,800 of 2,628,000 blocks: about 68.5 TAO.
        assert_eq!(burned, at_the_cap);
        let by_hand = u128::from(debt) * 20_000 * 1_800 / (10_000 * 2_628_000);
        assert!(
            u128::from(burned).abs_diff(by_hand) <= 2,
            "{burned} {by_hand}"
        );
        assert!(burned.abs_diff(68_493_150_684) < RAO / 100);
        // No price raises it further.
        set_spot(netuid, 5_000.0);
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            20_000
        );
        assert_invariants();
    });
}

// A pump inside a charge interval is charged for the blocks it lasts, and no more. The
// standard short stays covered at four times the price, so every block is at the base rate
// and the interest follows the debt value block by block.
#[test]
fn a_one_block_pump_adds_one_block_of_the_pumped_debt() {
    let flat = first_charge_with_pump(0);
    let one_block = first_charge_with_pump(1);
    // A pump of the whole interval would add three times the interest of the interval. One
    // block of it adds 1/1800 of that.
    let pumped_interval = 3 * flat;
    let added = one_block - flat;
    assert!(
        added.abs_diff(pumped_interval / 1_800) <= 2,
        "{added} against {}",
        pumped_interval / 1_800
    );
    // That is 3/1800 of the interval's interest: a sixth of one percent.
    assert!(added * 500 < flat && added * 700 > flat);
}

#[test]
fn a_pump_of_hours_raises_the_interest_in_proportion_to_its_length() {
    let flat = first_charge_with_pump(0);
    // 2 hours, 4 hours and the 6 hours of the whole interval at four times the price.
    for hours in [2u64, 4, 6] {
        let blocks = hours * 300;
        let added = first_charge_with_pump_of(blocks) - flat;
        let expected = 3 * flat * blocks / 1_800;
        assert!(
            added.abs_diff(expected) <= blocks + 2,
            "{hours} hours: {added} against {expected}"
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
        System::reset_events();
        run_with_pump(netuid, 2, pumped, 4, 1_801);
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
    let flat = first_charge_with_pump(0);
    let mut burned = 0;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        System::reset_events();
        // The pump covers the charge block, 1,801, and nothing before it.
        run_with_pump(netuid, 1_801, 1, 4, 1_801);
        burned = charges()[0].1;
    });
    assert!((burned - flat).abs_diff(3 * flat / 1_800) <= 2);
}

// A short that the pump stretches (its debt worth more than its holdings) pays `base * u`
// on the pumped blocks: more than in proportion to the price.
#[test]
fn a_pump_that_stretches_a_thin_short_raises_its_rate_for_the_pumped_blocks() {
    let charge = |pumped: u64| {
        let mut burned = 0;
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet();
            // Holdings just above the debt: u is a little under 1.
            open_thin(alice(), netuid, 50 * RAO);
            System::reset_events();
            if pumped == 0 {
                run_lending_to(1_801);
            } else {
                run_with_pump(netuid, 301, pumped, 4, 1_801);
            }
            burned = charges()[0].1;
            assert_invariants();
        });
        burned
    };
    let flat = charge(0);
    let pumped = charge(600);
    // A covered short pays twice the flat interest for this pump: a third of the interval
    // at four times the debt. This short also pays a higher rate on the pumped blocks (u is
    // about 2.7 of the 150 TAO held), so it pays about four times the flat interest. Block
    // by block it would be 4.2 times: the window is charged on its average u.
    assert!(
        pumped > 3 * flat && pumped < 43 * flat / 10,
        "{pumped} / {flat}"
    );
}

// The staker yield lending reads is twice the subnet's root proportion (decision of
// 2026-12-03), and the base rate is `min(max(apr, y + margin), cap)`.
#[test]
fn the_base_rate_follows_twice_the_root_proportion_plus_the_margin() {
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

        // A root proportion of about 12.83%: the yield is about 25.66% and the base about
        // 30.66%.
        set_root_proportion(netuid, 0.1283);
        let r = SubtensorModule::root_proportion(netuid).to_num::<f64>();
        assert!((r - 0.1283).abs() < 1e-6, "{r}");
        let yield_bps = y(netuid);
        assert_eq!(yield_bps, 2_566);
        assert_eq!(yield_bps, (2.0 * r * 10_000.0).round() as u32);
        assert_eq!(base(netuid), 3_066);
        assert_eq!(
            Lending::market_view(netuid).unwrap().staker_yield_bps,
            2_566
        );

        // The charge reads it: borrowing costs more than staking earns.
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(charges()[0].2, 3_066);
        // The margin is a parameter.
        set_lending(|params| params.yield_margin_bps = 0);
        assert_eq!(base(netuid), 2_566);
        set_lending(|params| params.yield_margin_bps = 500);

        // A root proportion of 96%: the yield is 192% and the base 197%.
        set_root_proportion(netuid, 0.96);
        assert_eq!(y(netuid), 19_200);
        assert_eq!(base(netuid), 19_700);
        // Close to one the base stops at the cap.
        set_root_proportion(netuid, 0.999);
        assert_eq!(y(netuid), 19_980);
        assert_eq!(base(netuid), 20_000);

        // The yield reads the root proportion and nothing else: not the emission set, not
        // the alpha outside the pool and not the last block's emission.
        set_root_proportion(netuid, 0.1283);
        SubtokenEnabled::<Test>::insert(netuid, false);
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(1_000 * RAO));
        assert_eq!(y(netuid), 2_566);
        assert_eq!(base(netuid), 3_066);
        assert_invariants();
    });
}

// A default refunds nothing (decision of 2026-12-04). When the proceeds buy back all of
// `q` with TAO to spare, that TAO goes into the pool: it is counted in the pool's TAO, and
// the holder's balance does not move.
#[test]
fn a_default_that_buys_back_all_of_q_puts_the_spare_proceeds_into_the_pool() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO / 50);
        let custody_account = custody(alice(), netuid);
        // The price falls by half: the short is in the green.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) * 2));
        // The collateral pays one charge at that price and half of the next.
        let first = flat_interest(&position(alice(), netuid).unwrap(), netuid, 2_000, 1_800);
        leave_collateral(alice(), netuid, first.owed + first.owed / 2);
        let opened = position(alice(), netuid).unwrap();
        let holder = balance(&alice());

        // The first charge leaves collateral: no default.
        run_lending_to(1_801);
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
        run_lending_to(3_601);

        let last = opened.collateral - first.owed;
        let events = lending_events();
        assert_eq!(events.len(), 2, "{events:?}");
        let Event::InterestCharged {
            tao, alpha_burned, ..
        } = events[0]
        else {
            panic!("{events:?}");
        };
        assert_eq!(tao, last);
        // The proceeds bought all of `q`, to the rao, and nothing is residual. The cost is
        // the one priced before, moved a hair by the interest buy of the same block.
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
        // The interest buy of this block moves the price a hair. The spend is the
        // margined cost of the pool after that buy.
        assert!(
            tao_spent.abs_diff(priced) <= cost / 1_000_000,
            "{tao_spent} vs {priced}"
        );
        // The proceeds the buy-back did not spend went into the pool, to the rao.
        assert!(tao_to_pool > 0);
        assert_eq!(tao_to_pool, opened.proceeds - tao_spent);
        // The position is gone with its schedule and its expiry entry.
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(crate::Expiries::<Test>::iter().count(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        // The holder got nothing, although all of `q` was bought with TAO to spare. The
        // unpaid interest is forgiven.
        assert_eq!(balance(&alice()), holder);
        assert_eq!(balance(&custody_account), 0);
        // Invariant 6: the alpha bought is burned, with the alpha the interest bought.
        // Invariant 7: no TAO is burned. The pool gained the interest, the buy-back's TAO
        // and the spare proceeds: all of what custody held. No fee went to the block
        // author.
        assert_eq!(alpha_issuance(netuid), issued.0 - Q - alpha_burned);
        assert_eq!(tao_issuance(), issued.1);
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
        assert_eq!(pool_tao(netuid), pool + last + tao_spent + tao_to_pool);
        assert_eq!(pool_tao(netuid), pool + last + opened.proceeds);
        assert_invariants();
    });
}

#[test]
fn an_underwater_default_burns_what_the_proceeds_buy_and_leaves_the_rest_residual() {
    new_test_ext().execute_with(|| {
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
        let author = balance(&U256::from(BLOCK_AUTHOR));
        System::reset_events();
        // The debt is worth six times the holdings: the first charge takes the collateral
        // and leaves interest due.
        run_lending_to(1_801);

        let interest_alpha = alpha_burned_by_interest();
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
        // buy is the one priced before, moved a hair by the interest buy of the same block.
        assert_eq!((tao_spent, tao_to_pool), (opened.proceeds, 0));
        assert!(
            alpha_bought.abs_diff(buys) <= buys / 100_000,
            "{alpha_bought}"
        );
        assert!(alpha_bought < Q);
        assert_eq!(residual_alpha, Q - alpha_bought);
        assert!(position(alice(), netuid).is_none());
        // The residual moved from the outstanding book to the residual book.
        assert_eq!(books(netuid), (0, Q - alpha_bought, 0));
        // Invariant 6: issuance fell by the alpha bought alone; the residual is never burned.
        assert_eq!(
            alpha_issuance(netuid),
            issued - alpha_bought - interest_alpha
        );
        // The holder gets nothing back.
        assert_eq!(balance(&alice()), holder);
        // The pool gained the collateral, as interest, and all the proceeds. A trade the
        // chain makes pays no fee: the block author got nothing.
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
        assert_eq!(pool_tao(netuid), pool + opened.collateral + opened.proceeds);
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
        let one_charge = flat_interest(&position(alice(), netuid).unwrap(), netuid, 2_000, 1_800);
        leave_collateral(alice(), netuid, one_charge.owed);
        System::reset_events();
        run_lending_to(1_801);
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
        run_lending_to(3_601);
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
        run_lending_to(1_801);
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
        // The pool has the proceeds and the collateral: the interest buy of the same
        // charge was refused too, and its TAO went into the pool as well.
        assert_eq!(pool_tao(netuid), pool + opened.proceeds + opened.collateral);
        // Nothing was bought, so no alpha was burned; and no TAO was burned.
        assert_eq!((alpha_issuance(netuid), tao_issuance()), issued);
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
        run_lending_to(1_801);
        // Bob's short on the live subnet is charged; Alice's is left to the dissolution.
        assert_eq!(charges().len(), 1);
        assert_eq!(charges()[0].0, bob());
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, COLLATERAL);
        assert_eq!(pos.accrual.seen, DebtSums::default());
        // Its interest still accrues on the subnet's index, for the settlement to charge.
        assert_eq!(DebtIndexes::<Test>::get(netuid).unwrap().at, 1_801);
        assert_eq!(Due::<Test>::iter().count(), 1);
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
        // No position: the idle hook, and nothing on top of it.
        assert_eq!(Lending::on_initialize(2), idle);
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
        System::set_block_number(1_801);
        // A charge of a short is weighed as the heavier of a charge that defaults and a
        // charge of an overdue short that is then closed. An expiry of a short is weighed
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
        // The one debt index of the subnet, and five charges out of one bucket.
        assert_eq!(
            Lending::on_initialize(1_801),
            idle.saturating_add(<() as WeightInfo>::step_debt_indexes(1))
                .saturating_add(Lending::short_charges_weight(5))
                .saturating_add(<() as WeightInfo>::collect_due_buckets(1))
        );
        // The index, five expiries, and the 64 empty buckets the cursor read on its way to
        // the block. The last expiry ends the subnet's index.
        System::set_block_number(1_805);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            crate::params::ShortParams {
                max_short_duration_blocks: 7_200,
                ..crate::ShortParamsStore::<Test>::get()
            }
        ));
        System::set_block_number(7_201);
        let weight = Lending::on_initialize(7_201);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_eq!(Lending::on_initialize(7_202), idle);
        assert_eq!(
            weight,
            idle.saturating_add(<() as WeightInfo>::step_debt_indexes(1))
                .saturating_add(Lending::short_expiries_weight(5))
                .saturating_add(<() as WeightInfo>::collect_due_buckets(64))
        );
    });
}

/// A property test of the accrual: random shorts, random moves of the spot price and of the
/// clock. The test keeps its own sums of every block the chain runs. Every charge takes what
/// the short owes over the blocks since its last accrual by those sums, and what the
/// collateral holds; that amount is between the base-rate and the cap amounts of the same
/// blocks; no TAO leaves issuance; and the interest is in the pool.
#[test]
fn property_every_charge_is_the_sum_of_its_blocks_and_goes_into_the_pool() {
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
                // Every charge buys alpha with its interest, and a default buys alpha back:
                // each moves the price for the charges after it in the block. The first
                // charge of the block reads the price the hook found.
                let first_event_is_a_charge = matches!(
                    lending_events().first(),
                    Some(Event::InterestCharged { .. })
                );
                for (index, (who, burned, rate)) in charges().into_iter().enumerate() {
                    let price_moved = index > 0 || !first_event_is_a_charge;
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
                // Invariant 7: no interest is burned as TAO.
                assert_eq!(tao_issuance(), tao_issued, "seed {seed}");
                defaulted |= lending_events()
                    .iter()
                    .any(|event| matches!(event, Event::ShortDefaulted { .. }));
                assert_invariants();
            }
            assert!(seen_stretched, "seed {seed}: no short was ever stretched");
            // All the interest is in the pool: apart from it, the pool's TAO only moves by
            // the defaults' buy-backs.
            if !defaulted {
                assert_eq!(pool_tao(netuid), pool + burned_total, "seed {seed}");
            }
        });
    }
}
