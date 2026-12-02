//! The interest of a long and its two top-ups (`SPEC-longs.md` sections 6 and 7; invariants
//! 6 to 8): the base rate on the lifted TAO, the utilisation read from the sale value of the
//! collateral, the burn, the charge grid and the budget longs share with shorts.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok, traits::Hooks};
use pallet_subtensor::{SubnetAlphaOutEmission, SubnetTAO};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Due, Error, Event, LendingParamsStore, LongParamsStore, NextDue, TotalPositions,
    WeightInfo,
    math::{RATE_DEN, RateSums, accrue_long, rate_bps},
    params::{LendingParams, LongParams, WorkBudgets},
};

/// The `LongInterestCharged` events since the last reset: holder, TAO burned and rate.
fn long_charges() -> Vec<(U256, u64, u32)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::LongInterestCharged {
                who,
                burned,
                rate_bps,
                ..
            } => Some((who, burned, rate_bps)),
            _ => None,
        })
        .collect()
}

/// The interest of `lifted` TAO over `blocks` blocks at `bps` a year, rounded down.
fn interest_at(lifted: u64, bps: u32, blocks: u64) -> u64 {
    (u128::from(lifted) * u128::from(bps) * u128::from(blocks) / RATE_DEN) as u64
}

fn top_up_interest(
    who: U256,
    netuid: NetUid,
    amount: u64,
) -> frame_support::dispatch::DispatchResult {
    Lending::add_long_interest(RuntimeOrigin::signed(who), netuid, amount)
}

fn top_up_collateral(
    who: U256,
    netuid: NetUid,
    amount: u64,
) -> frame_support::dispatch::DispatchResult {
    Lending::add_long_collateral(RuntimeOrigin::signed(who), netuid, amount, long_hotkey())
}

/// Opens a long for `who` whose collateral covers its lift once and no more: the least
/// collateral whose sale pays `LIFT`.
fn open_thin_long(who: U256, netuid: NetUid) {
    assert_ok!(Lending::set_long_params(
        RuntimeOrigin::root(),
        LongParams {
            cover_bps: 10_000,
            ..LongParamsStore::<Test>::get()
        }
    ));
    let (mut low, mut high) = (0u64, START_STAKE);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if sale(netuid, mid) >= LIFT {
            high = mid;
        } else {
            low = mid;
        }
    }
    assert_ok!(open_long(who, netuid, LIFT, high, LONG_INTEREST));
}

#[test]
fn a_long_pays_the_base_rate_on_its_lifted_tao_and_the_interest_is_burned() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        let held = balance(&alice());
        let issued = tao_issuance();
        let counted = subtensor_issuance();
        let (pool, pool_a) = (pool_tao(netuid), pool_alpha(netuid));
        System::reset_events();

        // Nothing is charged before the first grid block.
        run_lending_to(1_800);
        assert!(lending_events().is_empty());
        assert_eq!(long(alice(), netuid), Some(opened.clone()));

        run_lending_to(1_801);
        // 20% a year on 100 TAO for 1,800 blocks.
        let owed = interest_at(LIFT, 2_000, 1_800);
        assert_eq!(owed, 13_698_630);
        assert_eq!(flat_long_interest(&opened, netuid, 2_000, 1_800).owed, owed);
        assert_eq!(long_charges(), vec![(alice(), owed, 2_000)]);
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(pos.interest, LONG_INTEREST - owed);
        assert_eq!(pos.accrual.due, 0);
        assert_eq!(pos.accrual.seen, flat_rates(2_000, 1_800));
        assert_eq!(balance(&long_custody(alice(), netuid)), pos.interest);
        // Invariant 6: the interest is burned. It left total issuance, and no pool and no
        // account was credited.
        assert_eq!(tao_issuance(), issued - owed);
        assert_eq!(subtensor_issuance(), counted - owed);
        assert_eq!((pool_tao(netuid), pool_alpha(netuid)), (pool, pool_a));
        assert_eq!(balance(&alice()), held);
        // The next charge is one interval on.
        assert_eq!(pos.charge_at, 3_601);
        assert!(Due::<Test>::contains_key(
            3_601,
            (Side::Long, netuid, alice())
        ));
        assert_eq!(pos.lifted_tao, LIFT);
        assert_eq!(pos.collateral, LONG_COLLATERAL);
        assert_invariants();

        // The second charge is the same: the carried fraction of a rao adds up.
        System::reset_events();
        run_lending_to(3_601);
        let both = interest_at(LIFT, 2_000, 3_600);
        assert_eq!(long_charges(), vec![(alice(), both - owed, 2_000)]);
        assert_invariants();
    });
}

