//! The interest of a long (`SPEC-longs.md` section 7; invariants 5 to 8): the base rate on
//! the lifted TAO, the utilisation read from the sale value of the collateral, the sale of
//! collateral that pays it, the burn of the TAO that sale pays, and the charge window longs
//! share with shorts.
//!
//! Most of these tests run on the block hashes that make a position fire at the blocks
//! the tests name (`setup`): a charge at `opened_at + n * 1,800`. The charges on a chain
//! with ordinary hashes are in `schedule`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_ok, dispatch::GetDispatchInfo, traits::Hooks};
use pallet_subtensor::{SubnetTAO, TotalTaoBurned};
use pallet_subtensor_swap::FeeRate;
use sp_core::U256;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    Call, DebtIndexes, Event, LendingParamsStore, LongParamsStore, TotalPositions, WeightInfo,
    math::{RATE_DEN, RateSums, accrue_long, rate_bps},
    params::LendingParams,
};

fn author() -> U256 {
    U256::from(BLOCK_AUTHOR)
}

/// Opens a long for `who` whose collateral sells for its lift once and no more: the least
/// collateral whose sale pays `LIFT` on the pool the lift leaves. The cover check would
/// refuse it, so the check is off.
fn open_thin_long(who: U256, netuid: NetUid) {
    uncover_longs();
    let collateral = thin_collateral_for(netuid, LIFT);
    assert_ok!(open_long(who, netuid, LIFT, collateral));
}

/// Whether a sale that was sized to pay `due` paid it, and no more than a rounding above.
fn pays(burned: u64, due: u64) -> bool {
    burned >= due && burned <= due + 2
}

#[test]
fn a_charge_sells_collateral_into_the_pool_and_burns_the_tao_the_sale_paid() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        System::reset_events();

        // Nothing is charged before the block of the first charge.
        run_lending_to(1_800);
        assert!(lending_events().is_empty());
        assert_eq!(long(alice(), netuid), Some(opened.clone()));

        // 20% a year on 100 TAO for 1,800 blocks, in TAO.
        let due = interest_at(LIFT, 2_000, 1_800);
        assert_eq!(due, 13_698_630);
        assert_eq!(flat_long_interest(&opened, netuid, 2_000, 1_800).owed, due);
        // The least collateral whose sale pays it, and what that sale pays.
        let sell = least_alpha_for(netuid, LONG_COLLATERAL, due);
        let proceeds = sale(netuid, sell);
        assert!(pays(proceeds, due));
        assert!(sale(netuid, sell - 1) < due);
        let held = balance(&alice());
        let staked = stake(alice(), netuid);
        let (pool, pool_a) = (pool_tao(netuid), pool_alpha(netuid));
        let outside = alpha_out(netuid);
        let alpha_issued = alpha_issuance(netuid);
        let issued = tao_issuance();
        let counted = subtensor_issuance();
        let burned_before = TotalTaoBurned::<Test>::get();
        let author_held = balance(&author());

        run_lending_to(1_801);

        assert_eq!(long_charges(), vec![(alice(), proceeds, sell, 2_000)]);
        let pos = long(alice(), netuid).unwrap();
        // The collateral paid: it is lower by the alpha sold, and by nothing else.
        assert_eq!(pos.collateral, LONG_COLLATERAL - sell);
        assert_eq!(pos.lifted_tao, LIFT);
        assert_eq!(pos.accrual.seen, flat_rates(2_000, 1_800));
        // The alpha went into the pool, as a sale's does: it is not burned.
        assert_eq!(pool_alpha(netuid), pool_a + sell);
        assert_eq!(alpha_out(netuid), outside - sell);
        assert_eq!(alpha_issuance(netuid), alpha_issued);
        // Invariant 6 / Burn mode: sale TAO leaves Balances issuance only; Subtensor
        // TotalIssuance stays (emission schedule); TotalTaoBurned rises by the burn.
        assert_eq!(tao_issuance(), issued - proceeds);
        assert_eq!(subtensor_issuance(), counted);
        assert_eq!(
            TotalTaoBurned::<Test>::get(),
            burned_before.saturating_add(TaoBalance::from(proceeds))
        );
        assert_eq!(balance(&alice()), held);
        assert_eq!(stake(alice(), netuid), staked);
        // The TAO that left the pool is the TAO that was burned. The interest sale is a
        // trade the chain makes: it pays no swap fee, and the block author gets nothing.
        assert_eq!(pool - pool_tao(netuid), proceeds);
        assert_eq!(balance(&author()), author_held);
        // The next charge is in the next charge window: the blocks 3,600 to 5,399.
        assert_eq!(pos.charge_by, 5_399);
        assert!(Lending::charge_is_scheduled(
            Side::Long,
            netuid,
            &alice(),
            5_399
        ));
        assert_invariants();
    });
}

// Decision of 2026-12-03: the interest sale pays no swap fee, whatever the fee rate of the
// pool and whether or not a block author is known. All the alpha sold goes into the pool,
// and the TAO out of the pool is exactly the TAO burned.
#[test]
fn an_interest_sale_pays_no_swap_fee() {
    for (fee_rate, author_known) in [(33u16, true), (33, false), (1, true), (655, true)] {
        new_test_ext().execute_with(|| {
            let netuid = long_subnet();
            open_standard_long(alice(), netuid);
            run_lending_to(1_800);
            FeeRate::<Test>::insert(netuid, fee_rate);
            AuthorKnown::set(author_known);
            let due = interest_at(LIFT, 2_000, 1_800);
            let sell = least_alpha_for(netuid, LONG_COLLATERAL, due);
            let proceeds = sale(netuid, sell);
            // The sale value does not read the fee rate.
            assert!(pays(proceeds, due), "fee rate {fee_rate}");
            let (pool, pool_a) = (pool_tao(netuid), pool_alpha(netuid));
            let issued = tao_issuance();
            let author_held = balance(&author());
            System::reset_events();
            run_lending_to(1_801);
            assert_eq!(long_charges(), vec![(alice(), proceeds, sell, 2_000)]);
            // TAO out of the pool = TAO burned = the fall of total issuance.
            assert_eq!(pool - pool_tao(netuid), proceeds);
            assert_eq!(issued - tao_issuance(), proceeds);
            // All the alpha sold went into the pool: no fee alpha was taken from it.
            assert_eq!(pool_alpha(netuid) - pool_a, sell);
            assert_eq!(balance(&author()), author_held);
            assert_eq!(
                long(alice(), netuid).unwrap().collateral,
                LONG_COLLATERAL - sell
            );
            assert_invariants();
        });
    }
}

