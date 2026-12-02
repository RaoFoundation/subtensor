//! Longs at subnet dissolution (`SPEC-longs.md` section 10; invariant 10): the collateral
//! valued at the frozen moving price and paid once out of the pot, the interest settled at
//! that price and not by a sale, the stakers repaid first, the walk shared with shorts, and
//! the edge states a settlement must never fail on.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_ok, weights::WeightMeter};
use pallet_subtensor::{SubnetAlphaIn, SubnetProtocolAlpha, SubnetTAO, TotalHotkeyAlpha};
use sp_core::U256;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, DissolvingSubnets, Due, Event, Expiries, HolderPositions, LongPositions,
    TotalPositions,
    math::{accrue_long, alpha_for_tao, rate_bps, value_floor},
};

/// The `LongSettledOnDissolution` events in `events`, as `(who, price, paid, refund)`.
fn settled_longs(events: &[Event<Test>]) -> Vec<(U256, U64F64, u64, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::LongSettledOnDissolution {
                who,
                price,
                paid,
                refund,
                ..
            } => Some((*who, *price, *paid, *refund)),
            _ => None,
        })
        .collect()
}

/// The `LongInterestCharged` events in `events`, as `(who, burned, alpha_sold, rate)`.
fn charged(events: &[Event<Test>]) -> Vec<(U256, u64, u64, u32)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::LongInterestCharged {
                who,
                burned,
                alpha_sold,
                rate_bps,
                ..
            } => Some((*who, *burned, *alpha_sold, *rate_bps)),
            _ => None,
        })
        .collect()
}

/// A funded account whose whole stake on `netuid` is `collateral`: once it is the
/// collateral of a long, the account is no staker of the subnet, so what the dissolution
/// pays it is what its long is paid.
fn holder(index: u64, netuid: NetUid, collateral: u64) -> U256 {
    let who = U256::from(7_000 + index);
    fund(&who, START_BALANCE);
    give_stake(who, long_hotkey(), netuid, collateral);
    who
}

/// Opens a long of `lift` for a fresh holder with `collateral`; returns the holder.
fn open_for(index: u64, netuid: NetUid, lift: u64, collateral: u64) -> U256 {
    let who = holder(index, netuid, collateral);
    assert_ok!(open_long(who, netuid, lift, collateral));
    assert_eq!(stake(who, netuid), 0);
    who
}

fn pot(netuid: NetUid) -> u64 {
    SubnetTAO::<Test>::get(netuid).to_u64()
}