#[test]
fn the_interest_is_on_the_lifted_tao_whatever_the_price_does_above_the_debt() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        // The price quadruples for half the interval, then halves from where it started.
        run_lending_to(600);
        set_spot(netuid, 0.4);
        run_lending_to(1_500);
        set_spot(netuid, 0.05);
        // The collateral still sells for more than the long owes: the utilisation is
        // below one and the rate is the base rate.
        assert!(sale(netuid, LONG_COLLATERAL) > LIFT + RAO);
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(
            long_charges(),
            vec![(alice(), interest_at(LIFT, 2_000, 1_800), 2_000)]
        );
        assert_invariants();
    });
}

#[test]
fn the_rate_rises_when_the_collateral_sells_for_less_than_the_long_owes() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        // The price falls to a third: the collateral now sells for about a third of the
        // lifted TAO.
        run_lending_to(100);
        set_spot(netuid, 0.033);
        let sale_now = sale(netuid, opened.collateral);
        assert!(sale_now < LIFT / 2 && sale_now > LIFT / 4);
        System::reset_events();
        run_lending_to(1_801);

        let window = flat_rates(2_000, 1_800);
        let model = accrue_long(LIFT, 0, sale_now, &window, 0);
        let base = interest_at(LIFT, 2_000, 1_800);
        let cap = interest_at(LIFT, 20_000, 1_800);
        // `base * u`: between the base-rate and the cap amounts, and about `L / sale(A)`
        // times the base-rate amount.
        assert!(model.owed > 2 * base && model.owed < cap);
        let ratio = model.owed as f64 / base as f64;
        let utilisation = LIFT as f64 / sale_now as f64;
        assert!(
            (ratio / utilisation - 1.0).abs() < 1e-3,
            "{ratio} {utilisation}"
        );
        // The rate the event reports is the rate at the charge, before it.
        let rate = rate_bps(2_000, 20_000, u128::from(LIFT), u128::from(sale_now));
        assert!(rate > 4_000 && rate < 8_000);
        assert_eq!(long_charges(), vec![(alice(), model.owed, rate)]);
        // Invariant 8: `apr <= base <= rate <= cap`.
        assert!((2_000..=20_000).contains(&rate));
        assert_invariants();
    });
}

#[test]
fn the_rate_is_capped_and_a_sale_value_of_zero_pays_the_cap() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid);
        open_thin_long(bob(), netuid);
        let cap = interest_at(LIFT, 20_000, 1_800);
        assert!(cap >= 10 * interest_at(LIFT, 2_000, 1_800));
        // The price falls a hundredfold: `base * u` would be far above the cap.
        set_spot(netuid, 0.001);
        assert!(sale(netuid, long(alice(), netuid).unwrap().collateral) < LIFT / 50);
        System::reset_events();
        run_lending_to(1_801);
        let mut charged = long_charges();
        charged.sort();
        assert_eq!(charged, vec![(alice(), cap, 20_000), (bob(), cap, 20_000)]);

        // A pool that cannot be sold into at all values the collateral at zero.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
        assert_eq!(sale(netuid, long(alice(), netuid).unwrap().collateral), 0);
        System::reset_events();
        run_lending_to(3_601);
        let both = interest_at(LIFT, 20_000, 3_600);
        for (_, burned, rate) in long_charges() {
            assert_eq!((burned, rate), (both - cap, 20_000));
        }
        assert_eq!(long_charges().len(), 2);
        // Restore the pool the subnet account still backs, for the invariant check.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(POOL_TAO - 2 * LIFT));
        assert_invariants();
    });
}