#[test]
fn the_interest_is_on_the_lifted_tao_and_the_price_sets_the_alpha_it_costs() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let due = interest_at(LIFT, 2_000, 1_800);
        let at_open_price = least_alpha_for(netuid, LONG_COLLATERAL, due);
        // The price quadruples for most of the interval and is still there at the charge.
        run_lending_to(600);
        set_spot(netuid, 0.4);
        run_lending_to(1_800);
        // The collateral sells for more than the lifted TAO: the rate is the base rate, and
        // the interest in TAO is what it would be at any price.
        assert!(sale(netuid, LONG_COLLATERAL) > LIFT);
        let sell = least_alpha_for(netuid, LONG_COLLATERAL, due);
        let proceeds = sale(netuid, sell);
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(long_charges(), vec![(alice(), proceeds, sell, 2_000)]);
        assert!(pays(proceeds, due));
        // At four times the price, a quarter of the alpha pays it.
        let ratio = at_open_price as f64 / sell as f64;
        assert!((ratio - 4.0).abs() < 0.05, "{ratio}");
        assert_invariants();
    });
}

#[test]
fn each_side_applies_its_own_rate_inputs_independently() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let mut short = LendingParamsStore::<Test>::get();
        short.apr_bps = 1_800; // retained for storage; shorts ignore it
        short.rate_cap_bps = 2_000;
        assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), short));
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            crate::params::LongParams {
                apr_bps: 3_000,
                rate_cap_bps: 3_500,
                ..crate::LongParamsStore::<Test>::get()
            }
        ));
        let rates = || {
            let market = Lending::market_view(netuid).unwrap();
            (market.base_rate_bps, market.long_base_rate_bps)
        };
        // Shorts: measured yield capped at the short rate_cap. Longs: APR floor / root yield.
        set_measured_yield(netuid, 0);
        set_root_proportion(netuid, 0.0);
        assert_eq!(rates(), (0, 3_000));
        set_measured_yield(netuid, 1_500);
        assert_eq!(rates(), (1_500, 3_000));
        set_measured_yield(netuid, 5_000);
        assert_eq!(rates(), (2_000, 3_000));
        set_root_proportion(netuid, 0.16);
        assert_eq!(rates(), (2_000, 3_200));

        // Neither setter moves the other side's stored parameters or rate.
        let long_before = crate::LongParamsStore::<Test>::get();
        let mut short = LendingParamsStore::<Test>::get();
        short.apr_bps = 4_000;
        short.rate_cap_bps = 5_000;
        assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), short));
        assert_eq!(crate::LongParamsStore::<Test>::get(), long_before);
        assert_eq!(rates(), (5_000, 3_200));
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            crate::params::LongParams {
                apr_bps: 1_800,
                rate_cap_bps: 1_800,
                ..long_before
            }
        ));
        assert_eq!(LendingParamsStore::<Test>::get().apr_bps, 4_000);
        assert_eq!(rates(), (5_000, 1_800));
        assert_invariants();
    });
}

#[test]
fn the_rate_rises_when_the_collateral_sells_for_less_than_the_lifted_tao() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        // The price falls to a third: the collateral now sells for about a third of the
        // lifted TAO.
        run_lending_to(100);
        set_spot(netuid, 0.033);
        run_lending_to(1_800);
        let worth = sale(netuid, opened.collateral);
        assert!(worth < LIFT / 2 && worth > LIFT / 4);

        let window = flat_rates(2_000, 1_800);
        let due = accrue_long(LIFT, worth, &window, 0).owed;
        let base = interest_at(LIFT, 2_000, 1_800);
        let cap = interest_at(LIFT, 20_000, 1_800);
        // `base * u` with `u = L / sale(A)`: between the base-rate and the cap amounts.
        assert!(due > 2 * base && due < cap);
        let ratio = due as f64 / base as f64;
        let utilisation = LIFT as f64 / worth as f64;
        assert!(
            (ratio / utilisation - 1.0).abs() < 1e-6,
            "{ratio} {utilisation}"
        );
        // The rate the event reports is the rate at the charge, before it.
        let rate = rate_bps(2_000, 20_000, u128::from(LIFT), u128::from(worth));
        assert!(rate > 4_000 && rate < 8_000);
        let sell = least_alpha_for(netuid, opened.collateral, due);
        let proceeds = sale(netuid, sell);
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(long_charges(), vec![(alice(), proceeds, sell, rate)]);
        assert!(pays(proceeds, due));
        // Invariant 8: `apr <= base <= rate <= cap`.
        assert!((2_000..=20_000).contains(&rate));
        // The collateral is lower, so the utilisation of the next charge is higher.
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, opened.collateral - sell);
        assert!(sale(netuid, pos.collateral) < worth);
        assert_invariants();
    });
}

