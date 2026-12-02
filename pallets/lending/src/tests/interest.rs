//! Interest: the rate, the accrual, the charge grid and its per-block budget, and the default
//! (spec sections 7 and 8; invariants 6 to 9).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_ok, traits::Hooks};
use pallet_subtensor::{SubnetAlphaIn, SubnetAlphaOut, SubnetAlphaOutEmission, SubtokenEnabled};
use sp_core::U256;
use substrate_fixed::types::U96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    Due, Event, LendingParamsStore, NextDue, PendingLendingParams, TotalPositions, WeightInfo,
    WorkBudgetsStore,
    interest::MAX_DUE_BUCKETS_PER_BLOCK,
    math::{accrue, rate_bps, value_floor},
    params::{LendingParams, WorkBudgets},
};

/// The `InterestCharged` events deposited since the last reset, as `(who, burned, rate)`.
fn charges() -> Vec<(U256, u64, u32)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::InterestCharged {
                who,
                burned,
                rate_bps,
                ..
            } => Some((who, burned, rate_bps)),
            _ => None,
        })
        .collect()
}

fn set_lending(change: impl FnOnce(&mut LendingParams)) {
    let mut params = LendingParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), params));
}

/// Opens a short of `Q` for `who` with `collateral`, under a cover it meets with any
/// collateral.
fn open_thin(who: U256, netuid: NetUid, collateral: u64) {
    thin_cover(netuid);
    assert_ok!(Lending::open_short(
        RuntimeOrigin::signed(who),
        netuid,
        Q,
        collateral,
        0
    ));
}

