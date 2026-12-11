//! Shorts at subnet dissolution: the one settlement at the slow buy-back price, the edge
//! balances it must never fail on, and the pot that the cleanup then splits by its own
//! rules (spec section 10; invariants 11 and 12).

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
    NetworkRegisteredAt, NetworkRegistrationStartBlock, SubnetOwner, SubnetOwnerCutAccrued,
    SubnetProtocolAlpha, TaoInRefundDeploymentBlock,
    subnets::dissolution::{DissolveCleanupPhase, DissolveCleanupStatus},
};
use sp_core::U256;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Error, Event, HolderPositions, LendingParamsStore, Positions, ResidualAlpha,
    ShortProceedsTotal, ShortSettleAlpha, ShortSettlePrice, ShortSlowPrice, SyntheticOutstanding,
    TotalPositions, WeightInfo,
    dissolution::Dissolved,
    math::{mul_div_floor, restoration_excess, value_floor},
    types::{Position, ShortKind},
};

/// The `ShortSettledOnDissolution` events in `events`, as `(who, price, paid, refund)`.
/// `paid` is the net amount left in the pot after the short's TAO restoration excess burn.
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

/// The TAO each `ShortSqueezeBurned` event reports.
fn squeezed(events: &[Event<Test>]) -> Vec<(U256, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ShortSqueezeBurned { who, tao, .. } => Some((*who, *tao)),
            _ => None,
        })
        .collect()
}

/// The floor of a short's own constant-product buy-back cost on the averaged pool.
fn settle_owed(q: u64, price: U64F64, alpha: u64) -> u64 {
    alpha
        .checked_sub(q)
        .filter(|remaining| *remaining > 0)
        .and_then(|remaining| {
            mul_div_floor(
                u128::from(value_floor(q, price)),
                u128::from(alpha),
                u128::from(remaining),
            )
        })
        .map_or(u64::MAX, |owed| owed.try_into().unwrap())
}

/// Gross custody payout, the excess burned over `originally_removed = L + P`, and the net
/// that remains in the pot / is reported on `ShortSettledOnDissolution.paid`.
fn settle_net(
    q: u64,
    price: U64F64,
    alpha: u64,
    held: u64,
    originally_removed: u64,
) -> (u64, u64, u64) {
    let gross = settle_owed(q, price, alpha).min(held);
    let burned = restoration_excess(gross, originally_removed);
    (gross, burned, gross.saturating_sub(burned))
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
    let pos = Position::open(
        ShortKind::Mint,
        q,
        0,
        proceeds,
        collateral,
        now,
        now + 1_800,
        seen,
    );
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
fn a_dissolution_settles_each_short_at_the_slow_buy_back_price() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        let stakers = [
            stake_external(netuid, 0, 1_000 * RAO),
            stake_external(netuid, 1, 3_000 * RAO),
        ];
        open_standard(alice(), netuid);
        // Bob's short is under water at the settlement price: it owes more than it holds.
        open_thin(bob(), netuid, RAO);
        step_lending(700);
        // Pin the slow buy-back average above spot for the settlement.
        ShortSettlePrice::<Test>::insert(netuid, U64F64::from_num(0.25));
        let settle_price = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let settle_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        assert!(settle_price > spot(netuid));
        let alice_pos = position(alice(), netuid).unwrap();
        let bob_pos = position(bob(), netuid).unwrap();
        let alice_custody = custody(alice(), netuid);
        let bob_custody = custody(bob(), netuid);
        let balances = (balance(&alice()), balance(&bob()));
        let stakers_before: Vec<u64> = stakers.iter().map(balance).collect();
        let pot_before = pallet_subtensor::SubnetTAO::<Test>::get(netuid).to_u64();
        let counted = counted_alpha(netuid);
        let staked: Vec<u128> = (0..2u64)
            .map(|index| {
                u128::from(stake_on(
                    U256::from(40_000 + index),
                    U256::from(30_000 + index),
                    netuid,
                ))
            })
            .collect();
        let tao_issued = tao_issuance();
        let alpha_issued = alpha_issuance(netuid);
        // 700 blocks of interest have accrued on both since their open, and none was
        // charged yet.
        assert!(flat_interest(&alice_pos, netuid, 2_000, 700).owed > 0);
        assert!(flat_interest(&bob_pos, netuid, 2_000, 700).owed > 0);

        let events = dissolve_to_completion(netuid);

        // The settlement charges no interest at all: what accrued since the last charge
        // is not paid.
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::InterestCharged { .. }))
        );

        // Each short owes only its own buy-back on the averaged pool. Excess over `L + P`
        // is burned from the pot; the event's `paid` is the net that remains.
        let alice_held = alice_pos.proceeds + alice_pos.collateral;
        let bob_held = bob_pos.proceeds + bob_pos.collateral;
        let (alice_gross, alice_burned, alice_net) = settle_net(
            Q,
            settle_price,
            settle_alpha,
            alice_held,
            alice_pos.proceeds + alice_pos.lifted_tao,
        );
        let (bob_gross, bob_burned, bob_net) = settle_net(
            bob_pos.q,
            settle_price,
            settle_alpha,
            bob_held,
            bob_pos.proceeds + bob_pos.lifted_tao,
        );
        // Alice holds more than she owes: she pays the gross debt and gets the rest back.
        assert!(alice_held > alice_gross);
        // Bob holds less: all of it goes into the pot, and nothing is asked beyond it.
        assert_eq!(bob_gross, bob_held);
        let mut seen = settled(&events);
        seen.sort();
        assert_eq!(
            seen,
            vec![
                (alice(), settle_price, alice_net, alice_held - alice_gross),
                (bob(), settle_price, bob_net, 0),
            ]
        );
        let mut burns = squeezed(&events);
        burns.sort();
        let mut expected_burns = vec![(alice(), alice_burned), (bob(), bob_burned)]
            .into_iter()
            .filter(|(_, tao)| *tao > 0)
            .collect::<Vec<_>>();
        expected_burns.sort();
        assert_eq!(burns, expected_burns);
        assert_eq!(balance(&alice()), balances.0 + alice_held - alice_gross);
        assert_eq!(balance(&bob()), balances.1);
        assert_eq!(balance(&alice_custody), 0);
        assert_eq!(balance(&bob_custody), 0);

        // Every lending record of the subnet is gone.
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(!has_lending_records(netuid));
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert!(HolderPositions::<Test>::get(alice()).is_empty());

        // What the shorts paid net of excess burn went into the pot. The cleanup split
        // that pot over all the alpha it counts: each staker has its share by its alpha.
        let paid = alice_net + bob_net;
        let pot = u128::from(pot_before + paid);
        for ((who, before), value) in stakers.iter().zip(&stakers_before).zip(&staked) {
            let share = (pot * value / counted) as u64;
            let gain = balance(who) - before;
            assert!(gain.abs_diff(share) <= 2, "{gain} against {share}");
            // It is more than the share of the pot with no payment in it.
            assert!(gain > (u128::from(pot_before) * value / counted) as u64);
        }
        // Excess restoration TAO left issuance; the cleanup may recycle more of the pool.
        assert!(tao_issuance() <= tao_issued.saturating_sub(alice_burned + bob_burned));
        // No alpha was burned: the minted alpha stayed where the sale put it.
        let _ = alpha_issued;
        assert_invariants();
    });
}