#[test]
fn the_rate_is_capped() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        // The price falls a hundredfold: `base * u` would be far above the cap.
        set_spot(netuid, 0.001);
        run_lending_to(1_800);
        let worth = sale(netuid, opened.collateral);
        assert!(worth < LIFT / 50);
        let cap = interest_at(LIFT, 20_000, 1_800);
        assert_eq!(
            accrue_long(LIFT, worth, &flat_rates(2_000, 1_800), 0).owed,
            cap
        );
        // The collateral still sells for the charge: a part of it pays.
        assert!(worth > 2 * cap);
        let sell = least_alpha_for(netuid, opened.collateral, cap);
        let proceeds = sale(netuid, sell);
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(long_charges(), vec![(alice(), proceeds, sell, 20_000)]);
        assert!(pays(proceeds, cap));
        assert!(long(alice(), netuid).is_some());
        assert_invariants();
    });
}

// The long base rate uses the same subnet yield as the short base rate, without a margin:
// `min(max(apr, y), cap)`. Each side's own APR and cap remain independent.
#[test]
fn the_base_rate_follows_twice_the_root_proportion_block_by_block() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // Shorts use measured yield (seeded constant); this test is about the long side's
        // root-proportion model, which is unchanged.
        set_measured_yield(netuid, 1_800);
        open_standard_long(alice(), netuid);
        // For 600 blocks the subnet has a root proportion of 12.83%: long yield is 25.66%.
        run_lending_to(1_000);
        let market = || Lending::market_view(netuid).unwrap();
        set_root_proportion(netuid, 0.1283);
        let high = market().long_base_rate_bps;
        assert_eq!(market().long_staker_yield_bps, 2_566);
        assert_eq!(high, 2_566);
        // Short base stays on measured yield, not root proportion.
        assert_eq!(market().staker_yield_bps, 1_800);
        assert_eq!(market().base_rate_bps, 1_800);
        run_lending_to(1_600);
        set_root_proportion(netuid, 0.0);
        assert_eq!(market().base_rate_bps, 1_800);
        assert_eq!(market().long_base_rate_bps, 2_000);
        run_lending_to(1_800);

        // 1,200 blocks at 20% and 600 at the higher base rate, each block in full.
        let mut window = RateSums::default();
        window.step(2_000, 20_000, 999);
        window.step(high, 20_000, 600);
        window.step(2_000, 20_000, 201);
        let due = accrue_long(LIFT, sale(netuid, LONG_COLLATERAL), &window, 0).owed;
        assert!(due > interest_at(LIFT, 2_000, 1_800));
        let sell = least_alpha_for(netuid, LONG_COLLATERAL, due);
        let proceeds = sale(netuid, sell);
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(DebtIndexes::<Test>::get(netuid).unwrap().rates, window);
        // The event reports the rate at the charge block.
        assert_eq!(long_charges(), vec![(alice(), proceeds, sell, 2_000)]);
        assert!(pays(proceeds, due));
        assert_invariants();
    });
}

#[test]
fn the_collateral_shrinks_across_many_charges_and_the_long_still_closes() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        let issued = tao_issuance();
        let alpha_issued = alpha_issuance(netuid);
        let mut collateral = LONG_COLLATERAL;
        let mut sold = 0u64;
        let mut burned_total = 0u64;
        // Twenty charges: five days of a seven-day long.
        for charge in 1..=20u64 {
            System::reset_events();
            run_lending_to(1 + charge * 1_800);
            let charges = long_charges();
            assert_eq!(charges.len(), 1, "charge {charge}");
            let (who, burned, alpha_sold, rate) = charges[0];
            assert_eq!((who, rate), (alice(), 2_000));
            assert!(alpha_sold > 0);
            // Each charge takes its interest from the collateral, which only falls.
            let pos = long(alice(), netuid).unwrap();
            assert_eq!(pos.collateral, collateral - alpha_sold, "charge {charge}");
            collateral = pos.collateral;
            sold += alpha_sold;
            burned_total += burned;
        }
        assert_eq!(collateral, LONG_COLLATERAL - sold);
        // The interest of 36,000 blocks, paid to the rao or a rounding above per charge.
        let due = interest_at(LIFT, 2_000, 36_000);
        assert!(burned_total >= due && burned_total <= due + 40);
        // About 2.74 alpha at a price of 0.1: a small part of 5,000.
        assert!(sold > 2 * RAO && sold < 3 * RAO);
        assert_eq!(tao_issuance(), issued - burned_total);
        assert_eq!(alpha_issuance(netuid), alpha_issued);
        assert_invariants();

        // The long still closes: the pool gets back exactly what was lifted, and the
        // holder gets back the collateral that is left.
        let staked = stake(alice(), netuid);
        let held = balance(&alice());
        let (pool, pool_a) = (pool_tao(netuid), pool_alpha(netuid));
        System::reset_events();
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        // The close is in the block of the last charge: no interest has accrued since.
        assert_eq!(
            lending_events(),
            vec![Event::LongClosed {
                who: alice(),
                netuid,
                lifted_tao: LIFT,
                lifted_alpha: opened.lifted_alpha,
                interest_burned: 0,
                collateral_returned: collateral,
            }]
        );
        assert_eq!(stake(alice(), netuid), staked + collateral);
        assert_eq!(balance(&alice()), held - LIFT);
        assert_eq!(
            (pool_tao(netuid), pool_alpha(netuid)),
            (pool + LIFT, pool_a + opened.lifted_alpha)
        );
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn an_extreme_rate_long_whose_collateral_is_exhausted_defaults() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        // The highest rates the bounds allow: an APR of 100% and a cap of 100,000% a year.
        // And a price that fell tenfold: the collateral sells for about a tenth of the
        // lifted TAO, so the rate is about ten times the APR.
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            crate::params::LongParams {
                apr_bps: 10_000,
                rate_cap_bps: 10_000_000,
                ..crate::LongParamsStore::<Test>::get()
            }
        ));
        set_spot(netuid, 0.01);
        let held = balance(&alice());
        let staked = stake(alice(), netuid);
        let issued = tao_issuance();
        let alpha_issued = alpha_issuance(netuid);
        let mut burned_total = 0u64;
        let mut collateral = opened.collateral;
        let mut charges = 0u64;
        loop {
            charges += 1;
            assert!(charges < 40, "the collateral is exhausted in a few charges");
            let block = 1 + charges * 1_800;
            run_lending_to(block - 1);
            // What this charge owes, by the sale value of the collateral that is left.
            let pos = long(alice(), netuid).unwrap();
            let worth = sale(netuid, pos.collateral);
            let mut window = RateSums::default();
            window.step(10_000, 10_000_000, 1_800);
            let due = accrue_long(LIFT, worth, &window, pos.accrual.remainder).owed;
            let rate = rate_bps(10_000, 10_000_000, u128::from(LIFT), u128::from(worth));
            let pool_a = pool_alpha(netuid);
            System::reset_events();
            run_lending_to(block);
            if worth >= due {
                // The collateral covers the charge: a part of it is sold, and it shrinks.
                let (who, burned, alpha_sold, charged_at) = long_charges()[0];
                assert_eq!((who, charged_at), (alice(), rate));
                assert!(pays(burned, due));
                let pos = long(alice(), netuid).unwrap();
                assert_eq!(pos.collateral, collateral - alpha_sold);
                assert!(pos.collateral < collateral);
                collateral = pos.collateral;
                burned_total += burned;
                continue;
            }
            // The collateral cannot cover the charge: all of it is sold and the proceeds
            // are burned. The interest counts as paid, and the long, with no collateral
            // left, defaults.
            assert_eq!(
                lending_events(),
                vec![
                    Event::LongInterestCharged {
                        who: alice(),
                        netuid,
                        burned: worth,
                        alpha_sold: collateral,
                        rate_bps: rate,
                    },
                    Event::LongDefaulted {
                        who: alice(),
                        netuid,
                        lifted_tao: LIFT,
                        lifted_alpha: opened.lifted_alpha,
                        alpha_kept: 0,
                        alpha_refunded: 0,
                        tao_burned: worth,
                    },
                ]
            );
            burned_total += worth;
            // The pool got the collateral, by the sale, and the lifted alpha back.
            assert_eq!(
                pool_alpha(netuid),
                pool_a + collateral + opened.lifted_alpha
            );
            break;
        }
        // It took several charges, each at a higher rate than the one before.
        assert!(charges > 3, "{charges}");
        // The long is gone, with every record of it.
        assert!(long(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(lift_total(netuid), 0);
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_eq!(scheduled_charges(), 0);
        // The holder keeps the lifted TAO and gets no collateral back.
        assert_eq!(balance(&alice()), held);
        assert_eq!(stake(alice(), netuid), staked);
        // All the interest that was paid was burned; no alpha was.
        assert_eq!(tao_issuance(), issued - burned_total);
        assert_eq!(alpha_issuance(netuid), alpha_issued);
        assert_invariants();
    });
}