#[test]
fn the_base_rate_follows_the_staker_yield_block_by_block() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        // For 600 blocks the subnet emits to its stakers: their yield, plus the margin, is
        // above the APR, and it is the base rate.
        run_lending_to(1_000);
        let market = || Lending::market_view(netuid).unwrap();
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(300_000_000u64));
        let high = market().base_rate_bps;
        assert_eq!(market().long_base_rate_bps, high);
        assert_eq!(high, market().staker_yield_bps + 500);
        assert!(high > 2_000 && high < 20_000, "{high}");
        run_lending_to(1_600);
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(0));
        assert_eq!(market().base_rate_bps, 2_000);
        System::reset_events();
        run_lending_to(1_801);

        // 1,200 blocks at 20% and 600 at the higher base rate, each block in full.
        let mut window = RateSums::default();
        window.step(2_000, 20_000, 999);
        window.step(high, 20_000, 600);
        window.step(2_000, 20_000, 201);
        assert_eq!(DebtIndexes::<Test>::get(netuid).unwrap().rates, window);
        let owed = accrue_long(LIFT, 0, sale(netuid, LONG_COLLATERAL), &window, 0).owed;
        assert!(owed > interest_at(LIFT, 2_000, 1_800));
        // The event reports the rate at the charge block.
        assert_eq!(long_charges(), vec![(alice(), owed, 2_000)]);
        assert_invariants();
    });
}

#[test]
fn an_interest_top_up_adds_first_and_then_settles_the_accrued_interest() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // No interest balance at the open.
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        run_lending_to(901);
        let accrued = interest_at(LIFT, 2_000, 900);
        let held = balance(&alice());
        let issued = tao_issuance();
        System::reset_events();
        assert_ok!(top_up_interest(alice(), netuid, RAO));
        // The top-up paid the interest that had accrued: the amount was added first.
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: accrued,
                    rate_bps: 2_000,
                },
                Event::LongInterestAdded {
                    who: alice(),
                    netuid,
                    amount: RAO,
                },
            ]
        );
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(pos.interest, RAO - accrued);
        assert_eq!(pos.accrual.due, 0);
        assert_eq!(balance(&alice()), held - RAO);
        assert_eq!(tao_issuance(), issued - accrued);
        // A touch does not move the charge grid.
        assert_eq!(pos.charge_at, 1_801);
        // The scheduled charge takes the rest of the interval.
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(
            long_charges(),
            vec![(alice(), interest_at(LIFT, 2_000, 1_800) - accrued, 2_000)]
        );
        assert_invariants();
    });
}

#[test]
fn a_top_up_that_is_too_small_is_burned_and_leaves_interest_due() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        run_lending_to(901);
        let accrued = interest_at(LIFT, 2_000, 900);
        let small = 1_000;
        assert!(small < accrued);
        System::reset_events();
        assert_ok!(top_up_interest(alice(), netuid, small));
        // All of it paid interest; the rest is still due. A touch never defaults a long.
        assert_eq!(long_charges(), vec![(alice(), small, 2_000)]);
        let pos = long(alice(), netuid).unwrap();
        assert_eq!((pos.interest, pos.accrual.due), (0, accrued - small));
        assert_eq!(balance(&long_custody(alice(), netuid)), 0);
        assert_invariants();
        // A second top-up pays what is due first and keeps the rest.
        assert_ok!(top_up_interest(alice(), netuid, RAO));
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(
            (pos.interest, pos.accrual.due),
            (RAO - (accrued - small), 0)
        );
        assert_invariants();
    });
}

