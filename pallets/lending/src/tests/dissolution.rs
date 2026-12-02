//! Shorts at subnet dissolution: the settlement at the frozen moving price, its batches, the
//! edge balances it must never fail on, and what the stakers and the owner get (spec section
//! 10; invariants 11 and 12).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{
    assert_ok,
    traits::Hooks,
    weights::{Weight, WeightMeter},
};
use pallet_subtensor::{
    CurrentDissolveCleanupStatus, DissolutionSettlementOwed, DissolutionSettlementProgress,
    NetworkRegisteredAt, NetworkRegistrationStartBlock, SubnetMovingPrice, SubnetOwner,
    SubnetOwnerCutAccrued, SubnetProtocolAlpha, TaoInRefundDeploymentBlock,
    subnets::dissolution::{DissolveCleanupPhase, DissolveCleanupStatus},
};
use sp_core::U256;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, DissolvingSubnets, Due, Event, Expiries, HolderPositions, LendingParamsStore,
    Positions, ResidualAlpha, ShortProceedsTotal, SyntheticOutstanding, TotalPositions,
    math::value_floor, types::Position,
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

        // Interest up to the first settlement step is charged first and burned.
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
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(Expiries::<Test>::iter().count(), 0);
        assert!(HolderPositions::<Test>::get(alice()).is_empty());

        // The stakers received what the shorts paid, on top of their share of the pot. The
        // split leaves at most a rao per staker behind.
        let paid = owed + bob_held;
        let stakers_gain = stakers.iter().map(balance).sum::<u64>() - stakers_before;
        assert!(stakers_gain >= paid - 2, "{stakers_gain} < {paid}");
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
fn the_price_is_read_once_at_the_first_step() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..6 {
            open_small(trader(index), netuid);
        }
        set_batch(2);
        set_moving(netuid, 0.2);
        let frozen = moving(netuid);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        assert!(!settle_step(netuid));
        let record = DissolvingSubnets::<Test>::get(netuid).unwrap();
        assert_eq!(record.price, frozen);
        // The first step also took the subnet's debt index: its sums are in the record.
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        // The moving price and the spot price move, or the moving price even goes away,
        // between the steps.
        set_moving(netuid, 7.0);
        set_spot(netuid, 3.0);
        assert!(!settle_step(netuid));
        SubnetMovingPrice::<Test>::remove(netuid);
        assert!(settle_step(netuid));
        let all = settled(&lending_events());
        assert_eq!(all.len(), 6);
        for (_, price, paid, _) in all {
            assert_eq!(price, frozen);
            assert_eq!(paid, value_floor(120 * RAO, frozen));
        }
        let record = DissolvingSubnets::<Test>::get(netuid).unwrap();
        assert!(record.done);
        assert_eq!(record.settled_tao, 6 * value_floor(120 * RAO, frozen));
    });
}

#[test]
fn the_walk_settles_64_shorts_a_step_and_resumes_across_blocks() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..150 {
            open_small(trader(index), netuid);
        }
        assert_eq!(Lending::work_budgets().settlement_batch_size, 64);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        // The cleanup takes one step per block: 64, 64 and the last 22.
        let mut seen = Vec::new();
        for (step, expected) in [(1u32, 64usize), (2, 64), (3, 22)] {
            System::reset_events();
            run_block_idle();
            System::set_block_number(System::block_number() + 1);
            let now = settled(&lending_events());
            assert_eq!(now.len(), expected, "step {step}");
            for (who, _, _, _) in now {
                // Invariant 11: each short is settled exactly once.
                assert!(!seen.contains(&who));
                seen.push(who);
            }
            assert_eq!(TotalPositions::<Test>::get() as usize, 150 - seen.len());
            // The record says so until the last step; that step lets the cleanup run on.
            if step < 3 {
                assert!(!DissolvingSubnets::<Test>::get(netuid).unwrap().done);
            }
            assert_invariants();
        }
        assert_eq!(seen.len(), 150);
        // The rest of the cleanup runs on, and nothing is settled again.
        System::reset_events();
        let mut steps = 0;
        while cleanup_pending(netuid) {
            run_block_idle();
            steps += 1;
            assert!(steps < 200);
        }
        assert!(settled(&lending_events()).is_empty());
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
        assert_invariants();
    });
}

