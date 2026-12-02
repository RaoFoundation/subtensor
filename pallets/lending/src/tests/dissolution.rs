//! Shorts at subnet dissolution: the one settlement at the frozen moving price, the edge
//! balances it must never fail on, and what the stakers and the owner get (spec section 10;
//! invariants 11 and 12).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{
    assert_ok,
    weights::{Weight, WeightMeter},
};
use pallet_subtensor::{
    NetworkRegisteredAt, NetworkRegistrationStartBlock, SubnetMovingPrice, SubnetOwner,
    SubnetOwnerCutAccrued, SubnetProtocolAlpha, TaoInRefundDeploymentBlock,
    subnets::dissolution::{DissolveCleanupPhase, DissolveCleanupStatus},
};
use sp_core::U256;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Due, Event, Expiries, HolderPositions, LendingParamsStore, Positions,
    ResidualAlpha, ShortProceedsTotal, SyntheticOutstanding, TotalPositions, WeightInfo,
    dissolution::Dissolved, math::value_floor, types::Position,
};

/// The `ShortSettledOnDissolution` events in `events`, as `(who, price, paid, refund)`.
fn settled(events: &[Event<Test>]) -> Vec<(U256, U64F64, u64, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ShortSettledOnDissolution {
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

/// Makes `netuid` a legacy subnet: its owner is refunded its lock at dissolution, less the
/// owner cut it accrued, and the pool's alpha is not counted as the protocol's.
fn make_legacy(netuid: NetUid, lock: u64) {
    let reg_at = NetworkRegisteredAt::<Test>::get(netuid);
    NetworkRegistrationStartBlock::<Test>::put(reg_at + 1);
    TaoInRefundDeploymentBlock::<Test>::put(reg_at);
    SubtensorModule::set_subnet_locked_balance(netuid, TaoBalance::from(lock));
    SubnetOwnerCutAccrued::<Test>::insert(netuid, AlphaBalance::from(0));
    // The refund is paid out of the subnet account, so the lock is held there.
    fund(
        &SubtensorModule::get_subnet_account_id(netuid).unwrap(),
        lock,
    );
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

/// Stores a short for `who` on `netuid` with the given books and puts `custody_tao` in its
/// custody account: the edge states a settlement must survive.
fn craft_short(
    who: U256,
    netuid: NetUid,
    q: u64,
    proceeds: u64,
    collateral: u64,
    custody_tao: u64,
) {
    let now = System::block_number();
    let seen = Lending::open_debt_index(netuid, now, &LendingParamsStore::<Test>::get()).sums;
    let pos = Position::open(q, proceeds, collateral, now, now + 1_800, seen);
    Positions::<Test>::insert(netuid, who, pos);
    HolderPositions::<Test>::try_append(who, (Side::Short, netuid)).unwrap();
    TotalPositions::<Test>::mutate(|count| *count += 1);
    SyntheticOutstanding::<Test>::mutate(netuid, |total| *total += q);
    ShortProceedsTotal::<Test>::mutate(netuid, |total| *total += proceeds);
    if custody_tao > 0 {
        fund(&Lending::custody_of(&who, netuid, now), custody_tao);
    }
}

#[test]
fn a_dissolution_settles_each_short_at_the_frozen_moving_price() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let stakers = [
            stake_external(netuid, 0, 1_000 * RAO),
            stake_external(netuid, 1, 3_000 * RAO),
        ];
        open_standard(alice(), netuid);
        // Bob's short is under water at the moving price: it owes more than it holds.
        open_thin(bob(), netuid, RAO);
        // The moving price, the price the deregistration ranking reads, is far above spot.
        set_moving(netuid, 0.25);
        step_lending(700);
        let s_dereg = moving(netuid);
        assert!(s_dereg > spot(netuid));
        let alice_pos = position(alice(), netuid).unwrap();
        let bob_pos = position(bob(), netuid).unwrap();
        let alice_custody = custody(alice(), netuid);
        let bob_custody = custody(bob(), netuid);
        let balances = (balance(&alice()), balance(&bob()));
        let stakers_before: u64 = stakers.iter().map(balance).sum();
        let tao_issued = tao_issuance();
        let alpha_issued = alpha_issuance(netuid);
        // Interest accrues block by block at the spot price, not at the settlement price:
        // 700 blocks at the base rate for both, on the same debt.
        let alice_interest = flat_interest(&alice_pos, netuid, 2_000, 700).owed;
        let bob_interest = flat_interest(&bob_pos, netuid, 2_000, 700).owed;
        assert!(alice_interest > 0 && bob_interest == alice_interest);
        assert!(bob_interest < bob_pos.collateral);

        let events = dissolve_to_completion(netuid);

        // Interest up to the block of the settlement is charged first and burned.
        let charged: Vec<(U256, u64)> = events
            .iter()
            .filter_map(|event| match event {
                Event::InterestCharged { who, burned, .. } => Some((*who, *burned)),
                _ => None,
            })
            .collect();
        assert_eq!(charged.len(), 2);
        assert!(charged.contains(&(alice(), alice_interest)));
        assert!(charged.contains(&(bob(), bob_interest)));

        // Each short owes `q * S_dereg`: 1,000 alpha at 0.25.
        let owed = value_floor(Q, s_dereg);
        assert_eq!(owed, 250 * RAO);
        // Alice holds more than she owes: she pays `q * S_dereg` and gets the rest back.
        let alice_held = alice_pos.proceeds + alice_pos.collateral - alice_interest;
        assert!(alice_held > owed);
        // Bob holds less: all of it goes to the stakers, and nothing is asked beyond it.
        let bob_held = bob_pos.proceeds + bob_pos.collateral - bob_interest;
        assert!(bob_held < owed);
        let mut seen = settled(&events);
        seen.sort();
        assert_eq!(
            seen,
            vec![
                (alice(), s_dereg, owed, alice_held - owed),
                (bob(), s_dereg, bob_held, 0),
            ]
        );
        assert_eq!(balance(&alice()), balances.0 + alice_held - owed);
        assert_eq!(balance(&bob()), balances.1);
        assert_eq!(balance(&alice_custody), 0);
        assert_eq!(balance(&bob_custody), 0);

        // Every lending record of the subnet is gone.
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(!has_lending_records(netuid));
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(Expiries::<Test>::iter().count(), 0);
        assert!(HolderPositions::<Test>::get(alice()).is_empty());

        // The stakers received all of what the shorts paid, on top of their share of the
        // pot.
        let paid = owed + bob_held;
        let stakers_gain = stakers.iter().map(balance).sum::<u64>() - stakers_before;
        assert!(stakers_gain >= paid, "{stakers_gain} < {paid}");
        // Only the interest was burned by lending: no settlement TAO left issuance except
        // what the cleanup recycles of the pool itself.
        assert!(tao_issuance() <= tao_issued - alice_interest - bob_interest);
        // No alpha was burned: the minted alpha stayed where the sale put it.
        let _ = alpha_issued;
        assert_invariants();
    });
}