// Decisions of 2026-12-03. The interest sale always counts as done, and a default with a
// failed trade puts all of the long's alpha into the pool: nothing goes to the holder.
#[test]
fn a_long_whose_collateral_cannot_be_sold_defaults_at_its_charge() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        run_lending_to(1_800);
        // The pool has no TAO to pay a sale with: the collateral sells for nothing, so the
        // rate is the cap and the charge cannot be covered.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
        assert_eq!(sale(netuid, LONG_COLLATERAL), 0);
        let staked = stake(alice(), netuid);
        let pool_a = pool_alpha(netuid);
        let issued = tao_issuance();
        System::reset_events();
        run_lending_to(1_801);
        // The hook did not fail. No part of the collateral pays the interest, so all of
        // it is put up for the interest sale. The pool does not take that trade: the
        // alpha goes into the pool all the same, nothing is burned, and the interest
        // counts as paid. The long has no collateral left, so it defaults, with no
        // collateral to keep or to refund.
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
                Event::LongDefaulted {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: opened.lifted_alpha,
                    alpha_kept: 0,
                    alpha_refunded: 0,
                    tao_burned: 0,
                },
            ]
        );
        // Nothing went to the holder, and all of the long's alpha is in the pool.
        assert_eq!(stake(alice(), netuid), staked);
        assert_eq!(
            pool_alpha(netuid),
            pool_a + LONG_COLLATERAL + opened.lifted_alpha
        );
        assert_eq!(tao_issuance(), issued);
        assert!(long(alice(), netuid).is_none());
    });
}

/// The lift of a small long, as on the mainnet clone the dust bug was found on. One block
/// of its interest at the base rate is 799 rao.
const SMALL_LIFT: u64 = 21 * RAO / 2;

fn open_small_long(who: U256, netuid: NetUid) {
    assert_ok!(open_long(who, netuid, SMALL_LIFT, 1_000 * RAO));
}