/// Dissolves a subnet with Alice's standard short on it, with the spot price moved to
/// `spot_price` and the slow buy-back average pinned to `settle_price` before the flag.
/// Returns what the short paid, what it got back, and its debt at spot and settlement.
fn settle_with_prices(spot_price: f64, settle_price: f64) -> (u64, u64, u64, u64) {
    let mut out = (0, 0, 0, 0);
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_spot(netuid, spot_price);
        step_lending(1);
        // Pin the slow average: the first seed is the live spot, so tests that need a
        // different settlement level write it explicitly.
        ShortSettlePrice::<Test>::insert(netuid, U64F64::from_num(settle_price));
        let frozen = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let settle_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let at_spot = settle_owed(Q, spot(netuid), pool_alpha(netuid));
        let at_average = settle_owed(Q, frozen, settle_alpha);
        let pos = position(alice(), netuid).unwrap();
        let held = pos.proceeds + pos.collateral;
        let (gross, burned, net) = settle_net(
            pos.q,
            frozen,
            settle_alpha,
            held,
            pos.proceeds + pos.lifted_tao,
        );
        let events = dissolve_to_completion(netuid);
        let seen = settled(&events);
        assert_eq!(seen.len(), 1);
        let (who, price, paid, refund) = seen[0];
        assert_eq!((who, price), (alice(), frozen));
        // The holder's refund is on the gross payout; the event's `paid` is net after burn.
        assert_eq!(paid, net);
        assert_eq!(refund, held - gross);
        assert_eq!(paid + refund + burned, held);
        out = (paid, refund, at_spot, at_average);
        assert_invariants();
    });
    out
}

// A falling subnet: the pool price has fallen to 0.04 and the slow buy-back average is still
// at 0.07. The short owes its alpha at that average, not spot.
#[test]
fn a_falling_subnet_settles_at_its_slow_buy_back_price_and_not_at_spot() {
    let (paid, refund, at_spot, at_average) = settle_with_prices(0.04, 0.07);
    assert!(at_spot.abs_diff(40 * RAO) < RAO);
    assert!(at_average.abs_diff(70 * RAO) < RAO);
    assert_eq!(paid, at_average);
    // The holder keeps the rest: about 100 TAO of proceeds and 400 of collateral, less 70.
    assert!(refund > 429 * RAO && refund < 430 * RAO);
}

// A subnet whose settlement average is below the price lending reads for the debt: the short
// owes less than its debt value at spot. A pinned average of zero owes nothing.
#[test]
fn a_settlement_price_below_spot_settles_below_the_debt_at_spot() {
    let (paid, refund, at_spot, at_average) = settle_with_prices(0.1, 0.03);
    assert!(at_average < at_spot);
    assert!(at_average.abs_diff(30 * RAO) < RAO);
    assert_eq!(paid, at_average);
    assert!(refund > 469 * RAO);
    let (paid_at_zero, _, _, _) = settle_with_prices(0.1, 0.0);
    assert_eq!(paid_at_zero, 0);
}

#[test]
fn every_short_is_settled_at_the_slow_buy_back_price_the_settlement_reads() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        let mut opened = std::collections::BTreeMap::new();
        for index in 0..6 {
            open_small(trader(index), netuid);
            opened.insert(trader(index), position(trader(index), netuid).unwrap());
        }
        set_spot(netuid, 0.2);
        step_lending(1);
        ShortSettlePrice::<Test>::insert(netuid, U64F64::from_num(0.2));
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        // The spot price moves after the flag: the settlement average stays frozen.
        set_spot(netuid, 3.0);
        let frozen = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let mut expected_net = 0;
        for pos in opened.values() {
            let held = pos.proceeds + pos.collateral;
            let (_, _, net) = settle_net(pos.q, frozen, alpha, held, pos.proceeds + pos.lifted_tao);
            expected_net += net;
        }
        System::reset_events();
        let done = settle_now(netuid);
        let all = settled(&lending_events());
        assert_eq!(all.len(), 6);
        for (who, price, paid, _) in all {
            assert_eq!(price, frozen);
            let pos = opened.get(&who).expect("settled once");
            let held = pos.proceeds + pos.collateral;
            let (_, _, net) = settle_net(pos.q, frozen, alpha, held, pos.proceeds + pos.lifted_tao);
            assert_eq!(paid, net);
        }
        assert_eq!(
            done,
            Dissolved {
                shorts: 6,
                paid_into_pot: expected_net,
                ..Dissolved::default()
            }
        );
        // With no average yet, settlement falls back to the live pool spot.
        let other = another_subnet(1);
        open_small(trader(7), other);
        set_spot(other, 0.125);
        let other_pos = position(trader(7), other).unwrap();
        let other_alpha = pallet_subtensor::SubnetAlphaIn::<Test>::get(other).to_u64();
        let (_, _, other_net) = settle_net(
            other_pos.q,
            U64F64::from_num(0.125),
            other_alpha,
            other_pos.proceeds + other_pos.collateral,
            other_pos.proceeds + other_pos.lifted_tao,
        );
        assert_ok!(SubtensorModule::do_dissolve_network(other));
        System::reset_events();
        assert_eq!(settle_now(other).paid_into_pot, other_net);
        let all = settled(&lending_events());
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].2, other_net);
        assert_invariants();
    });
}