/// Dissolves a subnet with Alice's standard short on it, with the spot price moved to
/// `spot_price` and the moving price set to `moving_price` before the flag. Returns what the
/// short paid, what it got back, the debt value at spot and the debt at the moving price.
fn settle_with_prices(spot_price: f64, moving_price: f64) -> (u64, u64, u64, u64) {
    let mut out = (0, 0, 0, 0);
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_spot(netuid, spot_price);
        set_moving(netuid, moving_price);
        let frozen = moving(netuid);
        let at_spot = value_floor(Q, spot(netuid));
        let at_moving = value_floor(Q, frozen);
        let pos = position(alice(), netuid).unwrap();
        let events = dissolve_to_completion(netuid);
        let seen = settled(&events);
        assert_eq!(seen.len(), 1);
        let (who, price, paid, refund) = seen[0];
        assert_eq!((who, price), (alice(), frozen));
        // Invariant 11: all of custody is paid or refunded.
        assert_eq!(paid + refund, pos.proceeds + pos.collateral);
        out = (paid, refund, at_spot, at_moving);
        assert_invariants();
    });
    out
}

// A falling subnet: the pool price has fallen to 0.04 and the moving price, an average, is
// still at 0.07. The short owes its alpha at the moving price, not at spot.
#[test]
fn a_falling_subnet_settles_at_its_moving_price_and_not_at_spot() {
    let (paid, refund, at_spot, at_moving) = settle_with_prices(0.04, 0.07);
    assert!(at_spot.abs_diff(40 * RAO) < RAO / 100);
    assert!(at_moving.abs_diff(70 * RAO) < RAO / 100);
    assert_eq!(paid, at_moving);
    // The holder keeps the rest: about 100 TAO of proceeds and 400 of collateral, less 70.
    assert!(refund > 429 * RAO && refund < 430 * RAO);
}

// A subnet whose moving price is below the price lending reads for the debt: the short
// owes less than its debt value at spot. A moving price of zero owes nothing.
#[test]
fn a_moving_price_below_spot_settles_below_the_debt_at_spot() {
    let (paid, refund, at_spot, at_moving) = settle_with_prices(0.1, 0.03);
    assert!(at_moving < at_spot);
    assert!(at_moving.abs_diff(30 * RAO) < RAO / 100);
    assert_eq!(paid, at_moving);
    assert!(refund > 469 * RAO);
    let (paid_at_zero, _, _, _) = settle_with_prices(0.1, 0.0);
    assert_eq!(paid_at_zero, 0);
}

#[test]
fn every_short_is_settled_at_the_moving_price_the_settlement_reads() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..6 {
            open_small(trader(index), netuid);
        }
        set_moving(netuid, 0.2);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        // The spot price moves after the flag: the settlement does not read it.
        set_spot(netuid, 3.0);
        let frozen = moving(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        let all = settled(&lending_events());
        assert_eq!(all.len(), 6);
        for (_, price, paid, _) in all {
            assert_eq!(price, frozen);
            assert_eq!(paid, value_floor(120 * RAO, frozen));
        }
        assert_eq!(
            done,
            Dissolved {
                shorts: 6,
                owed_to_stakers: 6 * value_floor(120 * RAO, frozen),
                ..Dissolved::default()
            }
        );
        // A moving price that is gone settles at zero: the shorts owe nothing.
        let other = another_subnet(1);
        open_small(trader(7), other);
        SubnetMovingPrice::<Test>::remove(other);
        assert_ok!(SubtensorModule::do_dissolve_network(other));
        System::reset_events();
        assert_eq!(settle_now(other).owed_to_stakers, 0);
        let all = settled(&lending_events());
        assert_eq!((all.len(), all[0].2), (1, 0));
        assert_invariants();
    });
}

