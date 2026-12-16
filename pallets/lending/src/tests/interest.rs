//! Interest: the rate, the accrual per block on the opening TAO value `P`, the charge once
//! in every window, all in the block the draw picks, and the default (spec sections 7 and 8;
//! invariants 6 to 9).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_ok, traits::Hooks};
use pallet_subtensor::{SubnetAlphaIn, SubtokenEnabled, TotalTaoBurned};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::types::{ShortKind, Side};
use crate::{
    DebtIndexes, Event, LendingParamsStore, ShortParamsStore, TotalPositions, WeightInfo,
    math::{DebtSums, accrue, accrue_at_cap, rate_bps, value_floor},
    params::{LendingParams, ShortParams},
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
// Interest of a short (decision of 2026-12-07): the TAO is taken from the collateral in
// custody, and from nothing else, and is burned. It leaves total issuance. The pool is
// not touched: no TAO goes into it and no alpha leaves it. The debt of the short is not
// lowered by it.
#[test]
fn interest_is_charged_every_interval_and_burned_as_tao() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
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
            // Every block since the charge before, on the opening TAO value `P`, at the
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
            // Invariant 7. Default Burn mode: Balances TI falls; Subtensor TI stays;
            // TotalTaoBurned tracks the burned interest.
            assert_eq!(tao_issuance(), tao_issued - total);
            assert_eq!(subtensor_issuance(), subtensor_issued);
            assert_eq!(TotalTaoBurned::<Test>::get(), TaoBalance::from(total));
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
        // The eight charges are every block since the open, once: 20% a year on the opening
        // TAO value `P` (about 100 TAO of proceeds).
        let debt = opened.opening_tao();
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
        uncap(netuid);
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
        uncap(netuid);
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
        uncap(netuid);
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
        let before_charge: Vec<_> = holders
            .iter()
            .map(|who| (*who, position(*who, netuid).unwrap()))
            .collect();
        assert_eq!(before_charge[0].1.charge_by, 3_599);
        // The hook first runs at the last block of the window: all ten fire there and all
        // ten are charged there.
        System::reset_events();
        jump_lending_to(3_599);
        let now = charges();
        assert_eq!(now.len(), 10);
        let mut charged = Vec::new();
        for (who, paid, _) in now {
            // Each short has its own opening TAO (later opens sold into a thinner pool).
            let pos = before_charge
                .iter()
                .find(|(holder, _)| *holder == who)
                .map(|(_, pos)| *pos)
                .unwrap();
            let flat = flat_interest(&pos, netuid, 2_000, 3_598).owed;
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
fn the_rate_uses_short_slow_price_not_live_spot() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Full-pool share so util-scaling is a no-op; this test is about the stretch.
        uncap(netuid);
        open_standard(alice(), netuid);
        // Seed ShortSlowPrice through the block hook before checking mid-block spot moves.
        step_lending(1);
        let pos = position(alice(), netuid).unwrap();
        let held = pos.holdings();
        let seeded = crate::ShortSlowPrice::<Test>::get(netuid).expect("slow price seeded");
        let base_view = Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        assert_eq!(base_view, pos.rate_bps(2_000, 20_000, seeded));
        // Mid-block live spot does not move ShortSlowPrice: the view stays put.
        set_spot(netuid, 40.0);
        assert_eq!(crate::ShortSlowPrice::<Test>::get(netuid), Some(seeded));
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            base_view
        );
        // Pin the slow cover price so q * ShortSlowPrice = 2 * (C + P): twice the base rate.
        let mark = held.saturating_mul(2);
        let slow =
            crate::math::Price::from_bits((u128::from(mark) << 64) / u128::from(pos.q.max(1)));
        crate::ShortSlowPrice::<Test>::insert(netuid, slow);
        let view = Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        assert_eq!(
            view,
            rate_bps(2_000, 20_000, u128::from(pos.notional(slow)), held)
        );
        assert!(view.abs_diff(4_000) <= 1, "{view}");
        // Dump live spot: the view still follows ShortSlowPrice.
        set_spot(netuid, 0.01);
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            view
        );
        assert_invariants();
    });
}