#[test]
fn an_interest_top_up_is_refused_when_it_cannot_be_made() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_noop!(
            top_up_interest(alice(), netuid, RAO),
            Error::<Test>::NoPosition
        );
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        // A long is not a short: the calls of one do not reach the other.
        assert_noop!(
            Lending::add_collateral(RuntimeOrigin::signed(alice()), netuid, RAO),
            Error::<Test>::NoPosition
        );
        assert_noop!(
            top_up_interest(alice(), netuid, 0),
            Error::<Test>::InvalidAmount
        );
        // An empty custody cannot hold less than the existential deposit.
        assert_noop!(
            top_up_interest(alice(), netuid, EXISTENTIAL_DEPOSIT - 1),
            Error::<Test>::InvalidAmount
        );
        let held = balance(&alice());
        assert_noop!(
            top_up_interest(alice(), netuid, held),
            Error::<Test>::InsufficientBalance
        );
        assert_ok!(top_up_interest(alice(), netuid, EXISTENTIAL_DEPOSIT));
        // Once custody is alive, any amount adds to it.
        assert_ok!(top_up_interest(alice(), netuid, 1));
        assert_eq!(
            long(alice(), netuid).unwrap().interest,
            EXISTENTIAL_DEPOSIT + 1
        );
        assert_noop!(
            top_up_interest(alice(), netuid, u64::MAX),
            Error::<Test>::Overflow
        );
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_noop!(
            top_up_interest(alice(), netuid, RAO),
            Error::<Test>::DissolutionInProgress
        );
        assert_noop!(
            top_up_collateral(alice(), netuid, RAO),
            Error::<Test>::DissolutionInProgress
        );
    });
}

#[test]
fn a_collateral_top_up_adds_alpha_from_stake_and_settles_no_interest() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_noop!(
            top_up_collateral(alice(), netuid, RAO),
            Error::<Test>::NoPosition
        );
        open_standard_long(alice(), netuid);
        run_lending_to(901);
        let before = long(alice(), netuid).unwrap();
        let staked = stake(alice(), netuid);
        let (issued, outside, pool_a) = (
            alpha_issuance(netuid),
            alpha_out(netuid),
            pool_alpha(netuid),
        );
        let tao = tao_issuance();
        System::reset_events();
        assert_ok!(top_up_collateral(alice(), netuid, 750 * RAO));
        assert_eq!(
            lending_events(),
            vec![Event::LongCollateralAdded {
                who: alice(),
                netuid,
                amount: 750 * RAO,
            }]
        );
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, LONG_COLLATERAL + 750 * RAO);
        // Nothing else of the position moved: no interest was settled.
        assert_eq!(
            (pos.interest, pos.accrual, pos.charge_at),
            (before.interest, before.accrual, before.charge_at)
        );
        assert_eq!(tao_issuance(), tao);
        assert_eq!(stake(alice(), netuid), staked - 750 * RAO);
        // The alpha left stake and stayed outside the pool, in issuance.
        assert_eq!(
            (
                alpha_issuance(netuid),
                alpha_out(netuid),
                pool_alpha(netuid)
            ),
            (issued, outside, pool_a)
        );

        // The alpha may come from another hotkey of the holder.
        let other = U256::from(4_243);
        give_stake(alice(), other, netuid, 100 * RAO);
        assert_ok!(Lending::add_long_collateral(
            RuntimeOrigin::signed(alice()),
            netuid,
            100 * RAO,
            other
        ));
        assert_eq!(stake_on(alice(), other, netuid), 0);
        assert_eq!(
            long(alice(), netuid).unwrap().collateral,
            LONG_COLLATERAL + 850 * RAO
        );

        assert_noop!(
            top_up_collateral(alice(), netuid, 0),
            Error::<Test>::InvalidAmount
        );
        assert_noop!(
            top_up_collateral(alice(), netuid, START_STAKE),
            Error::<Test>::InsufficientStake
        );
        assert_noop!(
            top_up_collateral(alice(), netuid, u64::MAX),
            Error::<Test>::Overflow
        );
        assert_invariants();
    });
}

#[test]
fn a_collateral_top_up_lowers_the_rate_of_a_long_that_is_stretched() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid);
        set_spot(netuid, 0.033);
        let view = || Lending::long_position_view(&alice(), netuid).unwrap();
        assert!(view().rate_bps > 4_000);
        // Enough alpha to sell for more than the long owes again.
        assert_ok!(top_up_collateral(alice(), netuid, 20_000 * RAO));
        assert!(view().sale_value > LIFT);
        assert_eq!(view().rate_bps, 2_000);
        // It does not default the position, and the next charge is at the base rate.
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(
            long_charges(),
            vec![(alice(), interest_at(LIFT, 2_000, 1_800), 2_000)]
        );
        assert_invariants();
    });
}