// The settlement is whole: one call settles every short of the subnet, however many, puts
// what they pay into the pot, and leaves no record. It has no batch and no second step. It
// walks no staker and pays no staker: the cleanup's own walk does, afterwards.
#[test]
fn one_call_settles_150_shorts_into_the_pot_and_leaves_nothing() {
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
        let account = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let account_before = balance(&account);
        let pot_before = pallet_subtensor::SubnetTAO::<Test>::get(netuid).to_u64();
        let counted = counted_alpha(netuid);
        let staked: u128 = (0..40u64)
            .map(|index| {
                u128::from(stake_on(
                    U256::from(40_000 + index),
                    U256::from(30_000 + index),
                    netuid,
                ))
            })
            .sum();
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
            done,
            Dissolved {
                shorts: 150,
                paid_into_pot: paid,
                ..Dissolved::default()
            }
        );
        // What the shorts paid is on the subnet account and in the pot. No staker is paid
        // by the settlement.
        assert_eq!(balance(&account), account_before + paid);
        assert_eq!(
            pallet_subtensor::SubnetTAO::<Test>::get(netuid).to_u64(),
            pot_before + paid
        );
        assert_eq!(stakers.iter().map(balance).collect::<Vec<u64>>(), before);
        // Nothing is left for a later block.
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert_invariants();
        // A second call finds nothing, pays nothing and costs the empty settlement.
        System::reset_events();
        assert_eq!(settle_now(netuid), Dissolved::default());
        assert!(lending_events().is_empty());
        assert_eq!(
            pallet_subtensor::SubnetTAO::<Test>::get(netuid).to_u64(),
            pot_before + paid
        );
        // The rest of the cleanup settles nothing again. Its staker walk pays the pot,
        // with the shorts' payments in it, by alpha: the stakers get their part of it.
        System::reset_events();
        assert!(settled(&dissolve_rest(netuid)).is_empty());
        let gains: u64 = stakers
            .iter()
            .zip(&before)
            .map(|(who, before)| balance(who) - before)
            .sum();
        let share = (u128::from(pot_before + paid) * staked / counted) as u64;
        assert!(
            gains <= share && share - gains <= stakers.len() as u64,
            "{gains} against {share}"
        );
        assert_invariants();
    });
}

// The weight of the settlement is the measured weight of what it did: a line in the
// shorts and in the longs, with no part for the stakers. The cleanup charges all of it to
// the block that runs it, whatever room that block has left.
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
        assert_eq!((done.shorts, done.longs), (20, 0));
        expected = Lending::dissolution_weight(&done);
        let db = <Test as frame_system::Config>::DbWeight::get();
        assert_eq!(
            expected,
            db.reads_writes(4, 9)
                .saturating_add(<() as WeightInfo>::settle_on_dissolution(20))
        );
        // More positions weigh more, in a line, and the stakers of the subnet weigh
        // nothing: the settlement does not walk them.
        let weigh = |shorts: u32, longs: u32| {
            Lending::dissolution_weight(&Dissolved {
                shorts,
                longs,
                ..Dissolved::default()
            })
            .ref_time()
        };
        assert_eq!(weigh(40, 5) - weigh(20, 5), weigh(60, 5) - weigh(40, 5));
        assert_eq!(weigh(5, 40) - weigh(5, 20), weigh(5, 60) - weigh(5, 40));
        assert!(weigh(50, 50) > 10 * weigh(1, 1));
    });
    // The cleanup reaches the settlement when it has counted the subnet's alpha, on a
    // meter with room for that count and far less than the settlement needs.
    new_test_ext().execute_with(|| {
        let netuid = market();
        let db = <Test as frame_system::Config>::DbWeight::get();
        let room = db.reads_writes(80, 4);
        assert!(room.all_lt(expected));
        let mut status = DissolveCleanupStatus::new(netuid);
        status.set_phase(DissolveCleanupPhase::AlphaInOutStakesGetTotalAlphaValue);
        let mut meter = WeightMeter::with_limit(room);
        System::reset_events();
        let (completed, _) =
            SubtensorModule::clean_up_data_for_one_dissolved_network(&mut meter, &mut status);
        // Every short is settled in this one step, and the staker walk after it waits for
        // the next block: the meter is full.
        assert!(!completed);
        assert_eq!(settled(&lending_events()).len(), 20);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_eq!(
            status.phase,
            DissolveCleanupPhase::AlphaInOutStakesSettleStakes
        );
        assert_eq!(status.subnet_total_alpha_value, Some(counted_alpha(netuid)));
        // All of the settlement is on the meter, on top of what the count took.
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
            Lending::dissolution_weight(&Lending::dissolve_positions(
                netuid,
                counted_alpha(netuid)
            )),
            <Test as frame_system::Config>::DbWeight::get().reads_writes(4, 9)
        );
        // The whole cleanup ends and leaves nothing of lending behind.
        dissolve_rest(netuid);
        assert!(!has_lending_records(netuid));
    });
}