#[test]
fn interest_is_charged_every_interval_and_burned() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let notional = opened.notional(slow(netuid));
        let tao_issued = tao_issuance();
        let subtensor_issued = subtensor_issuance();
        let pool = pool_tao(netuid);
        let holder = balance(&alice());
        let author = balance(&U256::from(BLOCK_AUTHOR));

        let mut remainder = 0;
        let mut total = 0;
        for n in 1..=8u64 {
            let due_at = 1 + n * 1_800;
            // Nothing before the grid block.
            System::reset_events();
            run_lending_to(due_at - 1);
            assert!(charges().is_empty(), "charge {n}");
            run_lending_to(due_at);
            let step = accrue(notional, 2_000, 1_800, remainder);
            remainder = step.remainder;
            total += step.owed;
            assert_eq!(charges(), vec![(alice(), step.owed, 2_000)], "charge {n}");

            let pos = position(alice(), netuid).unwrap();
            assert_eq!(pos.collateral, COLLATERAL - total);
            assert_eq!(pos.accrual.last_accrued, due_at);
            assert_eq!(pos.accrual.remainder, remainder);
            assert_eq!(pos.accrual.due, 0);
            // The next charge is on the grid, and it is the position's one entry.
            assert_eq!(pos.charge_at, due_at + 1_800);
            assert!(Due::<Test>::contains_key(pos.charge_at, (netuid, alice())));
            assert_eq!(Due::<Test>::iter().count(), 1);
            assert_eq!(pos.proceeds, opened.proceeds);

            // Invariant 7: the interest left issuance, and nothing else moved.
            assert_eq!(tao_issuance(), tao_issued - total);
            assert_eq!(subtensor_issuance(), subtensor_issued - total);
            assert_eq!(pool_tao(netuid), pool);
            assert_eq!(balance(&alice()), holder);
            assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
            assert_invariants();
        }
        // Four charges a day: eight are two days of 20% a year on about 100 TAO.
        assert_eq!(total, accrue(notional, 2_000, 14_400, 0).owed);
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
        let notional = position(alice(), netuid).unwrap().notional(slow(netuid));
        // The hook does not run until block 4,000: the charges of 1,801 and 3,601 are late.
        System::reset_events();
        jump_lending_to(4_000);
        // One charge, for all 3,999 blocks, and the next is back on the grid.
        assert_eq!(
            charges(),
            vec![(alice(), accrue(notional, 2_000, 3_999, 0).owed, 2_000)]
        );
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.charge_at, 5_401);
        assert_eq!(pos.accrual.last_accrued, 4_000);
        System::reset_events();
        run_lending_to(5_400);
        assert!(charges().is_empty());
        run_lending_to(5_401);
        let second = accrue(notional, 2_000, 1_401, pos.accrual.remainder).owed;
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
        assert!(PendingLendingParams::<Test>::get().is_none());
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
        let notional = position(holders[0], netuid).unwrap().notional(slow(netuid));
        run_lending_to(1_800);
        // All ten are due at 1,801: three a block, the last one three blocks late.
        let mut charged = Vec::new();
        for (block, expected) in [(1_801u64, 3usize), (1_802, 3), (1_803, 3), (1_804, 1)] {
            System::reset_events();
            run_lending_to(block);
            let now = charges();
            assert_eq!(now.len(), expected, "block {block}");
            for (who, burned, _) in now {
                // A late charge covers the blocks up to the block it ran in.
                assert_eq!(burned, accrue(notional, 2_000, block - 1, 0).owed);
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
            set_slow(netuid, price);
            Lending::position_view(&alice(), netuid).unwrap().rate_bps
        };
        assert_eq!(at(0.1), 2_000);
        assert_eq!(at(0.4), 2_000);
        // u is a little over 2: the debt is 1,000 TAO against a little under 500 held.
        assert_eq!(
            at(1.0),
            rate_bps(2_000, 20_000, u128::from(1_000 * RAO), held)
        );
        assert!((4_000..4_010).contains(&at(1.0)));
        assert_eq!(at(40.0), 20_000);
        // (slow price, the block of the charge that reads it)
        let mut last = 1;
        for (price, block) in [
            (0.1, 1_801u64),
            (0.6, 3_601),
            (1.0, 5_401),
            (3.0, 7_201),
            (40.0, 9_001),
        ] {
            set_slow(netuid, price);
            let before = position(alice(), netuid).unwrap();
            let notional = value_floor(Q, slow(netuid));
            let expected = rate_bps(
                2_000,
                20_000,
                u128::from(notional),
                u128::from(before.collateral + before.proceeds),
            );
            System::reset_events();
            run_lending_to(block);
            let burned = accrue(notional, expected, block - last, before.accrual.remainder).owed;
            assert_eq!(
                charges(),
                vec![(alice(), burned, expected)],
                "price {price}"
            );
            // Invariant 9.
            assert!((2_000..=20_000).contains(&expected));
            last = block;
        }
        assert_invariants();
    });
}

#[test]
fn at_the_cap_a_year_of_interest_is_twice_the_debt() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        // The debt at the slow price is far above the holdings: the rate is the cap, 200%.
        set_slow(netuid, 50.0);
        let notional = value_floor(Q, slow(netuid));
        assert_eq!(notional, 50_000 * RAO);
        System::reset_events();
        run_lending_to(1_801);
        let (_, burned, rate) = charges()[0];
        assert_eq!(rate, 20_000);
        // 200% a year on 50,000 TAO for 1,800 of 2,628,000 blocks: about 68.5 TAO.
        assert_eq!(burned, accrue(notional, 20_000, 1_800, 0).owed);
        assert_eq!(burned, 68_493_150_684);
        // No parameter raises it further.
        set_slow(netuid, 5_000.0);
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            20_000
        );
        assert_invariants();
    });
}