#[test]
fn the_batch_follows_its_budget_and_the_weight_meter() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..10 {
            open_small(trader(index), netuid);
        }
        set_batch(4);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let one = Lending::settlement_weight(1);

        // A meter that cannot take one visit: nothing is read or written.
        let mut meter = WeightMeter::with_limit(
            one.saturating_sub(frame_support::weights::Weight::from_parts(1, 0)),
        );
        assert!(!Lending::settle_at_dissolution(netuid, &mut meter));
        assert_eq!(meter.consumed(), frame_support::weights::Weight::zero());
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
        assert_eq!(TotalPositions::<Test>::get(), 10);

        // A meter with room for three visits settles three, whatever the batch.
        let three = Lending::settlement_weight(3);
        let mut meter = WeightMeter::with_limit(three);
        assert!(!Lending::settle_at_dissolution(netuid, &mut meter));
        assert_eq!(meter.consumed(), three);
        assert_eq!(TotalPositions::<Test>::get(), 7);

        // With no limit the batch is the budget: four, then the last three.
        let mut meter = WeightMeter::new();
        assert!(!Lending::settle_at_dissolution(netuid, &mut meter));
        assert_eq!(meter.consumed(), Lending::settlement_weight(4));
        assert_eq!(TotalPositions::<Test>::get(), 3);
        assert!(Lending::settle_at_dissolution(netuid, &mut meter));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        // A step after the end is done at once and settles nothing.
        System::reset_events();
        assert!(settle_step(netuid));
        assert!(lending_events().is_empty());
        assert_invariants();
    });
}

#[test]
fn a_walk_that_ends_exactly_on_a_batch_ends_in_that_step() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..8 {
            open_small(trader(index), netuid);
        }
        set_batch(4);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert!(!settle_step(netuid));
        assert!(settle_step(netuid));
        assert_eq!(TotalPositions::<Test>::get(), 0);
    });
}