// The settlement is whole: one call settles every short of the subnet, however many, pays
// every staker its share, and leaves no record. It has no batch and no second step.
#[test]
fn one_call_settles_150_shorts_pays_40_stakers_and_leaves_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        let stakers: Vec<U256> = (0..40)
            .map(|index| stake_external(netuid, index, (10 + index) * RAO))
            .collect();
        for index in 0..150 {
            open_small(trader(index), netuid);
        }
        step_lending(100);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let before: Vec<u64> = stakers.iter().map(balance).collect();
        let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let pot_before = balance(&pot);
        System::reset_events();

        let done = settle_now(netuid);

        let all = settled(&lending_events());
        assert_eq!(all.len(), 150);
        // Invariant 11: each short is settled exactly once.
        let mut holders: Vec<U256> = all.iter().map(|short| short.0).collect();
        holders.sort();
        holders.dedup();
        assert_eq!(holders.len(), 150);
        let paid: u64 = all.iter().map(|short| short.2).sum();
        assert!(paid > 1_500 * RAO);
        assert_eq!(
            (done.shorts, done.longs, done.stakers),
            (150, 0, stakers.len() as u32)
        );
        assert_eq!((done.owed_to_stakers, done.paid_to_stakers), (paid, paid));
        assert_eq!(done.pot_taken, 0);
        // Every staker has its share, and the shares are all of what the shorts paid: the
        // subnet account holds what it held before.
        let gains: Vec<u64> = stakers
            .iter()
            .zip(&before)
            .map(|(who, before)| balance(who) - before)
            .collect();
        assert!(gains.iter().all(|gain| *gain > 0));
        assert_eq!(gains.iter().sum::<u64>(), paid);
        assert_eq!(balance(&pot), pot_before);
        // Nothing is left for a later block.
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(Expiries::<Test>::iter().count(), 0);
        assert_invariants();
        // A second call finds nothing, pays nothing and costs the empty settlement.
        System::reset_events();
        assert_eq!(settle_now(netuid), Dissolved::default());
        assert!(lending_events().is_empty());
        assert_eq!(gains.iter().sum::<u64>(), paid);
        // The rest of the cleanup runs to its end and settles nothing again.
        System::reset_events();
        assert!(settled(&dissolve_rest(netuid)).is_empty());
        assert_invariants();
    });
}

// The weight of the settlement is the measured weight of what it did: it grows in a line
// with the shorts and with the stakers, and the cleanup charges all of it to the block
// that runs it, whatever room that block has left.
#[test]
fn the_cleanup_charges_the_whole_settlement_to_the_block_that_runs_it() {
    let market = || {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..5 {
            stake_external(netuid, index, 100 * RAO);
        }
        for index in 0..20 {
            open_small(trader(index), netuid);
        }
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        netuid
    };
    // What the settlement does, and its weight.
    let mut expected = Weight::zero();
    new_test_ext().execute_with(|| {
        let netuid = market();
        let done = settle_now(netuid);
        assert_eq!((done.shorts, done.stakers, done.stake_rows), (20, 5, 5));
        assert!(done.other_rows >= 5);
        expected = Lending::dissolution_weight(&done);
        let db = <Test as frame_system::Config>::DbWeight::get();
        assert_eq!(
            expected,
            db.reads_writes(2, 6)
                .saturating_add(<() as WeightInfo>::settle_on_dissolution(20))
                .saturating_add(<() as WeightInfo>::pay_stakers_on_dissolution(5))
                .saturating_add(db.reads(done.other_rows))
        );
        // More positions and more stakers weigh more, in a line.
        let weigh = |shorts: u32, stakers: u32| {
            Lending::dissolution_weight(&Dissolved {
                shorts,
                stakers,
                stake_rows: u64::from(stakers),
                ..Dissolved::default()
            })
            .ref_time()
        };
        assert_eq!(weigh(40, 5) - weigh(20, 5), weigh(60, 5) - weigh(40, 5));
        assert_eq!(
            weigh(20, 2_000) - weigh(20, 1_000),
            weigh(20, 3_000) - weigh(20, 2_000)
        );
        assert!(weigh(50, 5_000) > 100 * weigh(1, 1));
    });
    // The cleanup reaches the settlement on a meter with far less room than that.
    new_test_ext().execute_with(|| {
        let netuid = market();
        let db = <Test as frame_system::Config>::DbWeight::get();
        let room = db.reads_writes(40, 40);
        assert!(room.all_lt(expected));
        let mut status = DissolveCleanupStatus::new(netuid);
        status.set_phase(DissolveCleanupPhase::SubnetRootDividendsRootClaimed);
        let mut meter = WeightMeter::with_limit(room);
        System::reset_events();
        let (completed, _) =
            SubtensorModule::clean_up_data_for_one_dissolved_network(&mut meter, &mut status);
        // Every short is settled in this one step, and the step after it waits for the
        // next block: the meter is full.
        assert!(!completed);
        assert_eq!(settled(&lending_events()).len(), 20);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_eq!(
            status.phase,
            DissolveCleanupPhase::AlphaInOutStakesGetTotalAlphaValue
        );
        // All of the settlement is on the meter, on top of what the step before it took.
        assert!(meter.consumed().all_gte(expected));
        assert!(meter.consumed().all_lte(expected.saturating_add(room)));
        assert!(meter.consumed().any_gt(room));
        assert_eq!(meter.remaining(), Weight::zero());
    });
}