#[test]
fn the_base_rate_follows_the_staker_yield_plus_the_margin() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let base = |netuid| Lending::market_view(netuid).unwrap().base_rate_bps;
        // No emission yet: the yield is zero and the base is the APR.
        assert_eq!(SubtensorModule::lending_staker_yield_bps(netuid), 0);
        assert_eq!(base(netuid), 2_000);

        // 0.5 alpha a block to the outside, against 1,000,000 alpha outside.
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(RAO / 2));
        let emitted = U96F32::from_num(RAO / 2);
        let validators = emitted * SubtensorModule::get_float_subnet_validator_emission_cut(netuid);
        let root = (emitted * SubtensorModule::get_root_emission_share(netuid)).min(validators);
        let earned = (validators - root).to_num::<u64>();
        assert!(earned > 0);
        let expected =
            (u128::from(earned) * 2_628_000 * 10_000 / u128::from(1_000_000 * RAO)) as u32;
        let yield_bps = SubtensorModule::lending_staker_yield_bps(netuid);
        assert_eq!(yield_bps, expected);
        assert!(yield_bps > 1_500, "{yield_bps}");
        assert_eq!(base(netuid), yield_bps + 500);

        // The charge reads it: borrowing costs more than staking earns.
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(charges()[0].2, yield_bps + 500);
        // The margin is a parameter.
        set_lending(|params| params.yield_margin_bps = 0);
        assert_eq!(base(netuid), yield_bps);

        // A huge yield stops at the cap, and saturates instead of overflowing.
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(1_000 * RAO));
        assert_eq!(base(netuid), 20_000);
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(1));
        assert_eq!(SubtensorModule::lending_staker_yield_bps(netuid), u32::MAX);
        assert_eq!(base(netuid), 20_000);

        // No alpha outside the pool, or a subnet outside the emission set: no yield, even
        // though the last emission is still stored.
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(0));
        assert_eq!(SubtensorModule::lending_staker_yield_bps(netuid), 0);
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(1_000_000 * RAO));
        SubtokenEnabled::<Test>::insert(netuid, false);
        assert_eq!(SubtensorModule::lending_staker_yield_bps(netuid), 0);
        assert_eq!(base(netuid), 2_000);
        assert_invariants();
    });
}

#[test]
fn a_raise_of_the_rate_waits_three_days() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(100);
        set_lending(|params| params.apr_bps = 4_000);
        let apply_at = 100 + 21_600;
        assert_eq!(
            PendingLendingParams::<Test>::get().map(|(_, at)| at),
            Some(apply_at)
        );
        // Every charge before that block reads the old rate.
        System::reset_events();
        run_lending_to(apply_at - 1);
        let before = charges();
        assert_eq!(before.len(), 12);
        assert!(before.iter().all(|(_, _, rate)| *rate == 2_000));
        // The raise is live at its block and the next charge reads it.
        System::reset_events();
        run_lending_to(apply_at);
        assert_eq!(LendingParamsStore::<Test>::get().apr_bps, 4_000);
        assert!(charges().is_empty());
        run_lending_to(1 + 13 * 1_800);
        assert_eq!(charges().len(), 1);
        assert_eq!(charges()[0].2, 4_000);
        // A cut is live at once.
        set_lending(|params| params.apr_bps = 1_000);
        System::reset_events();
        run_lending_to(1 + 14 * 1_800);
        assert_eq!(charges()[0].2, 1_000);
        assert_invariants();
    });
}