#[test]
fn at_the_cap_a_year_of_interest_is_twice_the_opening_tao() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        // Flat 100%: measured yield equals the cap, so base = min(y, cap) = cap and every
        // short pays that rate on opening TAO (apr_bps is unused for shorts).
        set_lending(|params| {
            params.apr_bps = 10_000;
            params.rate_cap_bps = 10_000;
        });
        set_measured_yield(netuid, 10_000);
        let before = position(alice(), netuid).unwrap();
        let debt = before.opening_tao();
        let at = short_charge_block(alice(), netuid);
        let blocks = at - 1;
        let at_the_cap = flat_interest(&before, netuid, 10_000, blocks).owed;
        System::reset_events();
        run_lending_to(at);
        let (_, burned, rate) = charges()[0];
        assert_eq!(rate, 10_000);
        // 100% a year on opening TAO for the blocks since the open.
        assert_eq!(burned, at_the_cap);
        let by_hand = u128::from(debt) * 10_000 * u128::from(blocks) / (10_000 * 2_628_000);
        assert!(
            u128::from(burned).abs_diff(by_hand) <= 2,
            "{burned} {by_hand}"
        );
        // A crushed spot does not change the rate.
        set_spot(netuid, 0.000_1);
        assert_eq!(
            Lending::position_view(&alice(), netuid).unwrap().rate_bps,
            10_000
        );
        assert_invariants();
    });
}

// A sustained pump that pushes ShortSlowPrice above holdings/q raises interest above the
// base rate on opening TAO `P`.
#[test]
fn a_pump_raises_short_interest_via_slow_price() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        open_standard(alice(), netuid);
        leave_collateral(alice(), netuid, 20 * RAO);
        let at = short_charge_block(alice(), netuid);
        let before = position(alice(), netuid).unwrap();
        let flat = flat_interest(&before, netuid, 2_000, at - 1).owed;
        // Force an underwater slow price for the whole accrual window.
        let held = before.holdings();
        let slow = crate::math::Price::from_bits(
            (u128::from(held.saturating_mul(3)) << 64) / u128::from(before.q.max(1)),
        );
        crate::ShortSlowPrice::<Test>::insert(netuid, slow);
        let mut sums = DebtSums::default();
        sums.step(2_000, 20_000, at - 1, slow);
        let pumped =
            crate::math::accrue(before.opening_tao(), before.q, before.holdings(), &sums, 0).owed;
        assert!(pumped > flat, "pumped {pumped} flat {flat}");
        assert!(pumped.abs_diff(flat.saturating_mul(3)) <= flat / 50 + 2);
    });
}

#[test]
fn a_crush_keeps_interest_anchored_to_opening_tao() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let opening_tao = opened.opening_tao();
        assert!(opening_tao > 50 * RAO);
        let at = short_charge_block(alice(), netuid);
        let blocks = at - 1;
        // Crush the subnet's spot after open: a large dump that would have nearly wiped
        // spot-based interest under the old rule.
        System::reset_events();
        run_lending_to(2);
        set_spot(netuid, 0.000_1);
        assert!(value_floor(Q, spot(netuid)) < opening_tao / 100);
        run_lending_to(at);
        let charged = charges();
        assert_eq!(charged.len(), 1);
        assert_eq!(charged[0].2, 2_000);
        let burned = charged[0].1;
        let expected = u128::from(opening_tao) * 2_000 * u128::from(blocks) / (10_000 * 2_628_000);
        assert!(
            u128::from(burned).abs_diff(expected) <= 2,
            "burned {burned}, expected {expected}, opening_tao {opening_tao}"
        );
        // Spot-based interest on the crushed price would be far below opening TAO interest.
        let at_crushed_spot = u128::from(value_floor(Q, spot(netuid))) * 2_000 * u128::from(blocks)
            / (10_000 * 2_628_000);
        assert!(u128::from(burned) > at_crushed_spot.saturating_mul(50));
        assert_invariants();
    });
}