// Regression (mainnet clone, spec 501, commit a8055f1f5): `close_long` failed with
// `CloseInsolvent` in the block after the open and in the block after every interest
// charge, and worked from two blocks on. The interest of one block sells a few thousand
// rao of alpha. The swap fee of that sale is a few rao of alpha, which the pool does not
// buy: they sell for less than one rao of TAO. The fee leg of the sale failed and took the
// sale with it, so the close saw its interest unpaid. The fee alpha of such a sale now
// goes into the pool with no TAO out, and the sale stands.
#[test]
fn regression_a_close_one_block_after_the_open_pays_its_dust_interest() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_small_long(alice(), netuid);
        let due = interest_at(SMALL_LIFT, 2_000, 1);
        assert_eq!(due, 799);
        step_lending(1);
        // The sale that pays it: its fee, sold on its own, pays no TAO at all.
        let sell = least_alpha_for(netuid, 1_000 * RAO, due);
        let fee = sell * 33 / 65_535;
        assert!(
            fee > 0 && sale(netuid, fee) == 0,
            "{sell} sells with a fee of {fee}"
        );

        let quote = Lending::quote_close_long(&alice(), netuid).expect("the close is quotable");
        assert!(pays(quote.interest_burned, due));
        let issued = tao_issuance();
        let alpha_issued = alpha_issuance(netuid);
        let (pool, pool_a) = (pool_tao(netuid), pool_alpha(netuid));
        let (held, staked) = (balance(&alice()), stake(alice(), netuid));
        let author_held = balance(&author());
        System::reset_events();
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert_eq!(
            lending_events().last(),
            Some(&Event::LongClosed {
                who: alice(),
                netuid,
                lifted_tao: SMALL_LIFT,
                lifted_alpha: quote.lifted_alpha,
                interest_burned: quote.interest_burned,
                collateral_returned: 1_000 * RAO - quote.alpha_sold,
            })
        );
        // The interest is burned, to the rao.
        assert_eq!(tao_issuance(), issued - quote.interest_burned);
        assert_eq!(pool_tao(netuid), pool + SMALL_LIFT - quote.interest_burned);
        // All the alpha the sale took, its fee with it, is in the pool: the pool keeps the
        // dust and the author gets none of it.
        assert_eq!(
            pool_alpha(netuid),
            pool_a + quote.lifted_alpha + quote.alpha_sold
        );
        assert_eq!(alpha_issuance(netuid), alpha_issued);
        assert_eq!(balance(&author()), author_held);
        // The holder paid back the lift and has the rest of the collateral.
        assert_eq!(balance(&alice()), held - SMALL_LIFT);
        assert_eq!(
            stake(alice(), netuid),
            staked + 1_000 * RAO - quote.alpha_sold
        );
        assert!(long(alice(), netuid).is_none());
        assert_invariants();
    });
}

// Regression (the same bug): the close replayed block by block, after the open and after
// a scheduled charge. It is quotable and it closes in every block, the first included.
#[test]
fn regression_a_close_works_in_every_block_after_the_open_and_after_a_charge() {
    for after_charge in [false, true] {
        for blocks in 1..=5u64 {
            new_test_ext().execute_with(|| {
                let netuid = long_subnet();
                open_small_long(alice(), netuid);
                if after_charge {
                    System::reset_events();
                    run_lending_to(1_801);
                    assert_eq!(long_charges().len(), 1);
                }
                step_lending(blocks);
                let due = interest_at(SMALL_LIFT, 2_000, blocks);
                let quote = Lending::quote_close_long(&alice(), netuid);
                assert!(
                    quote.is_ok(),
                    "{blocks} blocks, after a charge: {after_charge}: {quote:?}"
                );
                let burned = quote.unwrap().interest_burned;
                assert!(pays(burned, due) || pays(burned, due + 1), "{burned}");
                assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
                assert!(long(alice(), netuid).is_none());
                assert_invariants();
            });
        }
    }
}

// Regression (the same bug, on the scheduled path): with a charge in every block, each
// charge is one block of interest. Each is paid and burned; none is skipped and none
// defaults the long.
#[test]
fn regression_a_charge_of_one_block_of_interest_is_paid_and_burned() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            LendingParams {
                charge_interval_blocks: 1,
                ..LendingParamsStore::<Test>::get()
            }
        ));
        open_small_long(alice(), netuid);
        let issued = tao_issuance();
        let author_held = balance(&author());
        System::reset_events();
        run_lending_to(51);
        let charges = long_charges();
        assert_eq!(lending_events().len(), 50);
        assert_eq!(charges.len(), 50);
        for (_, burned, alpha_sold, rate) in &charges {
            assert!(pays(*burned, 799) || pays(*burned, 800), "{burned}");
            assert!(*alpha_sold > 0);
            assert_eq!(*rate, 2_000);
        }
        let burned: u64 = charges.iter().map(|charge| charge.1).sum();
        let sold: u64 = charges.iter().map(|charge| charge.2).sum();
        assert!(burned >= interest_at(SMALL_LIFT, 2_000, 50));
        assert_eq!(tao_issuance(), issued - burned);
        assert_eq!(balance(&author()), author_held);
        assert_eq!(
            long(alice(), netuid).unwrap().collateral,
            1_000 * RAO - sold
        );
        assert_invariants();
    });
}

// A fee that cannot reach the block author for another reason: at the lowest fee rate the
// fee of an interest sale, in TAO, is below the existential deposit, and the author has no
// account to receive it. The sale stands here too, and the pool keeps the fee alpha.
#[test]
fn an_interest_sale_whose_fee_the_author_cannot_receive_still_pays() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        FeeRate::<Test>::insert(netuid, 1);
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            author(),
            TaoBalance::from(0)
        ));
        let due = interest_at(LIFT, 2_000, 1_800);
        let pool_a = pool_alpha(netuid);
        let issued = tao_issuance();
        System::reset_events();
        run_lending_to(1_801);
        let charges = long_charges();
        assert_eq!(charges.len(), 1);
        let (_, burned, alpha_sold, _) = charges[0];
        assert!(pays(burned, due));
        // The fee, in TAO, is below what creates an account.
        let fee = alpha_sold / 65_535;
        assert!(fee > 0 && sale(netuid, fee) > 0 && sale(netuid, fee) < EXISTENTIAL_DEPOSIT);
        assert_eq!(balance(&author()), 0);
        assert_eq!(pool_alpha(netuid), pool_a + alpha_sold);
        assert_eq!(tao_issuance(), issued - burned);
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, LONG_COLLATERAL - alpha_sold);
        assert_eq!(pos.charge_by, 5_399);
        // The close works in this state too.
        step_lending(1);
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert_invariants();
    });
}