#[test]
fn a_dissolution_settles_each_long_at_the_frozen_moving_price() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // Carol's collateral is worth more than she owes at the moving price, Dave's less.
        let carol = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        let dave = open_for(2, netuid, LIFT, LONG_COLLATERAL);
        // The moving price, the price the deregistration ranking reads, is above spot.
        set_moving(netuid, 0.25);
        step_lending(700);
        // Dave's collateral after it lost value: nothing but interest lowers the alpha of
        // a long, so the test writes his books. 300 alpha at 0.25 are worth 75 TAO.
        let dave_collateral = 300 * RAO;
        LongPositions::<Test>::mutate(netuid, dave, |pos| {
            let pos = pos.as_mut().unwrap();
            pos.collateral = dave_collateral;
            // Dave has paid no charge: his accrual starts where Carol's does.
            pos.accrual = long(carol, netuid).unwrap().accrual;
        });
        let s_dereg = moving(netuid);
        assert!(s_dereg > spot(netuid));
        let carol_pos = long(carol, netuid).unwrap();
        let balances = (balance(&carol), balance(&dave));
        let pot_before = pot(netuid);
        let pool_alpha_before = pool_alpha(netuid);
        let alpha_issued = alpha_issuance(netuid);
        let issued = tao_issuance();
        // The interest of the blocks since each long's last accrual. Carol's collateral
        // sells for more than her lifted TAO: the base rate. Dave's sells for less.
        let blocks = 700;
        let window = flat_rates(2_000, blocks);
        let carol_due = accrue_long(
            LIFT,
            sale(netuid, carol_pos.collateral),
            &window,
            carol_pos.accrual.remainder,
        )
        .owed;
        assert_eq!(carol_due, interest_at(LIFT, 2_000, blocks));
        let dave_due = accrue_long(
            LIFT,
            sale(netuid, dave_collateral),
            &window,
            carol_pos.accrual.remainder,
        )
        .owed;
        assert!(dave_due > carol_due);
        let dave_rate = rate_bps(
            2_000,
            20_000,
            u128::from(LIFT),
            u128::from(sale(netuid, dave_collateral)),
        );
        assert!(dave_rate > 2_000);

        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        assert!(settle_step(netuid));
        let events = lending_events();

        // The interest is settled at the settlement price: no collateral is sold into the
        // pool that is being dissolved. The TAO of the interest leaves the pot and is
        // burned.
        let mut charges = charged(&events);
        charges.sort();
        let mut expected = vec![
            (
                carol,
                carol_due,
                alpha_for_tao(carol_due, s_dereg).unwrap(),
                2_000,
            ),
            (
                dave,
                dave_due,
                alpha_for_tao(dave_due, s_dereg).unwrap(),
                dave_rate,
            ),
        ];
        expected.sort();
        assert_eq!(charges, expected);
        assert_eq!(pool_alpha(netuid), pool_alpha_before);
        assert_eq!(tao_issuance(), issued - carol_due - dave_due);
        // Carol: 5,000 alpha at 0.25 are worth 1,250 TAO, less the interest. She owes her
        // lifted TAO; that part stays for the stakers and she gets the rest.
        let carol_worth = value_floor(carol_pos.collateral, s_dereg);
        assert_eq!(carol_worth, 1_250 * RAO);
        let carol_value = carol_worth - carol_due;
        // Dave: 75 TAO, less the interest: less than he owes. All of it stays for the
        // stakers; he gets no collateral payout, and nothing is asked of him beyond it.
        let dave_worth = value_floor(dave_collateral, s_dereg);
        assert_eq!(dave_worth, 75 * RAO);
        let dave_value = dave_worth - dave_due;
        let mut seen = settled_longs(&events);
        seen.sort();
        let mut expected = vec![
            (carol, s_dereg, LIFT, carol_value - LIFT),
            (dave, s_dereg, dave_value, 0),
        ];
        expected.sort();
        assert_eq!(seen, expected);
        // Invariant 10: `paid + refund = V` for each long, and the holder has the refund.
        assert_eq!(balance(&carol), balances.0 + carol_value - LIFT);
        assert_eq!(balance(&dave), balances.1);

        // The worth of the collateral is paid out of the pot: the interest is burned, what
        // the longs owed is set apart for the stakers, the rest went to the holder, and
        // the pot is lower by all of it.
        let record = DissolvingSubnets::<Test>::get(netuid).unwrap();
        assert!(record.done);
        assert_eq!(record.price, s_dereg);
        assert_eq!(record.settled_tao, LIFT + dave_value);
        assert_eq!(record.pot_taken, carol_worth + dave_worth);
        assert_eq!(pot(netuid), pot_before - carol_worth - dave_worth);
        // No alpha was minted or burned; the lifted alpha and the collateral are retired
        // with the subnet and are paid nothing more.
        assert_eq!(alpha_issuance(netuid), alpha_issued);
        // Every record of the longs is gone.
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(lift_total(netuid), 0);
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(Expiries::<Test>::iter().count(), 0);
        assert!(HolderPositions::<Test>::get(carol).is_empty());
        assert_invariants();

        // The rest of the cleanup pays the stakers and drops the subnet's records.
        dissolve_rest(netuid);
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
        assert_eq!(lift_total(netuid), 0);
        // Neither holder is a staker: the cleanup paid them nothing more.
        assert_eq!(balance(&carol), balances.0 + carol_value - LIFT);
        assert_eq!(balance(&dave), balances.1);
        assert_invariants();
    });
}

#[test]
fn interest_above_the_worth_of_the_collateral_is_unpaid_and_takes_all_of_it() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        set_moving(netuid, 0.25);
        step_lending(700);
        // A collateral of a thousand rao: worth 250 rao at the settlement price, far less
        // than the interest, which is at the cap because it sells for next to nothing.
        LongPositions::<Test>::mutate(netuid, who, |pos| {
            pos.as_mut().unwrap().collateral = 1_000;
        });
        let due = interest_at(LIFT, 20_000, 700);
        let held = balance(&who);
        let issued = tao_issuance();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        assert!(settle_step(netuid));
        let events = lending_events();
        // All the worth of the collateral paid interest and was burned; the rest of the
        // interest is unpaid. Nothing is left for the stakers or for the holder.
        assert_eq!(charged(&events), vec![(who, 250, 1_000, 20_000)]);
        assert!(due > 250);
        assert_eq!(tao_issuance(), issued - 250);
        assert_eq!(settled_longs(&events), vec![(who, moving(netuid), 0, 0)]);
        assert_eq!(balance(&who), held);
        let record = DissolvingSubnets::<Test>::get(netuid).unwrap();
        assert_eq!((record.settled_tao, record.pot_taken), (0, 250));
        assert_invariants();
    });
}