// Short base is `min(y_measured, cap)` with no APR floor. Measured yield is seeded in
// `lending_subnet`; changing it moves the floor and the util-scaled market rate.
#[test]
fn the_short_base_rate_follows_measured_yield_without_an_apr_floor() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        open_standard(alice(), netuid);
        let floor = |netuid| Lending::base_rate_bps(netuid, &LendingParamsStore::<Test>::get());
        let market = |netuid| Lending::market_view(netuid).unwrap().base_rate_bps;
        let y = |netuid| Lending::short_staker_yield_bps(netuid);
        // Seeded at 2_000 by lending_subnet; APR no longer floors the base.
        assert_eq!(y(netuid), 2_000);
        assert_eq!(floor(netuid), 2_000);
        assert_eq!(market(netuid), 2_000);

        set_measured_yield(netuid, 2_566);
        assert_eq!(y(netuid), 2_566);
        assert_eq!(floor(netuid), 2_566);
        assert_eq!(market(netuid), 2_566);
        assert_eq!(
            Lending::market_view(netuid).unwrap().staker_yield_bps,
            2_566
        );

        System::reset_events();
        run_lending_to(short_charge_block(alice(), netuid));
        assert_eq!(charges()[0].2, 2_566);

        // Zero measured yield → base 0 (APR does not catch it).
        set_measured_yield(netuid, 0);
        assert_eq!(y(netuid), 0);
        assert_eq!(floor(netuid), 0);
        assert_eq!(market(netuid), 0);

        // Cap clamps the base.
        set_lending(|params| params.rate_cap_bps = 5_000);
        set_measured_yield(netuid, 19_200);
        assert_eq!(y(netuid), 19_200);
        assert_eq!(floor(netuid), 5_000);
        assert_eq!(market(netuid), 5_000);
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
        uncap(netuid);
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
        // Settle averages track while trading; SubtokenEnabled off freezes further steps
        // but the seeded snapshot is what dissolution reads.
        let expected_price =
            crate::ShortSettlePrice::<Test>::get(netuid).unwrap_or_else(|| spot(netuid));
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
// `q` with TAO to spare, that TAO goes into the pool up to `P` (what the open removed).
// Collateral was already exhausted as interest, so restored = removed and there is no
// squeeze burn. The holder's balance does not move.
#[test]
fn a_default_that_buys_back_all_of_q_puts_the_spare_proceeds_into_the_pool() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        let pool_before_open = pool_tao(netuid);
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
        // Invariant 7: the interest is burned, and no other TAO (restored = P = removed).
        // The pool gained the buy-back's TAO and the spare proceeds: all the proceeds.
        // No fee went to the block author. Pool ends at or below its pre-open TAO.
        assert_eq!(alpha_issuance(netuid), issued.0 - Q);
        assert_eq!(tao_issuance(), issued.1 - last);
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
        assert_eq!(pool_tao(netuid), pool + tao_spent + tao_to_pool);
        assert_eq!(pool_tao(netuid), pool + opened.proceeds);
        assert!(pool_tao(netuid) <= pool_before_open);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::ShortSqueezeBurned { .. }))
        );
        assert_invariants();
    });
}