#[test]
fn charges_of_longs_and_shorts_that_fire_together_all_run() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        // Two shorts and three longs, all in the charge window that ends at 3,599.
        open_standard(alice(), netuid);
        open_standard(bob(), netuid);
        open_standard_long(alice(), netuid);
        open_standard_long(bob(), netuid);
        open_standard_long(carol(), netuid);
        assert_eq!(scheduled_in(Lane::Charge, 3_599), 5);
        System::reset_events();
        // The hook first runs at the last block of the window: all five fire there.
        jump_lending_to(3_599);
        // All five charges ran, whatever their side: there is no per-block budget.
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
        assert_eq!(charged(&lending_events()), 5);
        assert_eq!(scheduled_in(Lane::Charge, 3_599), 0);
        // Each has its next charge in the next window.
        assert_eq!(scheduled_in(Lane::Charge, 5_399), 5);
        let on_time = interest_at(LIFT, 2_000, 3_598);
        let longs = long_charges();
        assert_eq!(longs.len(), 3);
        for (_, burned, _, _) in longs {
            assert!(pays(burned, on_time), "{burned}");
        }
        assert_invariants();
    });
}

// No parameter change waits (decision of 2026-12-03). A raise of the rate is live at once,
// for longs as for shorts, and counts from the next block.
#[test]
fn a_raise_of_the_rate_applies_at_once_for_longs_as_for_shorts() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        run_lending_to(901);
        // Root doubles the APR in block 901: the blocks from 902 on are at 40%.
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            crate::params::LongParams {
                apr_bps: 4_000,
                ..crate::LongParamsStore::<Test>::get()
            }
        ));
        assert_eq!(crate::LongParamsStore::<Test>::get().apr_bps, 4_000);
        assert_eq!(
            Lending::market_view(netuid).unwrap().long_base_rate_bps,
            4_000
        );
        let pos = long(alice(), netuid).unwrap();
        let mut window = RateSums::default();
        window.step(2_000, 20_000, 900);
        window.step(4_000, 20_000, 900);
        let expected = accrue_long(
            LIFT,
            sale(netuid, pos.collateral),
            &window,
            pos.accrual.remainder,
        );
        System::reset_events();
        run_lending_to(1_801);
        let charge = long_charges();
        assert_eq!(charge.len(), 1);
        assert!(pays(charge[0].1, expected.owed));
        assert_eq!(charge[0].3, 4_000);
        // From then on every block is at the new rate.
        System::reset_events();
        run_lending_to(3_601);
        let after = long_charges();
        assert_eq!(after.len(), 1);
        let due = interest_at(LIFT, 4_000, 1_800);
        assert!(after[0].1 + 1 >= due && after[0].1 <= due + 2);
        assert_invariants();
    });
}

#[test]
fn the_hook_weighs_long_charges_by_their_own_measurement() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        let idle = <() as WeightInfo>::on_initialize_idle()
            .saturating_add(Lending::short_slow_price_update_weight(1))
            .saturating_add(Lending::block_start_weight(1));
        for index in 0..4 {
            let who = trader(index);
            give_stake(who, long_hotkey(), netuid, START_STAKE);
            open_standard_long(who, netuid);
        }
        open_standard(alice(), netuid);
        // The last block of the charge window of the five: every one of them fires.
        begin_block(3_599);
        // One debt index, four long charges and one short charge. A long charge is weighed
        // as the heavier of a charge that sells collateral and one that sells all of it
        // and defaults. There is no search-era probe padding: collateral is sized by the
        // direct formula.
        let long_charges =
            <() as WeightInfo>::charge_due_longs(4).max(<() as WeightInfo>::default_due_longs(4));
        assert_eq!(Lending::long_charges_weight(4), long_charges);
        assert_eq!(
            Lending::long_expiries_weight(3),
            <() as WeightInfo>::expire_longs(3)
        );
        // On top, the reads of the walks of the schedule: at least the three that find
        // no entry. A lane reads at most one key for each window it visits and one past
        // them, two to start each arc, and one for each entry: here one window of at most
        // five entries in each lane.
        let weight = Lending::on_initialize(3_599);
        // Continuous settle averages always run; measure the same path after the hook.
        let settle = Lending::update_short_settle_prices();
        let work = idle
            .saturating_add(settle)
            .saturating_add(<() as WeightInfo>::step_debt_indexes(1))
            .saturating_add(Lending::short_charges_weight(1))
            .saturating_add(long_charges);
        assert!(weight.all_gte(work.saturating_add(Lending::schedule_reads_weight(3))));
        assert!(
            weight.all_lte(work.saturating_add(Lending::schedule_reads_weight(3 * (2 + 2 + 5))))
        );
        assert_eq!(TotalPositions::<Test>::get(), 5);
        assert_invariants();
    });
}