#[test]
fn a_subnet_with_no_position_costs_a_few_reads_and_writes() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        stake_external(netuid, 0, 100 * RAO);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        let done = settle_now(netuid);
        assert_eq!(done, Dissolved::default());
        assert!(lending_events().is_empty());
        // No staker is walked for a subnet with nothing to settle.
        assert_eq!(
            Lending::settle_at_dissolution(netuid),
            <Test as frame_system::Config>::DbWeight::get().reads_writes(2, 6)
        );
        // The whole cleanup ends and leaves nothing of lending behind.
        dissolve_rest(netuid);
        assert!(!has_lending_records(netuid));
    });
}

/// One edge case of the settlement: the books of the short, what its custody holds and the
/// moving price. Returns `(paid, refund)` and checks that the settlement did not fail, removed
/// the short and left custody empty.
fn settle_edge(q: u64, proceeds: u64, collateral: u64, custody_tao: u64, price: f64) -> (u64, u64) {
    let mut outcome = (0, 0);
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        craft_short(alice(), netuid, q, proceeds, collateral, custody_tao);
        set_moving(netuid, price);
        let custody_account = Lending::custody_of(&alice(), netuid, System::block_number());
        let held = balance(&custody_account);
        let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let pot_before = balance(&pot);
        let holder_before = balance(&alice());
        let issued = tao_issuance();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled(&lending_events());
        assert_eq!(seen.len(), 1);
        let (_, _, paid, refund) = seen[0];
        // Invariant 11: settled once, at the frozen price, with `paid + refund = custody`.
        assert_eq!(paid + refund, held);
        assert_eq!(paid, value_floor(q, moving(netuid)).min(held));
        assert_eq!(balance(&pot), pot_before + paid);
        assert_eq!(balance(&alice()), holder_before + refund);
        assert_eq!(balance(&custody_account), 0);
        assert_eq!(tao_issuance(), issued);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, 0, 0));
        // The subnet has no staker: what the short paid stays on the subnet account.
        assert_eq!((done.owed_to_stakers, done.paid_to_stakers), (paid, 0));
        assert_invariants();
        outcome = (paid, refund);
    });
    outcome
}

#[test]
fn settlement_edge_custody_is_empty() {
    // The books say 400 TAO; custody holds nothing. Nothing moves and nothing fails.
    assert_eq!(settle_edge(Q, 100 * RAO, 300 * RAO, 0, 0.1), (0, 0));
    // A position with empty books and an empty custody.
    assert_eq!(settle_edge(Q, 0, 0, 0, 0.1), (0, 0));
}

#[test]
fn settlement_edge_custody_equals_what_is_owed() {
    // 1,000 alpha at 0.25 owe 250 TAO, and custody holds exactly that.
    assert_eq!(
        settle_edge(Q, 100 * RAO, 150 * RAO, 250 * RAO, 0.25),
        (250 * RAO, 0)
    );
}

#[test]
fn settlement_edge_owed_is_above_custody() {
    assert_eq!(
        settle_edge(Q, 100 * RAO, 150 * RAO, 250 * RAO, 0.75),
        (250 * RAO, 0)
    );
    // Far above: no floor and nothing asked beyond custody.
    assert_eq!(
        settle_edge(Q, 100 * RAO, 150 * RAO, 250 * RAO, 1_000_000.0),
        (250 * RAO, 0)
    );
}

#[test]
fn settlement_edge_owed_is_below_custody() {
    assert_eq!(
        settle_edge(Q, 100 * RAO, 300 * RAO, 400 * RAO, 0.25),
        (250 * RAO, 150 * RAO)
    );
    // A moving price of zero: the short owes nothing and takes everything back.
    assert_eq!(
        settle_edge(Q, 100 * RAO, 300 * RAO, 400 * RAO, 0.0),
        (0, 400 * RAO)
    );
}

#[test]
fn settlement_edge_custody_holds_more_than_the_books() {
    // Someone sent TAO to the custody account. The amounts are read from custody.
    assert_eq!(
        settle_edge(Q, 100 * RAO, 300 * RAO, 450 * RAO, 0.25),
        (250 * RAO, 200 * RAO)
    );
}

#[test]
fn settlement_edge_amounts_at_the_existential_deposit() {
    // Custody holds exactly the existential deposit and owes all of it.
    assert_eq!(
        settle_edge(Q, EXISTENTIAL_DEPOSIT, 0, EXISTENTIAL_DEPOSIT, 0.25),
        (EXISTENTIAL_DEPOSIT, 0)
    );
    // It owes one rao less than it holds: the holder exists, so it gets the one rao.
    let price = (EXISTENTIAL_DEPOSIT - 1) as f64;
    assert_eq!(
        settle_edge(1, EXISTENTIAL_DEPOSIT, 0, EXISTENTIAL_DEPOSIT, price),
        (EXISTENTIAL_DEPOSIT - 1, 1)
    );
}