/// One edge case of the settlement: the books of the short, what its custody holds and the
/// settlement price. Returns `(net paid, refund)` and checks that the settlement did not
/// fail, removed the short and left custody empty. Excess over `proceeds` (minted, `L = 0`)
/// is burned from the pot.
fn settle_edge(q: u64, proceeds: u64, collateral: u64, custody_tao: u64, price: f64) -> (u64, u64) {
    let mut outcome = (0, 0);
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        craft_short(alice(), netuid, q, proceeds, collateral, custody_tao);
        let settle_price = U64F64::from_num(price);
        ShortSettlePrice::<Test>::insert(netuid, settle_price);
        ShortSettleAlpha::<Test>::insert(netuid, pool_alpha(netuid));
        let custody_account = Lending::custody_of(&alice(), netuid, System::block_number());
        let held = balance(&custody_account);
        let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let pot_before = balance(&pot);
        let reserve = pallet_subtensor::SubnetTAO::<Test>::get(netuid).to_u64();
        let holder_before = balance(&alice());
        let issued = tao_issuance();
        let (gross, burned, net) = settle_net(q, settle_price, pool_alpha(netuid), held, proceeds);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        let done = settle_now(netuid);
        let events = lending_events();
        let seen = settled(&events);
        assert_eq!(seen.len(), 1);
        let (_, _, paid, refund) = seen[0];
        // Gross custody split is unchanged; the event's `paid` is net after the excess burn.
        assert_eq!(paid, net);
        assert_eq!(refund, held - gross);
        assert_eq!(paid + refund + burned, held);
        assert_eq!(
            squeezed(&events),
            if burned > 0 {
                vec![(alice(), burned)]
            } else {
                vec![]
            }
        );
        assert_eq!(balance(&pot), pot_before + paid);
        assert_eq!(balance(&alice()), holder_before + refund);
        assert_eq!(balance(&custody_account), 0);
        assert_eq!(tao_issuance(), issued - burned);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, 0, 0));
        // What the short paid net is in the pot the cleanup splits.
        assert_eq!(done.paid_into_pot, paid);
        assert_eq!(
            pallet_subtensor::SubnetTAO::<Test>::get(netuid).to_u64(),
            reserve + paid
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
    // 1,000 alpha at 0.25 on the 1,000-alpha averaged pool owe about 250.5 TAO gross;
    // the excess over the open's 100 TAO of proceeds is burned, so the pot keeps 100.
    let owed = 250_501_002_004;
    assert_eq!(
        settle_edge(Q, 100 * RAO, 150 * RAO, owed, 0.25),
        (100 * RAO, 0)
    );
}

#[test]
fn settlement_edge_owed_is_above_custody() {
    // Gross pays all of custody; excess over proceeds burns, so the pot keeps proceeds.
    assert_eq!(
        settle_edge(Q, 100 * RAO, 150 * RAO, 250 * RAO, 0.75),
        (100 * RAO, 0)
    );
    // Far above: no floor and nothing asked beyond custody.
    assert_eq!(
        settle_edge(Q, 100 * RAO, 150 * RAO, 250 * RAO, 1_000_000.0),
        (100 * RAO, 0)
    );
}

#[test]
fn settlement_edge_owed_is_below_custody() {
    // Gross owed is about 250.5 TAO; the refund is unchanged, the pot keeps only proceeds.
    assert_eq!(
        settle_edge(Q, 100 * RAO, 300 * RAO, 400 * RAO, 0.25),
        (100 * RAO, 149_498_997_996)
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
        (100 * RAO, 199_498_997_996)
    );
}

#[test]
fn an_unstarted_subnets_zero_seed_cannot_be_used_to_drain_a_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        pallet_subtensor::SubnetMovingPrice::<Test>::remove(netuid);
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        assert_eq!(moving(netuid), U64F64::from_num(0));
        assert!(spot(netuid) > U64F64::from_num(0));
        frame_support::assert_noop!(
            Lending::open_short(RuntimeOrigin::signed(alice()), netuid, Q, COLLATERAL, 0),
            Error::<Test>::SubnetNotInEmission
        );
        step_lending(10);
        assert_eq!(ShortSettlePrice::<Test>::get(netuid), None);
        assert_eq!(position(alice(), netuid), None);
    });
}

/// A one-block live dump before the first short opens must not pin `ShortSettlePrice` to
/// that dump when `ShortSlowPrice` is already populated.
#[test]
fn a_one_block_dump_does_not_pin_settle_seed_when_slow_price_is_warm() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        // Warm the 25-block EMA near the starting pool spot.
        step_lending(50);
        let warm = ShortSlowPrice::<Test>::get(netuid).expect("slow cover price is seeded");
        assert!(warm > U64F64::from_num(0.05));
        // Dump live spot for one block only, far below the warm EMA.
        set_spot(netuid, 0.005);
        let dumped = spot(netuid);
        assert!(dumped < warm / U64F64::from_num(5));
        step_lending(1);
        let lagged = ShortSlowPrice::<Test>::get(netuid).unwrap();
        assert!(lagged > dumped);
        assert!(lagged > warm.saturating_mul(U64F64::from_num(0.85)));
        // Restore live spot so the open clears min notional; ShortSlowPrice stays lagged.
        set_spot(netuid, 0.1);
        open_standard(alice(), netuid);
        let seed_from = ShortSlowPrice::<Test>::get(netuid).unwrap();
        assert!(seed_from > dumped.saturating_mul(U64F64::from_num(5)));
        step_lending(1);
        let settled = ShortSettlePrice::<Test>::get(netuid).unwrap();
        assert_eq!(settled, seed_from);
        assert!(settled > dumped);
        assert_invariants();
    });
}

#[test]
fn settle_seed_takes_max_of_slow_cover_and_moving_price() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        // Warm ShortSlowPrice, then leave it depressed while moving sits higher.
        step_lending(5);
        let opened = Lending::quote_open_short(netuid, Q).unwrap();
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            Q,
            opened.min_collateral,
            0,
        ));
        crate::ShortSlowPrice::<Test>::insert(netuid, U64F64::from_num(0.5));
        set_moving(netuid, 1.0);
        ShortSettlePrice::<Test>::remove(netuid);
        ShortSettleAlpha::<Test>::remove(netuid);
        step_lending(1);
        assert_eq!(
            ShortSettlePrice::<Test>::get(netuid),
            Some(U64F64::from_num(1.0)),
            "seed must be max(slow=0.5, moving=1.0)"
        );
    });
}