#[test]
fn an_underwater_default_burns_what_the_proceeds_buy_and_leaves_the_rest_residual() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        let pool_before_open = pool_tao(netuid);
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
        // Interest is on opening TAO at the base rate: leave less collateral than one
        // charge so the charge defaults the short.
        let at = short_charge_block(alice(), netuid);
        let due = flat_interest(&opened, netuid, 2_000, at - 1).owed;
        leave_collateral(alice(), netuid, due / 2);
        let collateral = position(alice(), netuid).unwrap().collateral;
        let holder = balance(&alice());
        let pool = pool_tao(netuid);
        let tao_issued = tao_issuance();
        let author = balance(&U256::from(BLOCK_AUTHOR));
        System::reset_events();
        run_lending_to(at);

        let Event::ShortDefaulted {
            alpha_bought,
            tao_spent,
            tao_to_pool,
            residual_alpha,
            residual_burned,
            ..
        } = last_event()
        else {
            panic!("{:?}", last_event());
        };
        // All the proceeds were spent in the one buy. The unbought rest was burned from
        // the alpha reserve (enough headroom above the swap minimum). The buy is the one
        // priced before: the interest of the same block did not move the pool.
        assert_eq!((tao_spent, tao_to_pool), (opened.proceeds, 0));
        assert_eq!(alpha_bought, buys);
        assert!(alpha_bought < Q);
        assert_eq!(residual_burned, Q - alpha_bought);
        assert_eq!(residual_alpha, 0);
        assert!(position(alice(), netuid).is_none());
        // Nothing left on the residual book: the reserve took the whole unbought amount.
        assert_eq!(books(netuid), (0, 0, 0));
        // Issuance fell by the alpha bought and the residual burned from the reserve.
        assert_eq!(
            alpha_issuance(netuid),
            issued - alpha_bought - residual_burned
        );
        // The holder gets nothing back.
        assert_eq!(balance(&alice()), holder);
        // The pool gained all the proceeds, and nothing else: the collateral was burned
        // as interest (C exhausted → restored = P = removed, no squeeze). A trade the
        // chain makes pays no fee: the block author got nothing. Pool ≤ pre-open TAO.
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
        assert_eq!(pool_tao(netuid), pool + opened.proceeds);
        assert!(pool_tao(netuid) <= pool_before_open);
        assert_eq!(tao_issuance(), tao_issued - collateral);
        assert!(
            !lending_events()
                .iter()
                .any(|e| matches!(e, Event::ShortSqueezeBurned { .. }))
        );
        assert_invariants();
        // A later open and close still leaves the residual book empty.
        thin_cover();
        open_min(bob(), netuid, 200 * RAO);
        let before_bob = alpha_issuance(netuid);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            u64::MAX
        ));
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(alpha_issuance(netuid), before_bob - 200 * RAO);
    });
}

// The residual burn never drains the pool below the swap minimum that keeps quoting.
#[test]
fn residual_burn_stops_at_the_swap_minimum_reserve() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let min = u64::from(SwapMinimumReserve::get());
        let headroom = 250_000u64;
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(min + headroom));
        let issued = alpha_issuance(netuid);
        let asked = headroom.saturating_mul(4);
        let burned = Lending::burn_minted_residual(netuid, asked);
        assert_eq!(burned, headroom);
        assert_eq!(pool_alpha(netuid), min);
        assert_eq!(alpha_issuance(netuid), issued - headroom);
        // A second burn finds no headroom left.
        assert_eq!(Lending::burn_minted_residual(netuid, asked), 0);
        assert_eq!(pool_alpha(netuid), min);
        assert_eq!(alpha_issuance(netuid), issued - headroom);
    });
}