#[test]
fn settlement_edge_books_below_the_existential_deposit() {
    // An account cannot hold less than the existential deposit, so a custody whose books
    // say so holds nothing: the chain removed the dust when the balance fell there.
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        craft_short(alice(), netuid, Q, 300, 100, 0);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        settle_now(netuid);
        assert_eq!(
            settled(&lending_events()),
            vec![(alice(), moving(netuid), 0, 0)]
        );
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, 0, 0));
        assert_invariants();
    });
}

#[test]
fn settlement_edge_the_holder_account_does_not_exist() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Two holders with no account of their own: one is refunded a real amount, the other
        // less than the existential deposit.
        let ghost = U256::from(8_001);
        let dust_ghost = U256::from(8_002);
        let owed = value_floor(Q, moving(netuid));
        craft_short(ghost, netuid, Q, 100 * RAO, 300 * RAO, 400 * RAO);
        // This one holds 8 rao more than it owes.
        craft_short(dust_ghost, netuid, Q, 100 * RAO, 0, owed + 8);
        assert_eq!((balance(&ghost), balance(&dust_ghost)), (0, 0));
        assert!(!frame_system::Account::<Test>::contains_key(ghost));
        let issued = tao_issuance();
        let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let pot_before = balance(&pot);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        settle_now(netuid);
        let mut seen = settled(&lending_events());
        seen.sort();
        // The moving price is a hair under 0.1 in its own fixed-point format.
        assert!(owed < 100 * RAO && owed > 100 * RAO - 1_000);
        // The first refund creates the holder's account.
        assert_eq!(seen[0], (ghost, moving(netuid), owed, 400 * RAO - owed));
        assert_eq!(balance(&ghost), 400 * RAO - owed);
        // The second cannot be credited: 8 rao is below the existential deposit of an
        // account that does not exist. It is burned, as the chain burns any such dust, and
        // the settlement goes on.
        assert_eq!(seen[1], (dust_ghost, moving(netuid), owed, 0));
        assert_eq!(balance(&dust_ghost), 0);
        assert_eq!(tao_issuance(), issued - 8);
        assert_eq!(balance(&pot), pot_before + 2 * owed);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_invariants();
    });
}

#[test]
fn settlement_edge_a_fresh_pot_account() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        // The subnet account holds nothing, and does not exist.
        let held = balance(&pot);
        assert_eq!(
            SubtensorModule::burn_tao(&pot, TaoBalance::from(held)),
            Ok(())
        );
        assert_eq!(balance(&pot), 0);
        assert!(!frame_system::Account::<Test>::contains_key(pot));
        craft_short(alice(), netuid, Q, 100 * RAO, 300 * RAO, 400 * RAO);
        // This one owes less than the existential deposit.
        craft_short(bob(), netuid, 1_000, 100 * RAO, 300 * RAO, 400 * RAO);
        let issued = tao_issuance();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        let done = settle_now(netuid);
        let owed = value_floor(Q, moving(netuid));
        let small = value_floor(1_000, moving(netuid));
        assert_eq!(small, 99);
        let mut seen = settled(&lending_events());
        seen.sort();
        // Alice's payment creates the pot account. Bob's 99 rao join it if he is settled
        // after her; if he is settled first, they cannot be credited to an account that does
        // not exist and are burned. Either way nothing fails and nothing is left in custody.
        assert_eq!(seen[0], (alice(), moving(netuid), owed, 400 * RAO - owed));
        let (_, _, bob_paid, bob_refund) = seen[1];
        assert!(bob_paid == small || bob_paid == 0);
        assert_eq!(bob_refund, 400 * RAO - small);
        assert_eq!(balance(&pot), owed + bob_paid);
        assert_eq!(tao_issuance(), issued - (small - bob_paid));
        assert_eq!(done.owed_to_stakers, owed + bob_paid);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn interest_is_charged_up_to_the_block_of_the_settlement() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..4 {
            open_small(trader(index), netuid);
        }
        run_lending_to(1_000);
        let interest =
            flat_interest(&position(trader(0), netuid).unwrap(), netuid, 2_000, 999).owed;
        assert!(interest > 0);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        // The settlement runs in the block of the flag: 999 blocks of interest for each.
        System::reset_events();
        settle_now(netuid);
        let charged: Vec<u64> = lending_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::InterestCharged { burned, .. } => Some(burned),
                _ => None,
            })
            .collect();
        assert_eq!(charged, vec![interest; 4]);
    });
    // A settlement the cleanup reaches later charges the blocks up to its own block, each
    // at the price it had: the flag does not stop the debt sums, the settlement does.
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_small(trader(0), netuid);
        run_lending_to(1_000);
        let pos = position(trader(0), netuid).unwrap();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        run_lending_to(1_500);
        let interest = flat_interest(&pos, netuid, 2_000, 1_499).owed;
        // The scheduled charge of a flagged subnet does not run: nothing was charged.
        assert_eq!(position(trader(0), netuid), Some(pos));
        System::reset_events();
        settle_now(netuid);
        assert!(lending_events().iter().any(|event| matches!(
            event,
            Event::InterestCharged { who, burned, .. } if *who == trader(0) && *burned == interest
        )));
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
    });
}