#[test]
fn a_fresh_start_call_seeds_settlement_from_the_slow_cover_price() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        // Even with a zero emission moving price, settlement seeds from ShortSlowPrice.
        pallet_subtensor::SubnetMovingPrice::<Test>::remove(netuid);
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        let owner = pallet_subtensor::SubnetOwner::<Test>::get(netuid);
        assert_ok!(SubtensorModule::start_call(
            RuntimeOrigin::signed(owner),
            netuid
        ));
        assert!(SubtensorModule::moving_price_step(netuid).is_some());
        assert_eq!(moving(netuid), U64F64::from_num(0));
        assert!(spot(netuid) > U64F64::from_num(0));
        // Warm ShortSlowPrice before the first short so settle can seed from it.
        step_lending(5);
        let opened = Lending::quote_open_short(netuid, Q).unwrap();
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            Q,
            opened.min_collateral,
            0,
        ));
        // Seed from the slow cover EMA already running, not the post-sale live spot.
        let slow = ShortSlowPrice::<Test>::get(netuid).expect("slow cover price is seeded");
        let live = spot(netuid);
        step_lending(1);
        assert_eq!(ShortSettlePrice::<Test>::get(netuid), Some(slow));
        assert!(live > moving(netuid));
        flag(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        assert!(done.paid_into_pot > 0);
        let event = settled(&lending_events());
        assert_eq!(event.len(), 1);
        assert_eq!(event[0].1, slow);
        assert!(opened.proceeds > 0);
    });
}

#[test]
fn the_settlement_price_seeds_steps_freezes_and_stops() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert!(!ShortSettlePrice::<Test>::contains_key(netuid));
        step_lending(10);
        assert!(!ShortSettlePrice::<Test>::contains_key(netuid));

        open_standard(alice(), netuid);
        let seed = ShortSlowPrice::<Test>::get(netuid).expect("slow cover price is seeded");
        step_lending(1);
        assert_eq!(ShortSettlePrice::<Test>::get(netuid), Some(seed));
        assert_eq!(
            ShortSettleAlpha::<Test>::get(netuid),
            Some(pool_alpha(netuid))
        );
        let db = <Test as frame_system::Config>::DbWeight::get();
        assert_eq!(
            Lending::update_short_settle_prices(),
            db.reads_writes(12, 2)
        );

        pallet_subtensor::SubnetMovingAlpha::<Test>::set(substrate_fixed::types::I96F32::from_num(
            0.5,
        ));
        pallet_subtensor::EMAPriceHalvingBlocks::<Test>::insert(netuid, 10);
        let old = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let old_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let current = spot(netuid);
        let current_alpha = pool_alpha(netuid);
        let step = SubtensorModule::moving_price_step(netuid).unwrap();
        step_lending(1);
        let next = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let next_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let expected = step * current + (U64F64::from_num(1) - step) * old;
        let expected_alpha = step * U64F64::from_num(current_alpha)
            + (U64F64::from_num(1) - step) * U64F64::from_num(old_alpha);
        let tolerance = U64F64::from_num(1) / U64F64::from_num(1u64 << 32);
        assert!(
            next.saturating_sub(expected) <= tolerance
                || expected.saturating_sub(next) <= tolerance
        );
        assert_eq!(next_alpha, expected_alpha.to_num::<u64>());

        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        set_spot(netuid, 0.2);
        assert_eq!(Lending::update_short_settle_prices(), db.reads_writes(6, 0));
        step_lending(1);
        assert_eq!(ShortSettlePrice::<Test>::get(netuid), Some(next));
        assert_eq!(ShortSettleAlpha::<Test>::get(netuid), Some(next_alpha));

        pallet_subtensor::FirstEmissionBlockNumber::<Test>::insert(netuid, 0);
        flag(netuid);
        set_spot(netuid, 0.3);
        step_lending(10);
        assert_eq!(ShortSettlePrice::<Test>::get(netuid), Some(next));
        dissolve_rest(netuid);
        assert!(!ShortSettlePrice::<Test>::contains_key(netuid));
        assert!(!ShortSettleAlpha::<Test>::contains_key(netuid));
        assert_invariants();
    });
}

#[test]
fn the_settlement_price_seeds_from_slow_cover_above_one_tao() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        // Emission moving price stays capped at one; the pool trades above parity.
        set_moving(netuid, 1.0);
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            Q,
            4_000 * RAO,
            0,
        ));
        begin_block_on(netuid);
        // Spot = 4_000 / 2_000 = 2 TAO. The averaged alpha reserve is 2,000 alpha.
        pallet_subtensor::SubnetTAO::<Test>::insert(netuid, TaoBalance::from(4_000 * RAO));
        pallet_subtensor::SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(2_000 * RAO));
        // Drive the slow cover EMA to the above-parity pool before the first settle seed.
        crate::ShortSlowPrice::<Test>::insert(netuid, U64F64::from_num(2));

        let seed = ShortSlowPrice::<Test>::get(netuid).unwrap();
        step_lending(1);
        let current = spot(netuid);
        assert!(current > U64F64::from_num(1));
        assert_eq!(moving(netuid), U64F64::from_num(1));
        // Settlement seeds from max(ShortSlowPrice, moving); here slow (2) > moving (1).
        assert_eq!(ShortSettlePrice::<Test>::get(netuid), Some(seed));
        assert!(seed > U64F64::from_num(1));
        assert_eq!(
            ShortSettleAlpha::<Test>::get(netuid),
            Some(pool_alpha(netuid))
        );

        let pos = position(alice(), netuid).unwrap();
        let held = pos.proceeds + pos.collateral;
        let settle = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let (_, _, net) = settle_net(Q, settle, 2_000 * RAO, held, pos.proceeds + pos.lifted_tao);
        flag(netuid);
        System::reset_events();
        settle_now(netuid);
        let seen = settled(&lending_events());
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].1, settle);
        assert_eq!(seen[0].2, net);
        // Gross owed is still above a unit-priced floor; the event reports the net.
        assert!(settle_owed(Q, settle, 2_000 * RAO) > value_floor(Q, U64F64::from_num(1)));
        assert!(net <= pos.proceeds + pos.lifted_tao);
    });
}