#[test]
fn collateral_that_exactly_pays_a_charge_does_not_default_until_the_next() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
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
        uncap(netuid);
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
        let at = short_charge_block(alice(), netuid);
        let due = flat_interest(&opened, netuid, 2_000, at - 1).owed;
        leave_collateral(alice(), netuid, due / 2);
        let collateral = position(alice(), netuid).unwrap().collateral;
        let issued = (alpha_issuance(netuid), tao_issuance());
        let pool = pool_tao(netuid);
        assert_eq!(Lending::buy_cost(netuid, Q, Fee::None), None);
        System::reset_events();
        run_lending_to(at);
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
                // Reserve sits below the swap minimum, so none of `q` can be burned from it.
                residual_alpha: Q,
                residual_burned: 0,
            }
        );
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, Q, 0));
        assert_eq!(balance(&alice()), holder);
        assert_eq!(balance(&custody_account), 0);
        // The pool has the proceeds. The collateral was burned as the interest of the
        // same charge, which needs no trade.
        assert_eq!(pool_tao(netuid), pool + opened.proceeds);
        // Nothing was bought and the reserve floor blocked a residual burn; the TAO burned
        // is the interest.
        assert_eq!(
            (alpha_issuance(netuid), tao_issuance()),
            (issued.0, issued.1 - collateral)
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
        // The idle hook, the always-on slow cover price walk, and the record of the one
        // subnet's pool at the start of the block.
        let idle = <() as WeightInfo>::on_initialize_idle()
            .saturating_add(Lending::short_slow_price_update_weight(1))
            .saturating_add(Lending::block_start_weight(1));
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
        // No position: the idle hook, settle averages for the trading subnet, and the
        // reads that find the schedule empty.
        let settle = Lending::update_short_settle_prices();
        assert_eq!(
            Lending::on_initialize(2),
            idle.saturating_add(Lending::schedule_reads_weight(3))
                .saturating_add(settle)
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
        // A charge of a short is weighed as a charge that may default. An end of a short
        // is weighed as the heavier of a full close and a force-settle default.
        assert_eq!(
            Lending::short_charges_weight(5),
            <() as WeightInfo>::charge_due(5)
        );
        assert_eq!(
            Lending::short_expiries_weight(5),
            <() as WeightInfo>::expire_shorts(5)
                .max(<() as WeightInfo>::expire_shorts_underwater(5))
        );
        // The last block of the window of the five charges: the one debt index of the
        // subnet, and the five charges. Settle-average weight sits in the schedule-read
        // slack of `walks` (same as when settle only ran for subnets with open books).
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
        let settle = Lending::update_short_settle_prices();
        assert_eq!(
            Lending::on_initialize(last + 1),
            idle.saturating_add(Lending::schedule_reads_weight(3))
                .saturating_add(settle)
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
/// the short owes on its opening TAO over the blocks since its last accrual by those sums,
/// and what the collateral holds; that amount is between the base-rate and the cap amounts
/// of the same blocks; the interest leaves total issuance, to the rao; and the pool gets
/// none of it. A default / past-end force settle may also burn squeeze excess above what
/// the open removed. Stretch follows ShortSlowPrice, not a mid-block live spot dump.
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
                    jump_lending_to(System::block_number() + gap);
                    let price = Lending::short_interest_price(netuid);
                    model.step(2_000, lending.rate_cap_bps, gap, price);
                }
            }
            let mut burned_total = 0u64;
            let mut squeeze_total = 0u64;
            let tao_issued = tao_issuance();
            let pool = pool_tao(netuid);
            let mut defaulted = false;
            for _ in 0..40 {
                // Spot may move: stretch follows ShortSlowPrice, not the mid-block dump.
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
                System::reset_events();
                jump_lending_to(System::block_number() + blocks);
                let price = Lending::short_interest_price(netuid);
                model.step(2_000, lending.rate_cap_bps, blocks, price);
                // The index is the model: it stretches with ShortSlowPrice of the step.
                if let Some(index) = DebtIndexes::<Test>::get(netuid) {
                    assert_eq!(index.sums, model, "seed {seed}");
                }
                // A charge makes no trade, so it does not move the price. A default buys
                // alpha back, which moves the price for the charges after it in the block.
                for event in lending_events() {
                    match event {
                        Event::InterestCharged {
                            who,
                            tao,
                            rate_bps: charged_rate,
                            ..
                        } => {
                            let (_, pos) =
                                before.iter().find(|(holder, _)| *holder == who).unwrap();
                            let debt = pos.opening_tao();
                            let expected_rate = rate_bps(
                                2_000,
                                lending.rate_cap_bps,
                                u128::from(pos.notional(price)),
                                pos.holdings(),
                            );
                            assert_eq!(charged_rate, expected_rate, "seed {seed}");
                            assert!(
                                (lending.apr_bps..=lending.rate_cap_bps).contains(&charged_rate)
                            );
                            let window = model.since(&pos.accrual.seen);
                            let accrued =
                                accrue(debt, pos.q, pos.holdings(), &window, pos.accrual.remainder);
                            // Never below the base rate on every block, never above the cap.
                            let at_base =
                                accrue(debt, 0, u128::MAX, &window, pos.accrual.remainder);
                            let at_cap = accrue_at_cap(debt, &window, pos.accrual.remainder);
                            assert!(at_base.owed <= accrued.owed && accrued.owed <= at_cap.owed);
                            let due = pos.accrual.due + accrued.owed;
                            assert_eq!(tao, due.min(pos.collateral), "seed {seed}");
                            burned_total += tao;
                            // Invariant 8: a short that could not pay is gone.
                            if due > pos.collateral {
                                assert!(position(who, netuid).is_none(), "seed {seed}");
                            }
                        }
                        Event::ShortSqueezeBurned { tao, .. } => {
                            squeeze_total += tao;
                        }
                        Event::ShortDefaulted { .. } => {}
                        _ => {}
                    }
                }
                // Invariant 7: interest and any default squeeze excess leave issuance.
                assert_eq!(
                    tao_issuance(),
                    tao_issued - burned_total - squeeze_total,
                    "seed {seed}"
                );
                defaulted |= lending_events()
                    .iter()
                    .any(|event| matches!(event, Event::ShortDefaulted { .. }));
                assert_invariants();
            }
            // None of the interest is in the pool: the pool's TAO only moves by the
            // defaults' buy-backs (and their squeeze burns).
            assert!(burned_total > 0, "seed {seed}");
            if !defaulted {
                assert_eq!(pool_tao(netuid), pool, "seed {seed}");
            }
        });
    }
}