#[test]
fn shorts_and_longs_settle_at_the_one_price_read_at_the_first_step() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard(alice(), netuid);
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        set_moving(netuid, 0.08);
        let frozen = moving(netuid);
        set_batch(1);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        // The first step settles the short, and reads the price.
        assert!(!settle_step(netuid));
        assert_eq!(
            DissolvingSubnets::<Test>::get(netuid).unwrap().price,
            frozen
        );
        assert!(long(who, netuid).is_some());
        assert!(position(alice(), netuid).is_none());
        // The moving price moves between two steps: the long still settles at the price
        // of the first step.
        set_moving(netuid, 0.5);
        System::set_block_number(System::block_number() + 5);
        assert!(settle_step(netuid));
        let events = lending_events();
        let short_price = events.iter().find_map(|event| match event {
            Event::ShortSettledOnDissolution { price, .. } => Some(*price),
            _ => None,
        });
        assert_eq!(short_price, Some(frozen));
        assert_eq!(
            settled_longs(&events),
            vec![(
                who,
                frozen,
                LIFT,
                value_floor(LONG_COLLATERAL, frozen) - LIFT
            )]
        );
        assert_invariants();
    });
}

#[test]
fn a_falling_subnet_pays_the_collateral_at_its_moving_price_and_not_at_spot() {
    let settle = |spot_price: f64, moving_price: f64| {
        let mut out = (0, 0);
        new_test_ext().execute_with(|| {
            let netuid = long_subnet();
            let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
            set_spot(netuid, spot_price);
            set_moving(netuid, moving_price);
            let frozen = moving(netuid);
            let events = dissolve_to_completion(netuid);
            let (settled, price, paid, refund) = settled_longs(&events)[0];
            assert_eq!((settled, price), (who, frozen));
            assert_eq!(paid + refund, value_floor(LONG_COLLATERAL, price));
            out = (paid, refund);
        });
        out
    };
    // Spot has fallen to 0.04 and the moving price is still at 0.07: 5,000 alpha are worth
    // 350 TAO at the moving price, not 200.
    let (paid, refund) = settle(0.04, 0.07);
    assert_eq!(paid, LIFT);
    assert!(refund.abs_diff(250 * RAO) <= 2_000);
    // The moving price below spot: 5,000 alpha at 0.01 are 50 TAO, less than the long owes.
    let (paid, refund) = settle(0.1, 0.01);
    assert!(paid.abs_diff(50 * RAO) <= 2_000);
    assert_eq!(refund, 0);
}

#[test]
fn a_pot_smaller_than_the_collateral_value_pays_what_it_holds() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        // A pile of collateral: 400,000 alpha at a moving price of 0.25 are 100,000 TAO,
        // twice what the pool holds.
        let first = open_for(1, netuid, LIFT, 400_000 * RAO);
        let second = open_for(2, netuid, LIFT, LONG_COLLATERAL);
        set_moving(netuid, 0.25);
        let pot_before = pot(netuid);
        assert!(value_floor(400_000 * RAO, moving(netuid)) > pot_before);
        let held = (balance(&first), balance(&second));
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        // Nothing fails. The walk visits the longs in storage order; whichever comes
        // first is paid, up to what the pot holds.
        assert!(settle_step(netuid));
        let seen = settled_longs(&lending_events());
        assert_eq!(seen.len(), 2);
        let total: u64 = seen.iter().map(|(_, _, paid, refund)| paid + refund).sum();
        assert!(total <= pot_before);
        let record = DissolvingSubnets::<Test>::get(netuid).unwrap();
        assert_eq!(record.pot_taken, total);
        assert_eq!(pot(netuid), pot_before - total);
        // The amounts in the events are the amounts that moved.
        for (who, _, _, refund) in &seen {
            let before = if *who == first { held.0 } else { held.1 };
            assert_eq!(balance(who), before + refund);
        }
        // The big long was paid no more than the pot: its value is far above it.
        let (_, _, paid, refund) = seen.iter().find(|entry| entry.0 == first).unwrap();
        assert!(paid + refund <= pot_before);
        assert!(paid + refund < value_floor(400_000 * RAO, moving(netuid)));
        assert_invariants();
        // The cleanup still ends.
        dissolve_rest(netuid);
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
    });
}