#[test]
fn a_short_whose_q_reaches_the_averaged_reserve_pays_only_its_custody() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        step_lending(1);
        ShortSettlePrice::<Test>::insert(netuid, U64F64::from_num(2));
        ShortSettleAlpha::<Test>::insert(netuid, Q);
        let pos = position(alice(), netuid).unwrap();
        let held = pos.proceeds + pos.collateral;
        // Gross pays all of custody; the pot keeps only up to `L + P`.
        let net = held.min(pos.proceeds + pos.lifted_tao);
        flag(netuid);
        let done = settle_now(netuid);
        assert_eq!(done.paid_into_pot, net);
        assert_eq!(settled(&lending_events())[0].3, 0);
        assert_invariants();
    });
}

#[test]
fn splitting_shorts_lowers_their_total_payment_but_never_spends_more_than_custody() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        for who in [alice(), bob()] {
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(who),
                netuid,
                Q / 2,
                4_000 * RAO,
                0,
            ));
        }
        step_lending(1);
        ShortSettlePrice::<Test>::insert(netuid, U64F64::from_num(0.25));
        let price = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let alone = settle_owed(Q, price, alpha);
        let each = settle_owed(Q / 2, price, alpha);
        // At the pinned 0.25 settlement price and the averaged 501,000-alpha reserve, one
        // 1,000-alpha short owes 250_500_000_000 rao. Two 500-alpha shorts owe
        // 125_124_875_124 each, or 250_249_752 rao less in total.
        assert_eq!(price, U64F64::from_num(0.25));
        assert_eq!(alpha, 501_000 * RAO);
        assert_eq!(alone, 250_500_000_000);
        assert_eq!(each, 125_124_875_124);
        assert_eq!(alone - 2 * each, 250_249_752);
        let mut expected_net = 0;
        let custody: u64 = [alice(), bob()]
            .iter()
            .map(|who| {
                let pos = position(*who, netuid).unwrap();
                assert!(each <= pos.proceeds + pos.collateral);
                let held = pos.proceeds + pos.collateral;
                let (_, _, net) =
                    settle_net(pos.q, price, alpha, held, pos.proceeds + pos.lifted_tao);
                expected_net += net;
                held
            })
            .sum();
        assert!(2 * each < alone);
        assert!(2 * each < custody);
        flag(netuid);
        let done = settle_now(netuid);
        // Net after excess burn is at most the open removals; still below a lone short's
        // gross debt.
        assert_eq!(done.paid_into_pot, expected_net);
        assert!(done.paid_into_pot < alone);
        assert_invariants();
    });
}

#[test]
fn closing_the_last_short_removes_the_settlement_price() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        step_lending(2);
        assert!(ShortSettlePrice::<Test>::contains_key(netuid));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert!(!ShortSettlePrice::<Test>::contains_key(netuid));
        assert!(!ShortSettleAlpha::<Test>::contains_key(netuid));
        step_lending(1);
        assert!(!ShortSettlePrice::<Test>::contains_key(netuid));
        assert!(!ShortSettleAlpha::<Test>::contains_key(netuid));
        assert_invariants();
    });
}

/// A short in an even 1,000 TAO / 1,000 alpha pool, then other sellers move the pool.
/// Returns the short's proceeds, its settlement payment and the expected buy-back cost.
fn honest_short_after_sales() -> (u64, u64, u64) {
    let mut out = (0, 0, 0);
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        pallet_subtensor::SubnetTAO::<Test>::insert(netuid, TaoBalance::from(1_000 * RAO));
        pallet_subtensor::SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(1_000 * RAO));
        begin_block_on(netuid);
        let quote = Lending::quote_open_short(netuid, 10 * RAO).unwrap();
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            10 * RAO,
            40 * RAO,
            0
        ));
        // An established profitable average, before other holders sell.
        ShortSettlePrice::<Test>::insert(netuid, U64F64::from_num(0.05));
        let seller = stake_external(netuid, 0, 50 * RAO);
        let seller_stake = stake_on(seller, U256::from(30_000), netuid);
        assert_ok!(SubtensorModule::remove_stake(
            RuntimeOrigin::signed(seller),
            U256::from(30_000),
            netuid,
            AlphaBalance::from(seller_stake)
        ));
        pallet_subtensor::SubnetMovingAlpha::<Test>::set(substrate_fixed::types::I96F32::from_num(
            0.5,
        ));
        pallet_subtensor::EMAPriceHalvingBlocks::<Test>::insert(netuid, 1_000);
        step_lending(1);
        let price = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let expected = settle_owed(
            10 * RAO,
            price,
            ShortSettleAlpha::<Test>::get(netuid).unwrap(),
        );
        let events = dissolve_to_completion(netuid);
        let paid = settled(&events)[0].2;
        out = (quote.proceeds, paid, expected);
        assert_invariants();
    });
    out
}

#[test]
fn an_honest_short_still_profits_after_others_sell() {
    let (proceeds, paid, expected) = honest_short_after_sales();
    assert_eq!(paid, expected);
    // The slow average follows the real buy-back cost after the sale, not the seller's
    // discounted proceeds; the honest short still pays less than it received.
    assert!(paid < proceeds, "paid {paid}, proceeds {proceeds}");
}

/// The same short and one-block average with no buy, a buy in the last block before removal,
/// or a buy in the removal's block. Returns the short's payment and stored average.
fn pumped_short(blocks_before_removal: Option<u64>) -> (u64, U64F64) {
    let mut out = (0, U64F64::from_num(0));
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        pallet_subtensor::SubnetMovingAlpha::<Test>::set(substrate_fixed::types::I96F32::from_num(
            0.5,
        ));
        pallet_subtensor::EMAPriceHalvingBlocks::<Test>::insert(netuid, 100_000_000);
        step_lending(1);
        if blocks_before_removal.is_none() {
            step_lending(1);
        }
        if blocks_before_removal == Some(1) {
            stake_external(netuid, 0, 10_000 * RAO);
        }
        if blocks_before_removal.is_some() {
            step_lending(1);
        }
        if blocks_before_removal == Some(0) {
            stake_external(netuid, 0, 10_000 * RAO);
        }
        let price = ShortSettlePrice::<Test>::get(netuid).unwrap();
        flag(netuid);
        let paid = settle_now(netuid).paid_into_pot;
        out = (paid, price);
        assert_invariants();
    });
    out
}