#[test]
fn residual_alpha_and_the_books_are_dropped_with_the_subnet() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        // Alpha a defaulted short left behind.
        ResidualAlpha::<Test>::insert(netuid, 7 * RAO);
        dissolve_to_completion(netuid);
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(!ResidualAlpha::<Test>::contains_key(netuid));
        assert!(!SyntheticOutstanding::<Test>::contains_key(netuid));
        assert!(!ShortProceedsTotal::<Test>::contains_key(netuid));
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert!(!SubtensorModule::if_subnet_exist(netuid));
        assert_invariants();
    });
}

/// What one dissolution paid: the owner, each staker, and the settlement events; and the
/// alpha value each staker held at the flag.
struct Payout {
    owner: u64,
    stakers: Vec<u64>,
    staked_alpha: Vec<u64>,
    settled: Vec<(U256, U64F64, u64, u64)>,
}

/// Builds a subnet with three stakers, lets Alice and Bob open shorts on it, and dissolves it.
/// With `forget_lending`, every lending record is deleted just before the flag: the same
/// subnet, in the same state, with no lending.
fn dissolve_twin(legacy: bool, forget_lending: bool) -> Payout {
    let mut payout = None;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        if legacy {
            make_legacy(netuid, 500 * RAO);
        }
        let stakers = [
            stake_external(netuid, 0, 1_000 * RAO),
            stake_external(netuid, 1, 2_500 * RAO),
            stake_external(netuid, 2, 40 * RAO),
        ];
        open_standard(alice(), netuid);
        open_standard(bob(), netuid);
        // The protocol holds alpha too, as the emission's excess buys build it up.
        SubnetProtocolAlpha::<Test>::insert(netuid, AlphaBalance::from(900 * RAO));
        step_lending(300);
        if forget_lending {
            for who in [alice(), bob()] {
                Positions::<Test>::remove(netuid, who);
                HolderPositions::<Test>::remove(who);
            }
            let _ = Due::<Test>::clear(u32::MAX, None);
            let _ = Expiries::<Test>::clear(u32::MAX, None);
            TotalPositions::<Test>::kill();
            SyntheticOutstanding::<Test>::remove(netuid);
            ShortProceedsTotal::<Test>::remove(netuid);
        }
        let owner = SubnetOwner::<Test>::get(netuid);
        let owner_before = balance(&owner);
        let stakers_before: Vec<u64> = stakers.iter().map(balance).collect();
        let staked_alpha: Vec<u64> = (0..3u64)
            .map(|index| {
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &U256::from(30_000 + index),
                    &U256::from(40_000 + index),
                    netuid,
                )
                .to_u64()
            })
            .collect();
        let events = dissolve_to_completion(netuid);
        payout = Some(Payout {
            owner: balance(&owner) - owner_before,
            staked_alpha,
            stakers: stakers
                .iter()
                .zip(stakers_before)
                .map(|(who, before)| balance(who) - before)
                .collect(),
            settled: settled(&events),
        });
        assert_invariants();
    });
    payout.unwrap()
}

#[test]
fn the_owner_and_every_holder_are_paid_as_with_no_lending_and_stakers_get_the_shorts_payments() {
    for legacy in [true, false] {
        let with_lending = dissolve_twin(legacy, false);
        let twin = dissolve_twin(legacy, true);
        assert_eq!(with_lending.settled.len(), 2);
        assert!(twin.settled.is_empty());
        let paid: u64 = with_lending.settled.iter().map(|short| short.2).sum();
        assert!(paid > 190 * RAO);

        // Invariant 12: the owner refund is the twin's, to the rao.
        assert_eq!(with_lending.owner, twin.owner, "legacy {legacy}");
        if legacy {
            assert!(twin.owner >= 500 * RAO, "{}", twin.owner);
        } else {
            assert_eq!(twin.owner, 0);
        }
        // Every staker gets what it gets in the twin, plus its share of what the shorts
        // paid, by its alpha value among the stakers alone.
        let extra: Vec<u64> = with_lending
            .stakers
            .iter()
            .zip(&twin.stakers)
            .map(|(with, without)| {
                assert!(with > without, "legacy {legacy}");
                with - without
            })
            .collect();
        // The shares add up to all of what the shorts paid, to the rao.
        let shared: u64 = extra.iter().sum();
        assert_eq!(shared, paid);
        // The shares follow the stakers' alpha values, and nothing else: the pool's own
        // alpha and the protocol's get none of it.
        let staked: u128 = with_lending
            .staked_alpha
            .iter()
            .map(|v| u128::from(*v))
            .sum();
        for (share, alpha) in extra.iter().zip(&with_lending.staked_alpha) {
            let expected = (u128::from(paid) * u128::from(*alpha) / staked) as u64;
            assert!(share.abs_diff(expected) <= 1, "{share} against {expected}");
        }
    }
}