/// Past-end charge path (pre-v8 overdue left open): try a normal full close first.
fn set_short_duration(blocks: u32) {
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        ShortParams {
            max_short_duration_blocks: blocks,
            ..ShortParamsStore::<Test>::get()
        }
    ));
}

/// Jump past the short's end window without running expiry hooks (end-lane orphan).
fn jump_past_end_without_expiry(opened_at: u64) -> u64 {
    set_short_duration(7_200);
    let ends = Lending::ends_by(Side::Short, opened_at);
    System::set_block_number(ends + 1);
    ends + 1
}

#[test]
fn overdue_charge_closes_normally_when_fillable_and_refunds() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        open_standard(alice(), netuid);
        let before = position(alice(), netuid).unwrap();
        let holder_before = balance(&alice());
        let now = jump_past_end_without_expiry(before.opened_at);
        assert!(position(alice(), netuid).is_some());

        System::reset_events();
        let lending = LendingParamsStore::<Test>::get();
        let (defaulted, _) = Lending::charge_due(netuid, &alice(), now, &lending);

        assert!(!defaulted, "fillable overdue short must close, not default");
        assert!(position(alice(), netuid).is_none());
        let events = lending_events();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::ShortExpired { who, refund, .. } if *who == alice() && *refund > 0)),
            "expected ShortExpired with refund: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::ShortDefaulted { .. })),
            "must not default: {events:?}"
        );
        assert!(balance(&alice()) > holder_before);
        // Interest settled once (inside do_close_short), not twice.
        let interest_events = charges();
        assert!(
            interest_events.len() <= 1,
            "no double interest: {interest_events:?}"
        );
        assert_invariants();
    });
}

#[test]
fn overdue_charge_defaults_only_when_close_cannot_fill() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        open_standard(alice(), netuid);
        // Pump price so P+C cannot buy q back (same shape as underwater expiry tests).
        let alpha = pool_alpha(netuid);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 6));
        let before = position(alice(), netuid).unwrap();
        let now = jump_past_end_without_expiry(before.opened_at);
        let interest = flat_interest(
            &position(alice(), netuid).unwrap(),
            netuid,
            2_000,
            now.saturating_sub(before.opened_at),
        )
        .owed;
        let funds = before.proceeds + before.collateral - interest;
        assert!(Lending::buy_cost(netuid, Q, Fee::None).unwrap() > funds);

        System::reset_events();
        let lending = LendingParamsStore::<Test>::get();
        let (defaulted, _) = Lending::charge_due(netuid, &alice(), now, &lending);

        assert!(defaulted);
        assert!(position(alice(), netuid).is_none());
        let events = lending_events();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::ShortDefaulted { who, .. } if *who == alice())),
            "expected ShortDefaulted: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::ShortExpired { .. })),
            "must not emit ShortExpired on failed fill: {events:?}"
        );
        let interest_events = charges();
        assert_eq!(
            interest_events.len(),
            1,
            "force_settle settles interest once: {interest_events:?}"
        );
        assert_invariants();
    });
}