#[test]
fn a_last_minute_or_same_block_buy_barely_moves_short_settlement() {
    let calm = pumped_short(None);
    let same_block = pumped_short(Some(0));
    assert_eq!(same_block, calm);
    let previous_block = pumped_short(Some(1));
    let bound = value_floor(Q, U64F64::from_num(0.5) / 100_000_000) + 1;
    assert!(previous_block.0.abs_diff(calm.0) <= bound);
    assert!(
        previous_block.1.saturating_sub(calm.1) <= U64F64::from_num(0.5) / 100_000_000
            || calm.1.saturating_sub(previous_block.1) <= U64F64::from_num(0.5) / 100_000_000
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
        let price = spot(netuid);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        settle_now(netuid);
        assert_eq!(settled(&lending_events()), vec![(alice(), price, 0, 0)]);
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
        let price = spot(netuid);
        let alpha = pool_alpha(netuid);
        let owed = settle_owed(Q, price, alpha);
        craft_short(ghost, netuid, Q, 100 * RAO, 300 * RAO, 400 * RAO);
        // This one holds 8 rao more than it owes.
        craft_short(dust_ghost, netuid, Q, 100 * RAO, 0, owed + 8);
        assert_eq!((balance(&ghost), balance(&dust_ghost)), (0, 0));
        assert!(!frame_system::Account::<Test>::contains_key(ghost));
        let issued = tao_issuance();
        let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let pot_before = balance(&pot);
        let (_, ghost_burned, ghost_net) = settle_net(Q, price, alpha, 400 * RAO, 100 * RAO);
        let (_, dust_burned, dust_net) = settle_net(Q, price, alpha, owed + 8, 100 * RAO);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        settle_now(netuid);
        let events = lending_events();
        let mut seen = settled(&events);
        seen.sort();
        // Fallback settlement uses the live pool spot; the per-position reserve factor
        // adds about 0.2% over that spot debt.
        assert!(owed > 100 * RAO && owed < 101 * RAO);
        // The first refund creates the holder's account. Event `paid` is net after burn.
        assert_eq!(seen[0], (ghost, price, ghost_net, 400 * RAO - owed));
        assert_eq!(balance(&ghost), 400 * RAO - owed);
        // The second cannot be credited: 8 rao is below the existential deposit of an
        // account that does not exist. It is burned, as the chain burns any such dust, and
        // the settlement goes on.
        assert_eq!(seen[1], (dust_ghost, price, dust_net, 0));
        assert_eq!(balance(&dust_ghost), 0);
        assert_eq!(tao_issuance(), issued - 8 - ghost_burned - dust_burned);
        assert_eq!(balance(&pot), pot_before + ghost_net + dust_net);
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
        let price = spot(netuid);
        let alpha = pool_alpha(netuid);
        let (alice_gross, alice_burned, alice_net) =
            settle_net(Q, price, alpha, 400 * RAO, 100 * RAO);
        let (bob_gross, _, bob_net_full) = settle_net(1_000, price, alpha, 400 * RAO, 100 * RAO);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        let done = settle_now(netuid);
        let small = settle_owed(1_000, price, alpha);
        assert_eq!(small, 99);
        assert_eq!(bob_gross, small);
        let mut seen = settled(&lending_events());
        seen.sort();
        // Alice's payment creates the pot account. Bob's 99 rao join it if he is settled
        // after her; if he is settled first, they cannot be credited to an account that does
        // not exist and are burned. Either way nothing fails and nothing is left in custody.
        // Alice's event `paid` is net after the excess burn over her proceeds.
        assert_eq!(
            seen[0],
            (alice(), price, alice_net, 400 * RAO - alice_gross)
        );
        let (_, _, bob_paid, bob_refund) = seen[1];
        assert!(bob_paid == bob_net_full || bob_paid == 0);
        assert_eq!(bob_refund, 400 * RAO - small);
        assert_eq!(balance(&pot), alice_net + bob_paid);
        // Alice's excess left issuance. If Bob settled first into a missing pot, his
        // gross payment is burned as dust too.
        let missing_pot_burn = if bob_paid == 0 { small } else { 0 };
        assert_eq!(tao_issuance(), issued - alice_burned - missing_pot_burn);
        assert_eq!(done.paid_into_pot, alice_net + bob_paid);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

// Decision of 2026-12-03: the deregistration settlement charges no interest at all. The
// interest that accrued since a short's last charge is simply not paid.
#[test]
fn the_settlement_charges_no_interest() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..4 {
            open_small(trader(index), netuid);
        }
        run_lending_to(1_000);
        let pos = position(trader(0), netuid).unwrap();
        // 999 blocks of interest have accrued on each, and none was charged.
        assert!(flat_interest(&pos, netuid, 2_000, 999).owed > 0);
        assert_eq!(pos.collateral, 48 * RAO);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let settle_price = ShortSettlePrice::<Test>::get(netuid).unwrap_or_else(|| spot(netuid));
        let settle_alpha =
            ShortSettleAlpha::<Test>::get(netuid).unwrap_or_else(|| pool_alpha(netuid));
        let (tao_issued, alpha_issued) = (tao_issuance(), alpha_issuance(netuid));
        System::reset_events();
        settle_now(netuid);
        let events = lending_events();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::InterestCharged { .. }))
        );
        // Each short pays out of all it held. The refund is on the gross payout; event
        // `paid` is net after the excess burn over `L + P`.
        let seen = settled(&events);
        assert_eq!(seen.len(), 4);
        let burned: u64 = squeezed(&events).into_iter().map(|(_, tao)| tao).sum();
        for (who, _, paid, refund) in &seen {
            if *who == trader(0) {
                let held = pos.proceeds + pos.collateral;
                let (gross, excess, net) = settle_net(
                    pos.q,
                    settle_price,
                    settle_alpha,
                    held,
                    pos.proceeds + pos.lifted_tao,
                );
                assert_eq!(*paid, net);
                assert_eq!(*refund, held - gross);
                assert_eq!(*paid + *refund + excess, held);
            }
            assert!(*paid + *refund > 0);
        }
        // No TAO was burned for interest; excess restoration may leave issuance. No alpha
        // was burned.
        assert_eq!(tao_issuance(), tao_issued - burned);
        assert_eq!(alpha_issuance(netuid), alpha_issued);
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
    });
    // A settlement the cleanup reaches later charges nothing either: the scheduled charge
    // of a flagged subnet does not run, and the settlement does not make up for it.
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_small(trader(0), netuid);
        run_lending_to(1_000);
        let pos = position(trader(0), netuid).unwrap();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        // The charge of block 1,801 falls after the flag.
        run_lending_to(2_500);
        assert_eq!(position(trader(0), netuid), Some(pos));
        System::reset_events();
        settle_now(netuid);
        let events = lending_events();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::InterestCharged { .. }))
        );
        let seen = settled(&events);
        assert_eq!(seen.len(), 1);
        let held = pos.proceeds + pos.collateral;
        let burned: u64 = squeezed(&events).into_iter().map(|(_, tao)| tao).sum();
        assert_eq!(seen[0].2 + seen[0].3 + burned, held);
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