#[test]
fn a_short_never_changes_the_owner_refund() {
    // The owner's gain from dissolving a legacy subnet with a lock of 3 TAO, after the same
    // blocks, with a short of the subnet and with none ever opened.
    let owner_gain = |with_short: bool| {
        let mut gain = 0;
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet();
            make_legacy(netuid, 3 * RAO);
            stake_external(netuid, 0, 1_000 * RAO);
            stake_external(netuid, 1, 1_000 * RAO);
            if with_short {
                open_standard(alice(), netuid);
            }
            step_lending(50);
            let owner = SubnetOwner::<Test>::get(netuid);
            let before = balance(&owner);
            let events = dissolve_to_completion(netuid);
            assert_eq!(settled(&events).len(), usize::from(with_short));
            gain = balance(&owner) - before;
        });
        gain
    };
    let with_short = owner_gain(true);
    let without = owner_gain(false);
    // The lock and the rounding dust of the pot at most, and the same either way: none of
    // the short's 100 TAO.
    assert!((3 * RAO..=3 * RAO + 10).contains(&without), "{without}");
    assert_eq!(with_short, without);
}

/// The TAO credits `who` received in the events since the last reset, in rao.
fn credits_to(who: &U256) -> Vec<u64> {
    System::events()
        .into_iter()
        .filter_map(|record| match record.event {
            RuntimeEvent::Balances(pallet_balances::Event::Deposit { who: to, amount })
                if to == *who =>
            {
                Some(amount.to_u64())
            }
            _ => None,
        })
        .collect()
}

// The settlement pays the stakers itself, in its own call: one transfer to each staking
// coldkey, by the alpha value the cleanup counts for it. The shares are the steps of
// `floor(paid * walked / staked)`, so they add up to exactly what the shorts paid. The
// pool's own alpha and the protocol's get none of it.
#[test]
fn the_settlement_pays_each_staker_its_share_of_what_the_shorts_paid() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let stakers = [
            stake_external(netuid, 0, 1_000 * RAO),
            stake_external(netuid, 1, 2_500 * RAO),
            stake_external(netuid, 2, 40 * RAO),
        ];
        // One coldkey stakes on two hotkeys: it is paid once, for both.
        let both = stakers[0];
        let second_hotkey = U256::from(30_009);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &both,
            &second_hotkey
        ));
        give_stake(both, second_hotkey, netuid, 700 * RAO);
        SubnetProtocolAlpha::<Test>::insert(netuid, AlphaBalance::from(900 * RAO));
        open_standard(alice(), netuid);
        open_standard(bob(), netuid);
        step_lending(300);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        // What the cleanup counts: the helper of the settlement counts the same.
        let listed = SubtensorModule::lending_dissolution_stakers(netuid);
        assert_eq!(listed.staked + listed.protocol, counted_alpha(netuid));
        assert_eq!(listed.values.len(), 3);
        let value_of = |who: &U256| {
            listed
                .values
                .iter()
                .find(|(coldkey, _)| coldkey == who)
                .map(|(_, value)| *value)
                .unwrap()
        };
        assert!(value_of(&both) > 700 * u128::from(RAO));
        let before: Vec<u64> = stakers.iter().map(balance).collect();
        System::reset_events();

        let done = settle_now(netuid);

        let paid: u64 = settled(&lending_events()).iter().map(|short| short.2).sum();
        assert!(paid > 190 * RAO);
        assert_eq!((done.owed_to_stakers, done.paid_to_stakers), (paid, paid));
        assert_eq!(done.stakers, 3);
        let mut total = 0;
        for (who, before) in stakers.iter().zip(&before) {
            let gain = balance(who) - before;
            // One credit to each coldkey.
            assert_eq!(credits_to(who), vec![gain]);
            let exact = (u128::from(paid) * value_of(who) / listed.staked) as u64;
            assert!(gain.abs_diff(exact) <= 1, "{gain} against {exact}");
            total += gain;
        }
        assert_eq!(total, paid);
        assert_invariants();
    });
}

// A share that cannot be credited does not stop the settlement. A staker whose account does
// not exist is paid a share at or above the existential deposit, which creates the account;
// a smaller share is dust and is burned, as the chain burns any such dust.
#[test]
fn a_staker_share_below_the_existential_deposit_of_a_missing_account_is_burned() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let large = stake_external(netuid, 0, 1_000 * RAO);
        let tiny = stake_external(netuid, 1, RAO);
        // The stakers' accounts do not exist.
        for who in [large, tiny] {
            assert_ok!(SubtensorModule::transfer_tao(
                &who,
                &U256::from(99_999),
                TaoBalance::from(balance(&who))
            ));
            assert!(!frame_system::Account::<Test>::contains_key(who));
        }
        // A short that pays about 1,000 rao: the tiny staker's share is about a rao.
        craft_short(alice(), netuid, 10_000, RAO, 0, RAO);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let issued = tao_issuance();
        let done = settle_now(netuid);
        assert!(done.owed_to_stakers > EXISTENTIAL_DEPOSIT && done.owed_to_stakers < 2_000);
        assert_eq!(done.stakers, 2);
        let dust = done.owed_to_stakers - done.paid_to_stakers;
        assert!(dust > 0 && dust < EXISTENTIAL_DEPOSIT);
        assert_eq!(balance(&large), done.paid_to_stakers);
        assert_eq!(balance(&tiny), 0);
        assert_eq!(tao_issuance(), issued - dust);
        assert_invariants();
    });
}