#[test]
fn charges_of_longs_and_shorts_share_one_budget() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap(netuid);
        uncap_longs();
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            WorkBudgets {
                max_charges_per_block: 3,
                ..Lending::work_budgets()
            }
        ));
        // Two shorts and three longs, all due in the same block.
        open_standard(alice(), netuid);
        open_standard(bob(), netuid);
        open_standard_long(alice(), netuid);
        open_standard_long(bob(), netuid);
        open_standard_long(carol(), netuid);
        assert_eq!(Due::<Test>::iter_key_prefix(1_801).count(), 5);
        System::reset_events();
        run_lending_to(1_801);
        // Three charges ran, whatever their side; two wait for the next block.
        let charged = |events: &[Event<Test>]| {
            events
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        Event::InterestCharged { .. } | Event::LongInterestCharged { .. }
                    )
                })
                .count()
        };
        assert_eq!(charged(&lending_events()), 3);
        assert_eq!(Due::<Test>::iter_key_prefix(1_801).count(), 2);
        assert_eq!(NextDue::<Test>::get(), Some(1_801));
        run_lending_to(1_802);
        assert_eq!(charged(&lending_events()), 5);
        assert_eq!(Due::<Test>::iter_key_prefix(1_801).count(), 0);
        // A charge that ran late rejoins its grid: every position is due at 3,601 again.
        assert_eq!(Due::<Test>::iter_key_prefix(3_601).count(), 5);
        // The late charges paid for the extra block they waited.
        let late: Vec<_> = long_charges()
            .into_iter()
            .filter(|(_, burned, _)| *burned == interest_at(LIFT, 2_000, 1_801))
            .collect();
        let on_time: Vec<_> = long_charges()
            .into_iter()
            .filter(|(_, burned, _)| *burned == interest_at(LIFT, 2_000, 1_800))
            .collect();
        assert_eq!(late.len() + on_time.len(), 3);
        assert_invariants();
    });
}

#[test]
fn a_raise_of_the_rate_waits_its_delay_for_longs_as_for_shorts() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        // Root doubles the APR at block 1: it is live three days later, at block 21,601.
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            LendingParams {
                apr_bps: 4_000,
                ..LendingParamsStore::<Test>::get()
            }
        ));
        System::reset_events();
        // Twelve charges fall before the raise is live; each is at the old rate.
        run_lending_to(21_600);
        let before = long_charges();
        assert_eq!(before.len(), 11);
        assert!(before.iter().all(|(_, _, rate)| *rate == 2_000));
        let paid: u64 = before.iter().map(|(_, burned, _)| *burned).sum();
        assert_eq!(paid, interest_at(LIFT, 2_000, 19_800));
        // The interval that holds the raise: 1,799 blocks at 20%, then one block at 40%
        // (block 21,601 itself, the charge block).
        let remainder = long(alice(), netuid).unwrap().accrual.remainder;
        System::reset_events();
        run_lending_to(21_601);
        let mut window = RateSums::default();
        window.step(2_000, 20_000, 1_799);
        window.step(4_000, 20_000, 1);
        let expected = accrue_long(LIFT, 0, sale(netuid, LONG_COLLATERAL), &window, remainder);
        assert_eq!(long_charges(), vec![(alice(), expected.owed, 4_000)]);
        // From then on every block is at the new rate.
        System::reset_events();
        run_lending_to(23_401);
        let after = long_charges();
        assert_eq!(after.len(), 1);
        assert!(after[0].1.abs_diff(interest_at(LIFT, 4_000, 1_800)) <= 1);
        assert_invariants();
    });
}