#[test]
fn a_short_whose_collateral_runs_out_defaults_and_keeps_what_its_proceeds_do_not_spend() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO / 50);
        let opened = position(alice(), netuid).unwrap();
        let custody_account = custody(alice(), netuid);
        let notional = opened.notional(slow(netuid));
        let first = accrue(notional, 2_000, 1_800, 0);
        assert!(first.owed < opened.collateral && 2 * first.owed > opened.collateral);
        // The price falls by half: the short is in the green.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) * 2));
        let issued = alpha_issuance(netuid);
        let holder = balance(&alice());

        // The first charge leaves collateral: no default.
        run_lending_to(1_801);
        assert_eq!(
            position(alice(), netuid).unwrap().collateral,
            opened.collateral - first.owed
        );
        // The second takes the rest and leaves interest due: the short defaults.
        let cost = Lending::buy_cost(netuid, Q).unwrap();
        assert!(cost < opened.proceeds);
        let tao_issued = tao_issuance();
        let pool = pool_tao(netuid);
        let author = balance(&U256::from(BLOCK_AUTHOR));
        System::reset_events();
        run_lending_to(3_601);

        let last = opened.collateral - first.owed;
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    burned: last,
                    rate_bps: 2_000,
                },
                // The proceeds bought all of `q`, to the rao, and nothing is residual.
                Event::ShortDefaulted {
                    who: alice(),
                    netuid,
                    alpha_bought: Q,
                    tao_spent: cost,
                    residual_alpha: 0,
                },
            ]
        );
        // The position is gone with its schedule and its expiry entry.
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(crate::Expiries::<Test>::iter().count(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        // The leftover proceeds went back to the holder; the unpaid interest is forgiven.
        assert_eq!(balance(&alice()), holder + opened.proceeds - cost);
        assert_eq!(balance(&custody_account), 0);
        // Invariant 6: the alpha bought is burned. Invariant 7: only interest left issuance,
        // and the pool gained the buy's TAO through the swap alone.
        assert_eq!(alpha_issuance(netuid), issued - Q);
        assert_eq!(tao_issuance(), tao_issued - last);
        let author_fee = balance(&U256::from(BLOCK_AUTHOR)) - author;
        assert_eq!(pool_tao(netuid), pool + cost - author_fee);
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
        assert!(Lending::buy_cost(netuid, Q).unwrap() > opened.proceeds);
        let buys = SubtensorModule::lending_sim_buy(netuid, opened.proceeds.into())
            .unwrap()
            .to_u64();
        assert!(buys > 0 && buys < Q);
        let holder = balance(&alice());
        let pool = pool_tao(netuid);
        let author = balance(&U256::from(BLOCK_AUTHOR));
        System::reset_events();
        // The slow price has not moved, so the rate has not: the second charge defaults it.
        run_lending_to(3_601);

        assert_eq!(
            last_event(),
            Event::ShortDefaulted {
                who: alice(),
                netuid,
                alpha_bought: buys,
                tao_spent: opened.proceeds,
                residual_alpha: Q - buys,
            }
        );
        assert!(position(alice(), netuid).is_none());
        // The residual moved from the outstanding book to the residual book.
        assert_eq!(books(netuid), (0, Q - buys, 0));
        // Invariant 6: issuance fell by the alpha bought alone; the residual is never burned.
        assert_eq!(alpha_issuance(netuid), issued - buys);
        // All the proceeds were spent and the holder gets nothing back.
        assert_eq!(balance(&alice()), holder);
        // The pool gained the proceeds less the fee, through the swap.
        let author_fee = balance(&U256::from(BLOCK_AUTHOR)) - author;
        assert!(author_fee > 0);
        assert_eq!(pool_tao(netuid), pool + opened.proceeds - author_fee);
        assert_invariants();
        // The residual stays through later opens and closes on the subnet.
        set_slow(netuid, 0.5);
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            200 * RAO,
            100 * RAO,
            0
        ));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            u64::MAX
        ));
        assert_eq!(books(netuid), (0, Q - buys, 0));
        assert_eq!(alpha_issuance(netuid), issued - buys);
    });
}

#[test]
fn collateral_that_exactly_pays_a_charge_does_not_default_until_the_next() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let slow_price = thin_cover(netuid);
        let one_charge = accrue(value_floor(Q, slow_price), 2_000, 1_800, 0);
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            Q,
            one_charge.owed,
            0
        ));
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