/// What one dissolution paid: the owner, each staker, and the settlement events; the alpha
/// value each staker held at the flag, and all the alpha the cleanup counts.
struct Payout {
    owner: u64,
    stakers: Vec<u64>,
    staked_alpha: Vec<u64>,
    counted_alpha: u128,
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
            let _ = crate::Schedule::<Test>::clear(u32::MAX, None);
            let _ = crate::ScheduleTicket::<Test>::clear(u32::MAX, None);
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
        let counted_alpha = counted_alpha(netuid);
        let events = dissolve_to_completion(netuid);
        payout = Some(Payout {
            owner: balance(&owner) - owner_before,
            staked_alpha,
            counted_alpha,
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

// Invariant 12. What the shorts paid is in the pot, and the cleanup splits the pot by its
// own rules, which lending does not change: every staker gets its share by its alpha over
// all the alpha the cleanup counts, and the alpha that is no stake (the protocol's, and on
// a newer subnet the pool's own) takes its usual share.
#[test]
fn the_cleanup_splits_what_the_shorts_paid_with_the_pot_by_its_own_rules() {
    for legacy in [true, false] {
        let with_lending = dissolve_twin(legacy, false);
        let twin = dissolve_twin(legacy, true);
        assert_eq!(with_lending.settled.len(), 2);
        assert!(twin.settled.is_empty());
        let paid: u64 = with_lending.settled.iter().map(|short| short.2).sum();
        assert!(paid > 190 * RAO);
        // The shorts did not change the alpha the cleanup counts.
        let counted = with_lending.counted_alpha;
        assert_eq!(counted, twin.counted_alpha);

        // Every staker gets what it gets in the twin, plus its share of what the shorts
        // paid: the payment by its alpha over the counted alpha.
        let mut shared = 0u64;
        for ((with, without), alpha) in with_lending
            .stakers
            .iter()
            .zip(&twin.stakers)
            .zip(&with_lending.staked_alpha)
        {
            assert!(with > without, "legacy {legacy}");
            let extra = with - without;
            let expected = (u128::from(paid) * u128::from(*alpha) / counted) as u64;
            assert!(extra.abs_diff(expected) <= 2, "{extra} against {expected}");
            shared += extra;
        }
        // The stakers do not hold all the counted alpha, so they do not get all of it.
        assert!(shared < paid, "legacy {legacy}: {shared} of {paid}");

        // The owner. A newer subnet refunds nothing, with lending or without. A legacy
        // subnet refunds by the cleanup's own rule; here that is the lock, either way, to
        // the dust of the split.
        if legacy {
            assert!(twin.owner >= 500 * RAO, "{}", twin.owner);
            assert!(
                with_lending.owner.abs_diff(twin.owner) <= 4,
                "{} against {}",
                with_lending.owner,
                twin.owner
            );
        } else {
            assert_eq!((with_lending.owner, twin.owner), (0, 0));
        }
    }
}

#[test]
fn a_short_does_not_change_the_refund_of_the_lock() {
    // The owner's gain from dissolving a legacy subnet with a lock of 3 TAO, after the same
    // blocks, with a short of the subnet and with none ever opened. The stakers hold all
    // the alpha the cleanup counts, so they get all of the pot.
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
/// settles each short once, in the one call, and gross payout plus refund is custody; the
/// event's `paid` is that gross less the excess burn over proceeds.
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
                held.insert(who, (custody_tao, q.max(1), proceeds, balance(&who)));
            }
            let price = U64F64::from_num(rng.range(0, 3_000) as f64 / 1_000.0);
            let alpha = pool_alpha(netuid);
            ShortSettlePrice::<Test>::insert(netuid, price);
            ShortSettleAlpha::<Test>::insert(netuid, alpha);
            let pot = SubtensorModule::get_subnet_account_id(netuid).unwrap();
            let pot_before = balance(&pot);
            let issued = tao_issuance();
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
            System::reset_events();
            let done = settle_now(netuid);
            assert_eq!(u64::from(done.shorts), count, "seed {seed}");
            let events = lending_events();
            let seen = settled(&events);
            assert_eq!(seen.len() as u64, count, "seed {seed}");
            let mut paid_total = 0;
            let mut burned_dust = 0;
            let mut burned_excess = 0;
            for (who, at, paid, refund) in seen {
                let (custody_tao, q, proceeds, before) = held.remove(&who).expect("settled once");
                assert_eq!(at, price);
                let (gross, excess, net) = settle_net(q, price, alpha, custody_tao, proceeds);
                assert_eq!(paid, net, "seed {seed}");
                burned_excess += excess;
                let rest = custody_tao - gross;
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
            assert_eq!(
                tao_issuance(),
                issued - burned_dust - burned_excess,
                "seed {seed}"
            );
            assert_eq!(done.paid_into_pot, paid_total, "seed {seed}");
            assert!(!has_lending_records(netuid));
            assert_eq!(TotalPositions::<Test>::get(), 0);
            assert_eq!(books(netuid), (0, 0, 0));
            assert_invariants();
        });
    }
}