#[test]
fn the_hook_weighs_long_charges_by_their_own_measurement() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        let idle = <() as WeightInfo>::on_initialize_idle();
        for index in 0..4 {
            let who = trader(index);
            give_stake(who, long_hotkey(), netuid, START_STAKE);
            open_standard_long(who, netuid);
        }
        open_standard(alice(), netuid);
        System::set_block_number(1_801);
        // One debt index, four long charges and one short charge out of one bucket.
        assert_eq!(
            Lending::on_initialize(1_801),
            idle.saturating_add(<() as WeightInfo>::step_debt_indexes(1))
                .saturating_add(<() as WeightInfo>::charge_due(1))
                .saturating_add(<() as WeightInfo>::charge_due_longs(4))
                .saturating_add(<() as WeightInfo>::collect_due_buckets(1))
        );
        assert_eq!(TotalPositions::<Test>::get(), 5);
        assert_invariants();
    });
}

/// A property test of the accrual of longs: random longs, random moves of the spot price
/// and of the clock. The test keeps its own rate sums of every block the chain runs. Every
/// charge burns what the long owes over the blocks since its last accrual by those sums and
/// by the sale value of its collateral at the charge; that amount is between the base-rate
/// and the cap amounts of the same blocks; and the TAO burned is the TAO that left issuance.
#[test]
fn property_every_long_charge_is_the_model_amount_and_is_burned() {
    for seed in 1..=12u64 {
        new_test_ext().execute_with(|| {
            let mut rng = Rng(seed * 0x9E37_79B9 + 5);
            let netuid = long_subnet();
            uncap_longs();
            let mut model = RateSums::default();
            let mut holders = Vec::new();
            for index in 0..4 {
                let who = trader(index);
                give_stake(who, long_hotkey(), netuid, START_STAKE);
                let lift = rng.range(10, 400) * RAO;
                let collateral = rng.range(60_000, 90_000) * RAO;
                assert_ok!(open_long(who, netuid, lift, collateral, 50 * RAO));
                holders.push(who);
            }
            let burned_before = tao_issuance();
            let mut burned_total = 0u64;
            for _ in 0..14 {
                // The price moves, then some blocks pass.
                let price = rng.range(2, 400) as f64 / 1_000.0;
                set_spot(netuid, price);
                let blocks = rng.range(1, 700);
                for _ in 0..blocks {
                    let block = System::block_number() + 1;
                    System::set_block_number(block);
                    model.step(2_000, 20_000, 1);
                    // What each long that is due now owes, by the model.
                    let expected: Vec<_> = holders
                        .iter()
                        .filter_map(|who| {
                            let pos = long(*who, netuid)?;
                            (pos.charge_at == block).then(|| {
                                let window = model.since(&pos.accrual.seen);
                                let owed = accrue_long(
                                    pos.lifted_tao,
                                    pos.accrual.due,
                                    sale(netuid, pos.collateral),
                                    &window,
                                    pos.accrual.remainder,
                                )
                                .owed;
                                let base = u128::from(pos.lifted_tao) * window.base / RATE_DEN;
                                let cap = u128::from(pos.lifted_tao) * window.cap / RATE_DEN;
                                assert!(u128::from(owed) + 1 >= base, "seed {seed}");
                                assert!(u128::from(owed) <= cap + 1, "seed {seed}");
                                (*who, owed.min(pos.interest))
                            })
                        })
                        .filter(|(_, owed)| *owed > 0)
                        .collect();
                    System::reset_events();
                    Lending::on_initialize(block);
                    let mut charged: Vec<_> = long_charges()
                        .into_iter()
                        .map(|(who, burned, rate)| {
                            assert!((2_000..=20_000).contains(&rate), "seed {seed}");
                            (who, burned)
                        })
                        .collect();
                    let mut expected = expected;
                    charged.sort();
                    expected.sort();
                    assert_eq!(charged, expected, "seed {seed} block {block}");
                    burned_total += charged.iter().map(|(_, burned)| burned).sum::<u64>();
                }
                assert_invariants();
            }
            // Invariant 6: what was charged is what left issuance.
            assert_eq!(tao_issuance(), burned_before - burned_total, "seed {seed}");
        });
    }
}