#[test]
fn the_walk_settles_shorts_and_longs_in_batches_and_lowers_the_pot_once() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap(netuid);
        uncap_longs();
        for index in 0..3 {
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(trader(index)),
                netuid,
                120 * RAO,
                48 * RAO,
                0
            ));
        }
        let holders: Vec<U256> = (0..4)
            .map(|index| open_for(index, netuid, 20 * RAO, LONG_COLLATERAL))
            .collect();
        set_batch(2);
        let pot_before = pot(netuid);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let value = value_floor(LONG_COLLATERAL, moving(netuid));
        let mut meter = WeightMeter::new();
        let mut left = Vec::new();
        let mut steps = 0;
        loop {
            steps += 1;
            let before = meter.consumed();
            let done = Lending::settle_at_dissolution(netuid, &mut meter);
            left.push(TotalPositions::<Test>::get());
            // Every step takes the weight of the visits it made.
            let visits = if steps <= 3 { 2 } else { 1 };
            assert_eq!(
                meter.consumed() - before,
                Lending::settlement_weight(visits)
            );
            if done {
                break;
            }
            // The pot is not lowered while the walk runs: every long reads the same pool.
            assert_eq!(pot(netuid), pot_before);
            System::set_block_number(System::block_number() + 1);
        }
        // Seven positions, two a step, the shorts first.
        assert_eq!(left, vec![5, 3, 1, 0]);
        // The pot is lowered once, by the worth of every long's collateral.
        assert_eq!(pot(netuid), pot_before - 4 * value);
        let record = DissolvingSubnets::<Test>::get(netuid).unwrap();
        assert_eq!(record.pot_taken, 4 * value);
        assert!(record.done);
        // A step after the end is done at once, settles nothing and lowers nothing.
        System::reset_events();
        assert!(settle_step(netuid));
        assert!(lending_events().is_empty());
        assert_eq!(pot(netuid), pot_before - 4 * value);
        for who in holders {
            assert!(long(who, netuid).is_none());
        }
        assert_invariants();
    });
}

#[test]
fn every_long_pays_interest_up_to_the_first_step_whichever_step_reaches_it() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let holders: Vec<U256> = (0..3)
            .map(|index| open_for(index, netuid, LIFT, LONG_COLLATERAL))
            .collect();
        step_lending(400);
        set_batch(1);
        let price = moving(netuid);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        // Three steps, many blocks apart.
        for _ in 0..3 {
            settle_step(netuid);
            System::set_block_number(System::block_number() + 1_000);
        }
        // Each paid the 400 blocks before the first step, and not the blocks it waited,
        // at the one settlement price.
        let due = interest_at(LIFT, 2_000, 400);
        let alpha = alpha_for_tao(due, price).unwrap();
        let mut charges = charged(&lending_events());
        charges.sort();
        let mut expected: Vec<_> = holders
            .iter()
            .map(|who| (*who, due, alpha, 2_000))
            .collect();
        expected.sort();
        assert_eq!(charges, expected);
        for who in holders {
            assert!(long(who, netuid).is_none());
        }
        assert_invariants();
    });
}

#[test]
fn the_stakers_are_paid_what_the_longs_owed_on_top_of_their_share_of_the_pot() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        set_moving(netuid, 0.25);
        // The stakers of the subnet: Alice, Bob, Carol and Dave, each with `START_STAKE` on
        // the one hotkey.
        let stakers = [alice(), bob(), carol(), dave()];
        let staked: u128 =
            u128::from(TotalHotkeyAlpha::<Test>::get(long_hotkey(), netuid).to_u64());
        assert_eq!(staked, 4 * u128::from(START_STAKE));
        let before: u64 = stakers.iter().map(balance).sum();
        let pot_before = pot(netuid);
        let frozen = moving(netuid);
        let value = value_floor(LONG_COLLATERAL, frozen);
        let held = balance(&who);
        // The pool's own alpha has a share of the pot too; the long's alpha has none.
        let protocol: u128 = u128::from(SubnetAlphaIn::<Test>::get(netuid).to_u64())
            + u128::from(SubnetProtocolAlpha::<Test>::get(netuid).to_u64());

        let events = dissolve_to_completion(netuid);
        assert_eq!(
            settled_longs(&events),
            vec![(who, frozen, LIFT, value - LIFT)]
        );
        // The holder got the rest of the value, and no share of the pot: the collateral is
        // paid once.
        assert_eq!(balance(&who), held + value - LIFT);
        // The stakers got what the long owed, all of it, and their share of the pot that
        // was left after the long's collateral was paid out of it.
        let pot_share = u128::from(pot_before - value) * staked / (staked + protocol);
        let gain = u128::from(stakers.iter().map(balance).sum::<u64>() - before);
        let expected = u128::from(LIFT) + pot_share;
        assert!(
            gain <= expected && gain + 8 >= expected,
            "{gain} against {expected}"
        );
        assert_invariants();
    });
}

#[test]
fn a_subnet_with_longs_only_and_no_stakers_still_finishes() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        step_lending(100);
        let events = dissolve_to_completion(netuid);
        assert_eq!(settled_longs(&events).len(), 1);
        assert!(long(who, netuid).is_none());
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
        assert_eq!(lift_total(netuid), 0);
        assert_invariants();
    });
}