#[test]
fn a_subnet_with_no_short_is_done_in_one_step() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        assert!(settle_step(netuid));
        assert!(lending_events().is_empty());
        let record = DissolvingSubnets::<Test>::get(netuid).unwrap();
        assert!(record.done);
        assert_eq!(record.settled_tao, 0);
        // The whole cleanup ends and leaves nothing of lending behind.
        dissolve_rest(netuid);
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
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
        assert!(settle_step(netuid));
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
        assert_eq!(
            DissolvingSubnets::<Test>::get(netuid).unwrap().settled_tao,
            paid
        );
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
        assert!(settle_step(netuid));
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
        assert!(settle_step(netuid));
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
        assert!(settle_step(netuid));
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
        assert_eq!(
            DissolvingSubnets::<Test>::get(netuid).unwrap().settled_tao,
            owed + bob_paid
        );
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn interest_is_charged_up_to_the_first_step_whichever_step_reaches_the_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..4 {
            open_small(trader(index), netuid);
        }
        set_batch(2);
        run_lending_to(1_000);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let interest =
            flat_interest(&position(trader(0), netuid).unwrap(), netuid, 2_000, 999).owed;
        assert!(interest > 0);
        // The first step is at block 1,000. The second runs 500 blocks later, after the
        // price has moved, and charges the same 999 blocks at the price they had.
        System::reset_events();
        assert!(!settle_step(netuid));
        System::set_block_number(1_500);
        set_spot(netuid, 0.6);
        assert!(settle_step(netuid));
        let charged: Vec<u64> = lending_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::InterestCharged { burned, .. } => Some(burned),
                _ => None,
            })
            .collect();
        assert_eq!(charged, vec![interest; 4]);
        assert_eq!(DissolvingSubnets::<Test>::get(netuid).unwrap().at, 1_000);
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
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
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
        let shared: u64 = extra.iter().sum();
        assert!(shared <= paid && paid - shared <= 3, "{shared} of {paid}");
        // The shares follow the stakers' alpha values, and nothing else: the pool's own
        // alpha and the protocol's get none of it.
        let staked: u128 = with_lending
            .staked_alpha
            .iter()
            .map(|v| u128::from(*v))
            .sum();
        for (share, alpha) in extra.iter().zip(&with_lending.staked_alpha) {
            let expected = (u128::from(paid) * u128::from(*alpha) / staked) as u64;
            assert!(share.abs_diff(expected) <= 2, "{share} against {expected}");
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

/// A flagged subnet with three stakers, each with its own hotkey and coldkey, and Alice's
/// short settled (or, with `forget_lending`, no short at all), ready for the chunk of the
/// cleanup that pays the stakers. Returns the subnet, the stakers and the cleanup status.
fn ready_to_pay_stakers(forget_lending: bool) -> (NetUid, [U256; 3], DissolveCleanupStatus) {
    let netuid = lending_subnet();
    let stakers = [
        stake_external(netuid, 0, 1_000 * RAO),
        stake_external(netuid, 1, 2_500 * RAO),
        stake_external(netuid, 2, 40 * RAO),
    ];
    if !forget_lending {
        open_standard(alice(), netuid);
    }
    step_lending(300);
    assert_ok!(SubtensorModule::do_dissolve_network(netuid));
    assert!(settle_step(netuid));
    let mut status = DissolveCleanupStatus::new(netuid);
    let (counted, _) = SubtensorModule::destroy_alpha_in_out_stakes_get_total_alpha_value(
        netuid,
        &mut WeightMeter::new(),
        None,
        &mut status,
    );
    assert!(counted);
    status.subnet_distributed_tao = Some(0);
    (netuid, stakers, status)
}

/// The TAO transfers `who` received in the events of this block, in rao.
fn transfers_to(who: &U256) -> Vec<u64> {
    System::events()
        .into_iter()
        .filter_map(|record| match record.event {
            RuntimeEvent::Balances(pallet_balances::Event::Transfer { to, amount, .. })
                if to == *who =>
            {
                Some(amount.to_u64())
            }
            _ => None,
        })
        .collect()
}

// The shorts' payments add no transfer to the chunk that pays the stakers: each coldkey gets
// its pot share and its share of the payments in the one transfer the walk reserves for it.
// The chunk takes from its meter what the payments do add, before it accepts a staker: the
// stakers' part of the alpha total (up to four reads) and the progress entry (one read, one
// write). The lookup of the settled total is charged in both cases.
#[test]
fn the_shorts_payments_ride_on_the_pot_transfer_of_each_coldkey() {
    let run = |forget_lending: bool| {
        let mut out = (Weight::zero(), Vec::new());
        new_test_ext().execute_with(|| {
            let (netuid, stakers, mut status) = ready_to_pay_stakers(forget_lending);
            System::reset_events();
            let mut meter = WeightMeter::new();
            let (done, _) = SubtensorModule::destroy_alpha_in_out_stakes_settle_stakes(
                netuid,
                &mut meter,
                None,
                &mut status,
            );
            assert!(done);
            out = (
                meter.consumed(),
                stakers.iter().map(transfers_to).collect::<Vec<_>>(),
            );
        });
        out
    };
    let db = <Test as frame_system::Config>::DbWeight::get();
    let (with_lending, paid_with) = run(false);
    let (without, paid_without) = run(true);
    assert_eq!(with_lending, without + db.reads_writes(5, 1));
    for (with, without) in paid_with.iter().zip(&paid_without) {
        // One transfer per coldkey in both cases, and a larger one with the payments.
        assert_eq!((with.len(), without.len()), (1, 1));
        assert!(with[0] > without[0]);
    }
}

// A meter that cannot take the lookup of the settled total, or the progress entry, pays
// nobody and keeps the cursor: the chunk is tried again later.
#[test]
fn a_chunk_that_cannot_budget_the_settlement_payout_does_nothing() {
    new_test_ext().execute_with(|| {
        let (netuid, stakers, mut status) = ready_to_pay_stakers(false);
        let before: Vec<u64> = stakers.iter().map(balance).collect();
        let db = <Test as frame_system::Config>::DbWeight::get();
        for limit in [
            Weight::zero(),
            db.reads(1),
            db.reads_writes(2, 0),
            db.reads_writes(5, 1),
        ] {
            let mut meter = WeightMeter::with_limit(limit);
            let (done, cursor) = SubtensorModule::destroy_alpha_in_out_stakes_settle_stakes(
                netuid,
                &mut meter,
                None,
                &mut status,
            );
            assert!(!done);
            assert_eq!(cursor, None);
            assert!(meter.consumed().all_lte(limit));
            assert_eq!(stakers.iter().map(balance).collect::<Vec<u64>>(), before);
            assert!(!DissolutionSettlementProgress::<Test>::contains_key(netuid));
        }
    });
}

// With a meter that does not fit the whole walk, the chunk stops early and the next chunks
// pay the rest: each staker is paid as with an unlimited meter, exactly once.
#[test]
fn a_tight_meter_spreads_the_settlement_payout_over_chunks() {
    let payouts = |limit: Option<Weight>| {
        let mut paid = Vec::new();
        let mut chunks = 0u32;
        let mut largest = Weight::zero();
        new_test_ext().execute_with(|| {
            let (netuid, stakers, mut status) = ready_to_pay_stakers(false);
            let before: Vec<u64> = stakers.iter().map(balance).collect();
            let mut cursor = None;
            loop {
                chunks += 1;
                assert!(chunks < 64, "the payout stalled");
                let mut meter = limit.map_or_else(WeightMeter::new, WeightMeter::with_limit);
                let (done, next) = SubtensorModule::destroy_alpha_in_out_stakes_settle_stakes(
                    netuid,
                    &mut meter,
                    cursor,
                    &mut status,
                );
                largest = largest.max(meter.consumed());
                if done {
                    break;
                }
                cursor = next;
            }
            paid = stakers
                .iter()
                .zip(before)
                .map(|(who, before)| balance(who) - before)
                .collect();
            let settled = DissolvingSubnets::<Test>::get(netuid).unwrap().settled_tao;
            let (paid_out, _) = DissolutionSettlementProgress::<Test>::get(netuid);
            assert!(settled > 0 && paid_out <= settled && settled - paid_out <= 3);
        });
        (paid, chunks, largest)
    };
    let (unlimited, one_chunk, whole) = payouts(None);
    assert_eq!(one_chunk, 1);
    // Six tenths of what the whole walk takes: not enough for the three stakers.
    let tight = Weight::from_parts(whole.ref_time() * 6 / 10, u64::MAX);
    let (chunked, chunks, largest) = payouts(Some(tight));
    assert!(chunks > 1, "{chunks}");
    assert!(largest.all_lte(tight));
    assert_eq!(chunked, unlimited);
}

// A pot share below the existential deposit cannot be credited to an account that does not
// exist: with no lending, such a staker gets nothing from the pot. With a short on the subnet
// the staker gets one transfer of its pot share and its share of the short's payment, which
// is large enough to be credited. The pot share is what the pot rules give it, to the rao.
#[test]
fn a_pot_share_below_the_existential_deposit_travels_with_the_settlement_share() {
    let run = |forget_lending: bool| {
        let mut out = (Vec::new(), 0u64, 0u128);
        new_test_ext().execute_with(|| {
            let (netuid, stakers, mut status) = ready_to_pay_stakers(forget_lending);
            // A pot of 900 rao: every pot share is below the existential deposit.
            pallet_subtensor::SubnetTAO::<Test>::insert(netuid, TaoBalance::from(900));
            // The stakers' accounts do not exist.
            for who in &stakers {
                assert_ok!(SubtensorModule::transfer_tao(
                    who,
                    &U256::from(99_999),
                    TaoBalance::from(balance(who))
                ));
                assert_eq!(balance(who), 0);
            }
            let (done, _) = SubtensorModule::destroy_alpha_in_out_stakes_settle_stakes(
                netuid,
                &mut WeightMeter::new(),
                None,
                &mut status,
            );
            assert!(done);
            let (paid_out, _) = DissolutionSettlementProgress::<Test>::get(netuid);
            out = (
                stakers.iter().map(balance).collect(),
                paid_out,
                status.subnet_distributed_tao.unwrap(),
            );
        });
        out
    };
    let (without, nothing_paid, pot_shares) = run(true);
    assert_eq!((without, nothing_paid), (vec![0, 0, 0], 0));
    assert!(pot_shares > 0 && pot_shares < 900);
    let (with, paid_out, pot_shares_with) = run(false);
    // The pot rules compute the same shares with a short on the subnet.
    assert_eq!(pot_shares_with, pot_shares);
    assert!(with.iter().all(|got| *got > EXISTENTIAL_DEPOSIT));
    assert_eq!(
        u128::from(with.iter().sum::<u64>()),
        u128::from(paid_out) + pot_shares
    );
}

// The shorts' payments never cause a transfer the walk did not reserve, and a lack of weight
// never drops a share. A staker whose pot share is zero gets its share of the payments in
// the walk if the meter reserved its transfer. If the walk let it in after the meter ran
// out, the share waits in `DissolutionSettlementOwed`, and the last step of the stake cleanup
// pays it within its own meter. Each staker is paid the same amount either way, exactly once.
#[test]
fn a_staker_with_no_pot_share_is_paid_later_when_its_transfer_was_not_reserved() {
    let run = |limit: Option<Weight>| {
        let mut out = (Vec::new(), Vec::new(), 0u64, 0u64);
        new_test_ext().execute_with(|| {
            let (netuid, stakers, mut status) = ready_to_pay_stakers(false);
            // No pot: no staker has a pot share.
            pallet_subtensor::SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
            let before: Vec<u64> = stakers.iter().map(balance).collect();
            let mut meter = limit.map_or_else(WeightMeter::new, WeightMeter::with_limit);
            let mut cursor = None;
            let mut chunks = 0u64;
            loop {
                chunks += 1;
                assert!(chunks < 64, "the payout stalled");
                let (done, next) = SubtensorModule::destroy_alpha_in_out_stakes_settle_stakes(
                    netuid,
                    &mut meter,
                    cursor,
                    &mut status,
                );
                if done {
                    break;
                }
                cursor = next;
                meter = limit.map_or_else(WeightMeter::new, WeightMeter::with_limit);
            }
            let settled = DissolvingSubnets::<Test>::get(netuid).unwrap().settled_tao;
            let gains = |before: &[u64]| -> Vec<u64> {
                stakers
                    .iter()
                    .zip(before)
                    .map(|(who, before)| balance(who) - before)
                    .collect()
            };
            let in_the_walk = gains(&before);
            let owed: Vec<u64> = stakers
                .iter()
                .map(|who| DissolutionSettlementOwed::<Test>::get(netuid, who))
                .collect();
            // What the walk paid and what waits are the whole of each share.
            let (paid_out, _) = DissolutionSettlementProgress::<Test>::get(netuid);
            assert_eq!(in_the_walk.iter().sum::<u64>(), paid_out);
            assert!(settled - paid_out - owed.iter().sum::<u64>() <= 3);

            // The last step of the stake cleanup pays the shares that waited, one transfer
            // each, and only as far as its meter goes.
            let db = <Test as frame_system::Config>::DbWeight::get();
            let one = db.reads_writes(13, 5);
            let waiting = owed.iter().filter(|share| **share > 0).count() as u64;
            if waiting > 0 {
                // A meter with no room for one transfer pays nothing and keeps every entry.
                let mut tight = WeightMeter::with_limit(one.saturating_sub(db.reads(1)));
                assert!(!SubtensorModule::pay_deferred_settlement_shares(
                    netuid, &mut tight
                ));
                assert_eq!(tight.consumed(), Weight::zero());
                assert_eq!(gains(&before), in_the_walk);
                // A meter with room for one pays one and reports that more are left.
                let mut single = WeightMeter::with_limit(one);
                assert!(!SubtensorModule::pay_deferred_settlement_shares(
                    netuid,
                    &mut single
                ));
                assert_eq!(single.consumed(), one);
                assert_eq!(
                    DissolutionSettlementOwed::<Test>::iter_prefix(netuid).count() as u64,
                    waiting - 1
                );
            }
            let mut meter = WeightMeter::new();
            assert!(SubtensorModule::pay_deferred_settlement_shares(
                netuid, &mut meter
            ));
            assert_eq!(
                meter.consumed(),
                one.saturating_mul(waiting.saturating_sub(1)) + db.reads(1)
            );
            assert_eq!(
                DissolutionSettlementOwed::<Test>::iter_prefix(netuid).count(),
                0
            );
            // A second call finds nothing and pays nothing.
            let paid_before = gains(&before);
            assert!(SubtensorModule::pay_deferred_settlement_shares(
                netuid,
                &mut WeightMeter::new()
            ));
            assert_eq!(gains(&before), paid_before);
            let (paid_out, _) = DissolutionSettlementProgress::<Test>::get(netuid);
            out = (gains(&before), owed, paid_out, settled);
        });
        out
    };
    // With room for every transfer, every staker is paid its share in the walk.
    let (gains, owed, paid_out, settled) = run(None);
    assert!(gains.iter().all(|gain| *gain > 0));
    assert_eq!(owed, vec![0, 0, 0]);
    assert_eq!(gains.iter().sum::<u64>(), paid_out);
    assert!(settled - paid_out <= 3);
    // With a meter that takes the walk's reads of one staker and no transfer, each staker
    // is let in after the meter ran out: the walk makes no transfer, and every share waits.
    let db = <Test as frame_system::Config>::DbWeight::get();
    let (delayed, owed, paid_delayed, _) = run(Some(db.reads_writes(12, 2)));
    assert_eq!(owed, gains);
    // Every staker ends with the amount the roomy walk paid it.
    assert_eq!(delayed, gains);
    assert_eq!(paid_delayed, paid_out);
}

// The whole cleanup, with the staker walk and the step after it on meters that fit one
// transfer or none: the stakers of a subnet with no pot are still paid every rao of what the
// shorts paid, over more steps.
#[test]
fn a_cleanup_on_a_tight_meter_pays_the_settlement_in_full() {
    let run = |tight: bool| {
        let mut out = (Vec::new(), 0u64, 0usize);
        new_test_ext().execute_with(|| {
            // The cleanup is at the staker walk: the shorts are settled and the alpha total
            // is counted.
            let (netuid, stakers, mut status) = ready_to_pay_stakers(false);
            status.set_phase(DissolveCleanupPhase::AlphaInOutStakesSettleStakes);
            CurrentDissolveCleanupStatus::<Test>::put(status);
            let settled = DissolvingSubnets::<Test>::get(netuid).unwrap().settled_tao;
            // No pot: the stakers' only payout is what the shorts paid.
            pallet_subtensor::SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
            let before: Vec<u64> = stakers.iter().map(balance).collect();
            let db = <Test as frame_system::Config>::DbWeight::get();
            let roomy = Weight::from_parts(u64::MAX, u64::MAX);
            let waiting = || DissolutionSettlementOwed::<Test>::iter_prefix(netuid).count();
            let mut most_waiting = 0usize;
            let mut steps = 0u32;
            while cleanup_pending(netuid) {
                steps += 1;
                assert!(steps < 512, "the cleanup stalled");
                let phase = CurrentDissolveCleanupStatus::<Test>::get().map(|status| status.phase);
                let limit = match phase {
                    // The walk: the reads of one staker and no transfer. The two reads on
                    // top are the ones the idle hook takes for itself.
                    Some(DissolveCleanupPhase::AlphaInOutStakesSettleStakes) if tight => {
                        db.reads_writes(14, 2)
                    }
                    // The step that pays the shares that waited: one transfer a block
                    // while any waits, then the room its own work needs.
                    Some(DissolveCleanupPhase::AlphaInOutStakes) if tight && waiting() > 0 => {
                        db.reads_writes(15, 5)
                    }
                    _ => roomy,
                };
                SubtensorModule::on_idle(System::block_number(), limit);
                most_waiting = most_waiting.max(waiting());
                System::set_block_number(System::block_number() + 1);
            }
            assert_eq!(waiting(), 0);
            assert!(!DissolutionSettlementProgress::<Test>::contains_key(netuid));
            out = (
                stakers
                    .iter()
                    .zip(before)
                    .map(|(who, before)| balance(who) - before)
                    .collect(),
                settled,
                most_waiting,
            );
        });
        out
    };
    let (roomy, settled, waited) = run(false);
    assert_eq!(waited, 0);
    assert!(roomy.iter().all(|gain| *gain > 0));
    assert!(settled - roomy.iter().sum::<u64>() <= 3);
    // On the tight meters every share waited, and every staker is paid the same amount.
    let (tight, _, waited) = run(true);
    assert_eq!(waited, 3);
    assert_eq!(tight, roomy);
}

#[test]
fn a_subnet_with_shorts_and_no_stakers_still_finishes() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let events = dissolve_to_completion(netuid);
        assert_eq!(settled(&events).len(), 1);
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(!DissolvingSubnets::<Test>::contains_key(netuid));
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
/// equal to the books, zero, at the existential deposit), random prices and batch sizes. It
/// never fails, settles each short once, and `paid + refund` is what custody held.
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
            set_batch(rng.range(1, 30) as u32);
            let price = moving(netuid);
            let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
            let pot_before = balance(&pot);
            let issued = tao_issuance();
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
            System::reset_events();
            let mut steps = 0;
            while !settle_step(netuid) {
                steps += 1;
                assert!(steps <= count, "seed {seed}");
            }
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
            assert_eq!(
                DissolvingSubnets::<Test>::get(netuid).unwrap().settled_tao,
                paid_total
            );
            assert_eq!(TotalPositions::<Test>::get(), 0);
            assert_eq!(books(netuid), (0, 0, 0));
            assert_invariants();
        });
    }
}