#[test]
fn a_touch_never_defaults_a_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO / 100);
        let opened = position(alice(), netuid).unwrap();
        // 1,700 blocks of interest are more than the collateral, and no charge has run.
        System::set_block_number(1_701);
        let due = accrue(opened.notional(slow(netuid)), 2_000, 1_700, 0).owed;
        assert!(due > opened.collateral);
        System::reset_events();
        assert_ok!(Lending::add_collateral(
            RuntimeOrigin::signed(alice()),
            netuid,
            RAO
        ));
        // The touch took the collateral there was, left the rest due and added the top-up.
        assert_eq!(charges(), vec![(alice(), opened.collateral, 2_000)]);
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, RAO);
        assert_eq!(pos.accrual.due, due - opened.collateral);
        assert_invariants();
        // The scheduled charge then collects what was left due, and the short lives on.
        System::reset_events();
        run_lending_to(1_801);
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.accrual.due, 0);
        assert!(pos.collateral < RAO && pos.collateral > 0);
        assert_invariants();
    });
}

#[test]
fn a_close_with_interest_above_the_collateral_pays_what_the_collateral_holds() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO / 100);
        let opened = position(alice(), netuid).unwrap();
        System::set_block_number(1_701);
        let holder = balance(&alice());
        let cost = Lending::buy_cost(netuid, Q).unwrap();
        // A close is a touch: it charges `min(due, C)` and does not default the short. The
        // buy-back needs a little more than the proceeds hold, so the close is insolvent...
        assert!(cost > opened.proceeds);
        assert_eq!(
            Lending::quote_close_short(&alice(), netuid),
            Err(crate::Error::<Test>::CloseInsolvent.into())
        );
        // ...until the price has fallen enough for the proceeds to pay it.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) * 2));
        let cost = Lending::buy_cost(netuid, Q).unwrap();
        System::reset_events();
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert_eq!(charges(), vec![(alice(), opened.collateral, 2_000)]);
        // Interest beyond the collateral is not taken from the proceeds.
        assert_eq!(balance(&alice()), holder + opened.proceeds - cost);
        assert_invariants();
    });
}

#[test]
fn a_default_whose_pool_cannot_trade_buys_nothing_and_returns_the_proceeds() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_thin(alice(), netuid, RAO / 50);
        let opened = position(alice(), netuid).unwrap();
        let holder = balance(&alice());
        // The pool holds less alpha than the swap's minimum reserve: no buy can execute.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(1_000));
        let issued = alpha_issuance(netuid);
        assert_eq!(Lending::buy_cost(netuid, Q), None);
        System::reset_events();
        run_lending_to(3_601);
        let defaulted = lending_events()
            .into_iter()
            .find(|event| matches!(event, Event::ShortDefaulted { .. }))
            .expect("the short defaulted");
        // The charge did not stall: the short is gone, all of `q` is residual and the TAO the
        // buy-back could not spend is the holder's.
        assert_eq!(
            defaulted,
            Event::ShortDefaulted {
                who: alice(),
                netuid,
                alpha_bought: 0,
                tao_spent: 0,
                residual_alpha: Q,
            }
        );
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, Q, 0));
        assert_eq!(balance(&alice()), holder + opened.proceeds);
        // Nothing was bought, so nothing was burned.
        assert_eq!(alpha_issuance(netuid), issued);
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
        assert_eq!(pos.accrual.last_accrued, 1);
        assert_eq!(Due::<Test>::iter().count(), 1);
        assert_invariants();
    });
}

#[test]
fn the_hook_reports_the_weight_of_the_work_it_ran() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let idle = <() as WeightInfo>::on_initialize_idle();
        // No position: the idle hook.
        assert_eq!(
            Lending::on_initialize(2),
            idle.saturating_add(<() as WeightInfo>::expire_shorts(0))
                .saturating_add(<() as WeightInfo>::charge_due(0))
                .saturating_add(<() as WeightInfo>::collect_due_buckets(0))
        );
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
        // Five charges out of one bucket.
        assert_eq!(
            Lending::on_initialize(1_801),
            idle.saturating_add(<() as WeightInfo>::expire_shorts(0))
                .saturating_add(<() as WeightInfo>::charge_due(5))
                .saturating_add(<() as WeightInfo>::collect_due_buckets(1))
        );
        // Five expiries, and the 64 empty buckets the cursor read on its way to the block.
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
        assert_eq!(
            weight,
            idle.saturating_add(<() as WeightInfo>::expire_shorts(5))
                .saturating_add(<() as WeightInfo>::charge_due(0))
                .saturating_add(<() as WeightInfo>::collect_due_buckets(64))
        );
    });
}