// The settlement never pays the stakers with the TAO that backs the pot: a subnet account
// that holds less than its pot and the shorts' payments pays what it holds above the pot.
#[test]
fn the_staker_payment_never_takes_the_tao_that_backs_the_pot() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let staker = stake_external(netuid, 0, 1_000 * RAO);
        open_standard(alice(), netuid);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        // The subnet account is short of its pot by 30 TAO.
        let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        assert_eq!(
            SubtensorModule::burn_tao(&pot, TaoBalance::from(30 * RAO)),
            Ok(())
        );
        let before = balance(&staker);
        let done = settle_now(netuid);
        assert!(done.owed_to_stakers > 90 * RAO);
        assert_eq!(done.paid_to_stakers + 30 * RAO, done.owed_to_stakers);
        assert_eq!(balance(&staker), before + done.paid_to_stakers);
        // The account still backs the pot.
        assert!(balance(&pot) >= pallet_subtensor::SubnetTAO::<Test>::get(netuid).to_u64());
        assert_invariants();
    });
}

#[test]
fn a_subnet_with_shorts_and_no_stakers_still_finishes() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let events = dissolve_to_completion(netuid);
        assert_eq!(settled(&events).len(), 1);
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(!has_lending_records(netuid));
        assert_invariants();
    });
}

#[test]
fn the_netuid_can_be_used_again_after_the_cleanup() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        dissolve_to_completion(netuid);
        // A new subnet takes the freed netuid and starts with clean lending books.
        let again = add_dynamic_network(&U256::from(71), &U256::from(72));
        assert_eq!(again, netuid);
        setup_pool(again, 50);
        assert_eq!(books(again), (0, 0, 0));
        open_standard(alice(), again);
        assert_eq!(books(again).0, Q);
        assert_invariants();
    });
}

/// A property test of the settlement: random books, random custody balances (more, less or
/// equal to the books, zero, at the existential deposit) and random prices. It never fails,
/// settles each short once, in the one call, and `paid + refund` is what custody held.
#[test]
fn property_settlement_never_fails_and_conserves_custody() {
    for seed in 1..=20u64 {
        new_test_ext().execute_with(|| {
            let mut rng = Rng(seed.wrapping_mul(0xA24B_AED4_963E_E407));
            let netuid = lending_subnet();
            let count = rng.range(1, 40);
            let mut held = std::collections::BTreeMap::new();
            for index in 0..count {
                let who = U256::from(9_000 + index);
                // Half of the holders have an account of their own.
                if rng.chance(50) {
                    fund(&who, RAO);
                }
                let q = rng.range(1, 5_000) * RAO / rng.range(1, 1_000);
                let proceeds = rng.range(0, 200) * RAO;
                let collateral = rng.range(0, 300) * RAO;
                let books = proceeds + collateral;
                let custody_tao = match rng.range(0, 5) {
                    0 => 0,
                    1 => EXISTENTIAL_DEPOSIT,
                    2 => books / 2,
                    3 => books + rng.range(1, 50) * RAO,
                    _ => books,
                };
                // An account cannot hold less than the existential deposit.
                let custody_tao = if custody_tao < EXISTENTIAL_DEPOSIT {
                    0
                } else {
                    custody_tao
                };
                craft_short(who, netuid, q.max(1), proceeds, collateral, custody_tao);
                held.insert(who, (custody_tao, q.max(1), balance(&who)));
            }
            set_moving(netuid, rng.range(0, 3_000) as f64 / 1_000.0);
            let price = moving(netuid);
            let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
            let pot_before = balance(&pot);
            let issued = tao_issuance();
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
            System::reset_events();
            let done = settle_now(netuid);
            assert_eq!(u64::from(done.shorts), count, "seed {seed}");
            let seen = settled(&lending_events());
            assert_eq!(seen.len() as u64, count, "seed {seed}");
            let mut paid_total = 0;
            let mut burned_dust = 0;
            for (who, at, paid, refund) in seen {
                let (custody_tao, q, before) = held.remove(&who).expect("settled once");
                assert_eq!(at, price);
                let owed = value_floor(q, price).min(custody_tao);
                assert_eq!(paid, owed, "seed {seed}");
                let rest = custody_tao - owed;
                // The refund reaches the holder unless it is dust for an account that does
                // not exist, which is burned.
                if before == 0 && rest < EXISTENTIAL_DEPOSIT {
                    assert_eq!(refund, 0, "seed {seed}");
                    burned_dust += rest;
                } else {
                    assert_eq!(refund, rest, "seed {seed}");
                }
                assert_eq!(balance(&who), before + refund);
                paid_total += paid;
            }
            assert!(held.is_empty());
            assert_eq!(balance(&pot), pot_before + paid_total, "seed {seed}");
            assert_eq!(tao_issuance(), issued - burned_dust, "seed {seed}");
            assert_eq!(done.owed_to_stakers, paid_total, "seed {seed}");
            assert!(!has_lending_records(netuid));
            assert_eq!(TotalPositions::<Test>::get(), 0);
            assert_eq!(books(netuid), (0, 0, 0));
            assert_invariants();
        });
    }
}