/// Regression: long interest charges, voluntary closes and expiries size collateral with
/// the direct pool formula (`alpha_to_raise`), and declared weights no longer add the
/// obsolete search-era probe padding (`search_margin` / `sale_probes`).
#[test]
fn regression_long_paths_use_formula_and_weights_drop_search_margin() {
    new_test_ext().execute_with(|| {
        // Weights: measured work only. No probe padding on charges, expiries or close.
        let charges =
            <() as WeightInfo>::charge_due_longs(2).max(<() as WeightInfo>::default_due_longs(2));
        assert_eq!(Lending::long_charges_weight(2), charges);
        assert_eq!(
            Lending::long_expiries_weight(2),
            <() as WeightInfo>::expire_longs(2)
        );
        let close_info = Call::<Test>::close_long {
            netuid: NetUid::from(1),
        }
        .get_dispatch_info();
        assert_eq!(close_info.call_weight, <() as WeightInfo>::close_long());
        // close_buy_long never carried the padding; keep that true.
        let buy_close_info = Call::<Test>::close_buy_long {
            netuid: NetUid::from(1),
        }
        .get_dispatch_info();
        assert_eq!(
            buy_close_info.call_weight,
            <() as WeightInfo>::close_buy_long()
        );

        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();

        // Charge: expected amounts from the pool before the charge; formula matches the
        // test oracle and the event.
        let due = interest_at(LIFT, 2_000, 1_800);
        let worth = sale(netuid, LONG_COLLATERAL);
        let sell = least_alpha_for(netuid, LONG_COLLATERAL, due);
        assert_eq!(
            Lending::alpha_to_raise(netuid, LONG_COLLATERAL, worth, due),
            sell
        );
        System::reset_events();
        run_lending_to(1_801);
        let charge = long_charges();
        assert_eq!(charge.len(), 1);
        assert!(pays(charge[0].1, due));
        assert_eq!(charge[0].2, sell);

        // Close: quote and close agree; formula sizes the interest sale.
        let pos = long(alice(), netuid).unwrap();
        step_lending(1);
        let close_due = interest_at(LIFT, 2_000, 1);
        let close_sell = least_alpha_for(netuid, pos.collateral, close_due);
        assert_eq!(
            Lending::alpha_to_raise(
                netuid,
                pos.collateral,
                sale(netuid, pos.collateral),
                close_due
            ),
            close_sell
        );
        let quote = Lending::quote_close_long(&alice(), netuid).expect("close is quotable");
        assert_eq!(quote.alpha_sold, close_sell);
        System::reset_events();
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert_eq!(
            lending_events().last(),
            Some(&Event::LongClosed {
                who: alice(),
                netuid,
                lifted_tao: LIFT,
                lifted_alpha: opened.lifted_alpha,
                interest_burned: quote.interest_burned,
                collateral_returned: quote.collateral_returned,
            })
        );
        assert!(long(alice(), netuid).is_none());
        assert_invariants();
    });

    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        LongParamsStore::<Test>::mutate(|params| params.max_long_duration_blocks = 7_200);
        open_standard_long(bob(), netuid);
        let opened = long(bob(), netuid).unwrap();
        run_lending_to(7_200);
        let pos = long(bob(), netuid).unwrap();
        let due = flat_long_interest(&pos, netuid, 2_000, 1_800).owed;
        let sell = least_alpha_for(netuid, pos.collateral, due);
        assert_eq!(
            Lending::alpha_to_raise(netuid, pos.collateral, sale(netuid, pos.collateral), due),
            sell
        );
        System::reset_events();
        run_lending_to(7_201);
        let Event::LongInterestCharged {
            alpha_sold, burned, ..
        } = lending_events()
            .into_iter()
            .find(|e| matches!(e, Event::LongInterestCharged { .. }))
            .expect("expiry settles interest")
        else {
            unreachable!()
        };
        assert_eq!(alpha_sold, sell);
        let Event::LongExpired {
            alpha_kept,
            alpha_refunded,
            tao_burned,
            ..
        } = lending_events()
            .into_iter()
            .find(|e| matches!(e, Event::LongExpired { .. }))
            .expect("long expired")
        else {
            unreachable!()
        };
        assert_eq!(tao_burned, burned);
        assert_eq!(alpha_kept + alpha_refunded, pos.collateral - sell);
        // Reconstruct the pool as the default saw it (after the interest sale, before
        // the kept collateral and lifted alpha went in) and check the formula size.
        let kept_by_formula =
            with_reserves_lowered(netuid, 0, opened.lifted_alpha + alpha_kept, || {
                let remaining = pos.collateral - sell;
                let worth = sale(netuid, remaining);
                Lending::alpha_to_raise(netuid, remaining, worth, LIFT)
            });
        assert_eq!(alpha_kept, kept_by_formula);
        assert!(long(bob(), netuid).is_none());
        assert_invariants();
    });
}