/// A property test of the accrual: random shorts, random moves of the slow price and of the
/// clock. Every charge burns exactly what the model accrues and what the collateral holds,
/// its rate is within the bounds, and the TAO burned is the TAO that left issuance.
#[test]
fn property_every_charge_is_the_model_s_and_is_burned() {
    for seed in 1..=12u64 {
        new_test_ext().execute_with(|| {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let netuid = lending_subnet();
            uncap(netuid);
            let slow_price = thin_cover(netuid);
            let _ = slow_price;
            let count = rng.range(2, 8);
            let holders: Vec<U256> = (0..count).map(trader).collect();
            for who in &holders {
                let q = rng.range(150, 2_000) * RAO;
                let collateral = rng.range(0, 30) * RAO / 10;
                assert_ok!(Lending::open_short(
                    RuntimeOrigin::signed(*who),
                    netuid,
                    q,
                    collateral,
                    0
                ));
                System::set_block_number(System::block_number() + rng.range(0, 40));
            }
            let mut burned_total = 0u64;
            let tao_issued = tao_issuance();
            let pool = pool_tao(netuid);
            for _ in 0..40 {
                // The slow price moves between 0.02 and 5.
                if rng.chance(50) {
                    set_slow(netuid, rng.range(20, 5_000) as f64 / 1_000.0);
                }
                // A model of every open short, taken before the block runs.
                let lending = LendingParamsStore::<Test>::get();
                let slow_now = slow(netuid);
                let before: Vec<_> = holders
                    .iter()
                    .filter_map(|who| position(*who, netuid).map(|pos| (*who, pos)))
                    .collect();
                let target = System::block_number() + rng.range(1, 2_500);
                System::reset_events();
                jump_lending_to(target);
                for (who, burned, rate) in charges() {
                    let (_, pos) = before.iter().find(|(holder, _)| *holder == who).unwrap();
                    let notional = value_floor(pos.q, slow_now);
                    let expected_rate = rate_bps(
                        2_000,
                        lending.rate_cap_bps,
                        u128::from(notional),
                        u128::from(pos.collateral + pos.proceeds),
                    );
                    // Invariant 9.
                    assert_eq!(rate, expected_rate, "seed {seed}");
                    assert!((lending.apr_bps..=lending.rate_cap_bps).contains(&rate));
                    let accrued = accrue(
                        notional,
                        rate,
                        target - pos.accrual.last_accrued,
                        pos.accrual.remainder,
                    );
                    let due = pos.accrual.due + accrued.owed;
                    assert_eq!(burned, due.min(pos.collateral), "seed {seed}");
                    burned_total += burned;
                    // Invariant 8: a short that could not pay is gone.
                    if due > pos.collateral {
                        assert!(position(who, netuid).is_none(), "seed {seed}");
                    }
                }
                // Invariant 7.
                assert_eq!(tao_issuance(), tao_issued - burned_total, "seed {seed}");
                assert_invariants();
            }
            // Interest never reached the pool: it only moved by the defaults' buy-backs.
            let defaults = lending_events()
                .iter()
                .filter(|event| matches!(event, Event::ShortDefaulted { .. }))
                .count();
            if defaults == 0 && holders.iter().all(|who| position(*who, netuid).is_some()) {
                assert_eq!(pool_tao(netuid), pool);
            }
        });
    }
}