/// A property test of the interest of longs: random longs, random moves of the spot price
/// and of the clock. The test keeps its own rate sums of every block the chain runs. Every
/// charge owes what the model says for the blocks since the long's last accrual, by those
/// sums and by the sale value of its collateral at the charge; that amount is between the
/// base-rate and the cap amounts of the same blocks; the charge sells the least collateral
/// whose sale pays it and burns what the sale paid; and the TAO burned is the TAO that left
/// issuance.
fn check_every_long_charge_sells_what_pays_the_model_amount_and_burns_it(
    seeds: std::ops::RangeInclusive<u64>,
) {
    for seed in seeds {
        new_test_ext().execute_with(|| {
            let mut rng = Rng(seed * 0x9E37_79B9 + 5);
            let netuid = long_subnet();
            uncap_longs();
            let mut model = RateSums::default();
            let mut holders = Vec::new();
            // One long a block: under the hashes of the tests no two are charged in the
            // same block, so each charge reads the pool the test read before it.
            for index in 0..4 {
                if index > 0 {
                    let block = System::block_number() + 1;
                    begin_block(block);
                    model.step(2_000, 20_000, 1);
                    Lending::on_initialize(block);
                }
                let who = trader(index);
                give_stake(who, long_hotkey(), netuid, START_STAKE);
                let lift = rng.range(10, 400) * RAO;
                let collateral = rng.range(60_000, 90_000) * RAO;
                assert_ok!(open_long(who, netuid, lift, collateral));
                holders.push(who);
            }
            let issued = tao_issuance();
            let mut burned_total = 0u64;
            for _ in 0..14 {
                // The price moves, then some blocks pass.
                let price = rng.range(2, 400) as f64 / 1_000.0;
                set_spot(netuid, price);
                let alpha_before = alpha_issuance(netuid);
                let blocks = rng.range(1, 700);
                for _ in 0..blocks {
                    let block = System::block_number() + 1;
                    begin_block(block);
                    model.step(2_000, 20_000, 1);
                    // The long that is charged in this block, if one is.
                    let charged_now = holders
                        .iter()
                        .copied()
                        .find(|who| charged_in_this_block(Side::Long, *who, netuid));
                    // What it owes and sells, by the model.
                    let expected: Vec<_> = charged_now
                        .iter()
                        .filter_map(|who| {
                            let pos = long(*who, netuid)?;
                            Some({
                                let window = model.since(&pos.accrual.seen);
                                let worth = sale(netuid, pos.collateral);
                                let due = accrue_long(
                                    pos.lifted_tao,
                                    worth,
                                    &window,
                                    pos.accrual.remainder,
                                )
                                .owed;
                                let base = u128::from(pos.lifted_tao) * window.base / RATE_DEN;
                                let cap = u128::from(pos.lifted_tao) * window.cap / RATE_DEN;
                                assert!(u128::from(due) + 1 >= base, "seed {seed}");
                                assert!(u128::from(due) <= cap + 1, "seed {seed}");
                                assert!(worth > due, "seed {seed}: the long would default");
                                let sell = least_alpha_for(netuid, pos.collateral, due);
                                (*who, sale(netuid, sell), sell, pos.collateral, due)
                            })
                        })
                        .collect();
                    assert!(expected.len() <= 1);
                    System::reset_events();
                    Lending::on_initialize(block);
                    let charged = long_charges();
                    assert_eq!(charged.len(), expected.len(), "seed {seed} block {block}");
                    for ((who, proceeds, sell, collateral, due), charge) in
                        expected.into_iter().zip(charged)
                    {
                        let (charged_who, burned, alpha_sold, rate) = charge;
                        assert_eq!(
                            (charged_who, burned, alpha_sold),
                            (who, proceeds, sell),
                            "seed {seed} block {block}"
                        );
                        assert!(pays(burned, due), "seed {seed}");
                        assert!((2_000..=20_000).contains(&rate), "seed {seed}");
                        assert_eq!(
                            long(who, netuid).unwrap().collateral,
                            collateral - sell,
                            "seed {seed}"
                        );
                        burned_total += burned;
                    }
                }
                // Invariant 5: a long never mints or burns alpha.
                assert_eq!(alpha_issuance(netuid), alpha_before, "seed {seed}");
                assert_invariants();
            }
            // Invariant 6: what the sales paid is what left issuance.
            assert_eq!(tao_issuance(), issued - burned_total, "seed {seed}");
        });
    }
}

#[test]
fn property_every_long_charge_sells_what_pays_the_model_amount_and_burns_it_seeds_1_to_4() {
    check_every_long_charge_sells_what_pays_the_model_amount_and_burns_it(1..=4);
}

#[test]
fn property_every_long_charge_sells_what_pays_the_model_amount_and_burns_it_seeds_5_to_8() {
    check_every_long_charge_sells_what_pays_the_model_amount_and_burns_it(5..=8);
}

#[test]
fn property_every_long_charge_sells_what_pays_the_model_amount_and_burns_it_seeds_9_to_12() {
    check_every_long_charge_sells_what_pays_the_model_amount_and_burns_it(9..=12);
}

// A fresh chain caps the long rate at 200% (the shared launch short cap). A staker yield
// above the 18% long APR passes through to longs up to that cap. Shorts use measured yield
// instead of root proportion, with no APR floor.
#[test]
fn a_fresh_chain_caps_the_long_rate_at_the_short_cap_and_passes_a_high_yield_through() {
    new_test_ext().execute_with(|| {
        let fresh = crate::LongParamsStore::<Test>::get();
        assert_eq!((fresh.apr_bps, fresh.rate_cap_bps), (1_800, 20_000));
        assert_eq!(
            fresh.rate_cap_bps,
            crate::params::LendingParams::default().rate_cap_bps
        );
        let netuid = long_subnet();
        // Both sides at their launch parameters.
        crate::LongParamsStore::<Test>::put(fresh.clone());
        LendingParamsStore::<Test>::put(crate::params::LendingParams::default());
        // Clear the helper's measured-yield seed so shorts start at 0 here.
        set_measured_yield(netuid, 0);
        let rates = || {
            let market = Lending::market_view(netuid).unwrap();
            (
                market.staker_yield_bps,
                market.base_rate_bps,
                market.long_base_rate_bps,
            )
        };
        set_root_proportion(netuid, 0.0);
        // Shorts: measured 0 → base 0 (no APR floor). Longs: 18% APR floor.
        assert_eq!(rates(), (0, 0, 1_800));
        // 25.66%, 100% and 180% a year: above the 18% APR, each is the long rate. Shorts
        // stay on measured yield (still 0).
        for (proportion, expected) in [(0.1283, 2_566), (0.5, 10_000), (0.9, 18_000)] {
            set_root_proportion(netuid, proportion);
            let (yield_bps, short_rate, long_rate) = rates();
            assert_eq!((yield_bps, short_rate), (0, 0), "{proportion}");
            assert!(
                long_rate.abs_diff(expected) <= 1,
                "{proportion}: {long_rate}"
            );
            assert_eq!(Lending::long_base_rate_bps(netuid), long_rate);
        }
        // The long cap still binds under a lower long cap; shorts stay on measured yield.
        crate::LongParamsStore::<Test>::put(crate::params::LongParams {
            rate_cap_bps: 5_000,
            ..fresh
        });
        let (yield_bps, short_rate, long_rate) = rates();
        assert_eq!((yield_bps, short_rate, long_rate), (0, 0, 5_000));
        // High measured yield lifts shorts to the short cap; longs stay at their own cap.
        set_measured_yield(netuid, 18_000);
        let (yield_bps, short_rate, long_rate) = rates();
        assert_eq!((yield_bps, short_rate, long_rate), (18_000, 18_000, 5_000));
    });
}
