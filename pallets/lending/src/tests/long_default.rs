//! The default of a long and its expiry (`SPEC-longs.md` sections 8 and 9; invariants 5, 7
//! and 9): the interest that is settled first, the collateral the pool keeps, the refund,
//! the stakers' gap, and the expiry queue longs share with shorts. A default at
//! a charge that leaves no collateral is in `long_interest`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::{Owner, SubnetTAO};
use sp_core::U256;
use subtensor_runtime_common::{NetUid, TaoBalance};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Event, HolderPositions, LongParamsStore, ShortParamsStore, TotalPositions,
    params::{LongParams, ShortParams},
};

fn set_long_params(change: impl FnOnce(&mut LongParams)) {
    let mut params = LongParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), params));
}

/// Opens a long for `who` with the least collateral whose sale pays its lift once. The
/// cover check would refuse it, so the check is off.
fn open_thin_long(who: U256, netuid: NetUid) {
    uncover_longs();
    let collateral = thin_collateral_for(netuid, LIFT);
    assert_ok!(open_long(who, netuid, LIFT, collateral));
}

/// Everything a default must leave unchanged or change by a known amount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Snapshot {
    balance: u64,
    stake: u64,
    pool_tao: u64,
    pool_alpha: u64,
    alpha_out: u64,
    alpha_issuance: u64,
    tao_issuance: u64,
}

fn snapshot(who: U256, netuid: NetUid) -> Snapshot {
    Snapshot {
        balance: balance(&who),
        stake: stake(who, netuid),
        pool_tao: pool_tao(netuid),
        pool_alpha: pool_alpha(netuid),
        alpha_out: alpha_out(netuid),
        alpha_issuance: alpha_issuance(netuid),
        tao_issuance: tao_issuance(),
    }
}

fn assert_no_long_left(who: U256, netuid: NetUid) {
    assert!(long(who, netuid).is_none());
    assert_eq!(scheduled_charges(), 0);
    assert_eq!(scheduled_ends(), 0);
    assert!(HolderPositions::<Test>::get(who).is_empty());
    assert_eq!(TotalPositions::<Test>::get(), 0);
    assert_eq!(lift_total(netuid), 0);
    assert!(!DebtIndexes::<Test>::contains_key(netuid));
}

/// The `LongExpired` event that is the last lending event: collateral kept, collateral
/// refunded and TAO burned.
fn expired() -> (u64, u64, u64) {
    let Event::LongExpired {
        alpha_kept,
        alpha_refunded,
        tao_burned,
        ..
    } = last_event()
    else {
        panic!("the long expired");
    };
    (alpha_kept, alpha_refunded, tao_burned)
}

/// Alpha the `LongAlphaSqueezeBurned` events since the last reset report, in order.
fn alpha_squeezed() -> Vec<u64> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::LongAlphaSqueezeBurned { alpha, .. } => Some(alpha),
            _ => None,
        })
        .collect()
}

#[test]
fn a_long_expires_with_emission_flags_off() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(netuid, false);
        pallet_subtensor::NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        let staked = stake(alice(), netuid);
        run_lending_to(7_201);
        let Event::LongExpired { alpha_refunded, .. } = last_event() else {
            panic!("the long expired");
        };
        assert_eq!(stake(alice(), netuid), staked + alpha_refunded);
        assert!(alpha_refunded < opened.collateral);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn an_expiry_settles_the_interest_and_then_defaults_the_long() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        assert_eq!(Lending::ends_from(Side::Long, opened.opened_at), 7_201);
        // Three charges are paid on the way; the fourth falls on the expiry block.
        run_lending_to(7_200);
        let pos = long(alice(), netuid).unwrap();
        assert!(pos.collateral < LONG_COLLATERAL);
        let before = snapshot(alice(), netuid);
        // The interest of the last interval, and the collateral whose sale pays it.
        let due = flat_long_interest(&pos, netuid, 2_000, 1_800).owed;
        let sell = least_alpha_for(netuid, pos.collateral, due);
        let proceeds = sale(netuid, sell);
        let author_held = balance(&U256::from(BLOCK_AUTHOR));
        System::reset_events();
        run_lending_to(7_201);

        // The interest is settled first, from the collateral. Then the long defaults for
        // its lifted TAO alone: a long owes no interest at its expiry. Excess alpha over
        // the open's lifted alpha (interest sales plus kept collateral) is burned
        // (Karl / Jacob, 2026-12-10–11).
        let (alpha_kept, alpha_refunded, tao_burned) = expired();
        let burned = {
            let squeezed = alpha_squeezed();
            assert_eq!(squeezed.len(), 1, "{squeezed:?}");
            squeezed[0]
        };
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: proceeds,
                    alpha_sold: sell,
                    rate_bps: 2_000,
                },
                Event::LongAlphaSqueezeBurned {
                    who: alice(),
                    netuid,
                    alpha: burned,
                },
                Event::LongExpired {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: opened.lifted_alpha,
                    alpha_kept,
                    alpha_refunded,
                    tao_burned: proceeds,
                },
            ]
        );
        assert_eq!(tao_burned, proceeds);
        // All the collateral that the interest left is kept or refunded.
        assert_eq!(alpha_kept + alpha_refunded, pos.collateral - sell);
        // The pool keeps the least collateral whose sale pays the lifted TAO, on the pool
        // as the interest sale left it: before the kept alpha and the lifted alpha went
        // in, and before the excess burn took alpha back out.
        let (pays, one_less) = with_reserves_lowered(
            netuid,
            0,
            opened.lifted_alpha + alpha_kept - burned,
            || (sale(netuid, alpha_kept), sale(netuid, alpha_kept - 1)),
        );
        assert!(pays >= LIFT && one_less < LIFT);
        // A little more than a tenth of the collateral: at the price of the open the
        // collateral was worth ten times the lifted TAO.
        assert!(alpha_kept > LONG_COLLATERAL / 10 && alpha_kept < LONG_COLLATERAL / 8);

        let after = snapshot(alice(), netuid);
        // The chain did not take the lifted TAO from the holder, and gave it none.
        assert_eq!(after.balance, before.balance);
        // The rest of the collateral is back on the holder's stake.
        assert_eq!(after.stake, before.stake + alpha_refunded);
        // The pool got the interest sale, the lifted alpha and the kept collateral, then
        // lost the excess burn. The interest sale pays no swap fee.
        assert_eq!(
            after.pool_alpha,
            before.pool_alpha + sell + opened.lifted_alpha + alpha_kept - burned
        );
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author_held);
        assert_eq!(after.pool_tao, before.pool_tao - proceeds);
        // The excess alpha left issuance; the only TAO that left issuance is the interest.
        assert_eq!(after.alpha_issuance, before.alpha_issuance - burned);
        assert_eq!(after.tao_issuance, before.tao_issuance - proceeds);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn a_long_that_pays_its_charges_defaults_only_at_its_expiry() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        System::reset_events();
        // Seven days: 27 charges, the 28th on the expiry block.
        run_lending_to(50_400);
        let events = lending_events();
        assert_eq!(events.len(), 27);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, Event::LongInterestCharged { .. }))
        );
        assert!(long(alice(), netuid).is_some());
        run_lending_to(50_401);
        let (alpha_kept, alpha_refunded, _) = expired();
        assert!(alpha_kept > 0 && alpha_refunded > 0);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn an_expiry_below_water_keeps_all_the_collateral_and_the_stakers_take_the_gap() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid);
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        let opened = long(alice(), netuid).unwrap();
        run_lending_to(7_000);
        // The price falls to a fifth: the collateral sells for about a fifth of the lift.
        set_spot(netuid, 0.02);
        run_lending_to(7_200);
        let pos = long(alice(), netuid).unwrap();
        let worth = sale(netuid, pos.collateral);
        assert!(worth < LIFT / 3);
        let before = snapshot(alice(), netuid);
        System::reset_events();
        run_lending_to(7_201);
        // The interest of the last interval is paid by a sale, at a rate above the base
        // rate. What is left of the collateral sells for less than the lifted TAO: the
        // pool keeps it all and its stakers take the gap. The holder gets no alpha back.
        let charge = long_charges();
        assert_eq!(charge.len(), 1);
        let (_, interest_tao, alpha_sold, rate) = charge[0];
        assert!(rate > 2_000);
        let (alpha_kept, alpha_refunded, tao_burned) = expired();
        assert_eq!(
            (alpha_kept, alpha_refunded),
            (pos.collateral - alpha_sold, 0)
        );
        assert_eq!(tao_burned, interest_tao);
        let alpha_burned = {
            let squeezed = alpha_squeezed();
            assert_eq!(squeezed.len(), 1, "{squeezed:?}");
            squeezed[0]
        };
        let after = snapshot(alice(), netuid);
        assert_eq!(after.stake, before.stake);
        assert_eq!(after.balance, before.balance);
        // Deposit of collateral + lifted alpha, then the excess-alpha burn.
        assert_eq!(
            after.pool_alpha,
            before.pool_alpha + pos.collateral + opened.lifted_alpha - alpha_burned
        );
        assert_eq!(after.alpha_issuance, before.alpha_issuance - alpha_burned);
        assert_eq!(after.tao_issuance, before.tao_issuance - interest_tao);
        // The gap `D - sale(A)`: most of the lifted TAO.
        assert!(LIFT - worth > 2 * LIFT / 3);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

// Decision of 2026-12-03: a default of a long whose trade fails. All of the long's alpha,
// its collateral and its lifted alpha, goes into the pool, and nothing goes to the holder.
// Karl / Jacob 2026-12-10–11: excess over the open's lifted alpha is then burned.
#[test]
fn an_expiry_on_a_pool_that_cannot_be_sold_into_puts_all_the_alpha_into_the_pool() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        run_lending_to(7_200);
        let pos = long(alice(), netuid).unwrap();
        // The pool has no TAO to pay a sale with: the collateral sells for nothing.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
        assert_eq!(sale(netuid, pos.collateral), 0);
        let before = snapshot(alice(), netuid);
        System::reset_events();
        run_lending_to(7_201);
        // The hook did not fail. The collateral sells for nothing, so the rate is the cap
        // and no part of the collateral pays the interest: all of it is put up for the
        // interest sale. The pool does not take that trade. The sale counts as done all
        // the same: the alpha goes into the pool, and no interest is left unpaid. The
        // default then has no collateral left to keep or to refund. Excess alpha over
        // the open's lifted alpha (the interest sales of the long's life) is burned.
        let burned = {
            let squeezed = alpha_squeezed();
            assert_eq!(squeezed.len(), 1, "{squeezed:?}");
            squeezed[0]
        };
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: 0,
                    alpha_sold: pos.collateral,
                    rate_bps: 20_000,
                },
                Event::LongAlphaSqueezeBurned {
                    who: alice(),
                    netuid,
                    alpha: burned,
                },
                Event::LongExpired {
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
        let after = snapshot(alice(), netuid);
        // Nothing went to the holder: no stake and no TAO.
        assert_eq!((after.stake, after.balance), (before.stake, before.balance));
        // Deposit then excess burn: net pool alpha is the lift return less any prior
        // interest that counted toward the cap.
        assert_eq!(
            after.pool_alpha,
            before.pool_alpha + pos.collateral + opened.lifted_alpha - burned
        );
        assert_eq!(after.alpha_issuance, before.alpha_issuance - burned);
        assert_eq!(after.tao_issuance, before.tao_issuance);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn longs_end_by_their_own_duration_in_one_queue_with_shorts() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_duration_blocks: 14_400,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        for who in [alice(), bob()] {
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(who),
                netuid,
                Q,
                2 * COLLATERAL,
                0
            ));
        }
        for who in [alice(), bob(), carol()] {
            open_standard_long(who, netuid);
        }
        let longs = || {
            [alice(), bob(), carol()]
                .iter()
                .filter(|who| long(**who, netuid).is_some())
                .count()
        };
        let shorts = || {
            [alice(), bob()]
                .iter()
                .filter(|who| position(**who, netuid).is_some())
                .count()
        };
        // The end window of the longs is the day after their one day: it ends at block
        // 14,399. The window of the shorts, opened in the same block, starts later.
        assert_eq!(Lending::ends_from(Side::Long, 1), 7_201);
        assert_eq!(Lending::ends_by(Side::Long, 1), 14_399);
        assert_eq!(Lending::ends_from(Side::Short, 1), 14_401);
        // The hook first runs at the last block of the window of the longs: all three
        // fire there and all three end there. There is no per-block budget.
        jump_lending_to(14_399);
        assert_eq!((longs(), shorts()), (0, 2));
        assert_invariants();

        // New longs, opened at block 14,400. Their window ends at block 28,799, and the
        // window of the shorts has ended by then. Both sides end in one block, as one
        // queue: the shorts were opened first, at block 1, so they go first.
        for who in [alice(), bob(), carol()] {
            open_standard_long(who, netuid);
        }
        assert_eq!(Lending::ends_by(Side::Short, 1), 21_599);
        assert_eq!(Lending::ends_by(Side::Long, 14_400), 28_799);
        System::set_block_number(28_798);
        System::reset_events();
        jump_lending_to(28_799);
        assert_eq!((longs(), shorts()), (0, 0));
        let order: Vec<Side> = lending_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::LongExpired { .. } => Some(Side::Long),
                Event::ShortExpired { .. } => Some(Side::Short),
                _ => None,
            })
            .collect();
        assert_eq!(
            order,
            vec![Side::Short, Side::Short, Side::Long, Side::Long, Side::Long]
        );
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

// Decision of 2026-12-03, as it stands with the end windows of 2026-12-05: the ends of a
// block are one queue across shorts and longs, the oldest set of opening blocks first, and
// of one set the shorts first. Neither side goes first.
#[test]
fn ends_are_one_queue_across_shorts_and_longs_oldest_set_first() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        uncap(netuid);
        // Longs and shorts opened in turn, each in a set of its own: a long first. The
        // last two are in one set, the long opened before the short.
        let opens = [
            (10u64, Side::Long, alice()),
            (700, Side::Short, alice()),
            (1_300, Side::Long, bob()),
            (1_900, Side::Short, bob()),
            (2_500, Side::Long, carol()),
            (2_501, Side::Short, carol()),
        ];
        for (block, side, who) in opens {
            System::set_block_number(block);
            begin_block_on(netuid);
            match side {
                Side::Long => open_standard_long(who, netuid),
                Side::BuyLong => {}
                Side::Short => {
                    assert_ok!(Lending::open_short(
                        RuntimeOrigin::signed(who),
                        netuid,
                        Q,
                        2 * COLLATERAL,
                        0
                    ));
                }
            }
        }
        // After a cut of both durations to one day, the window of every one of the six
        // has ended by block 20,000.
        System::set_block_number(19_999);
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_duration_blocks: 7_200,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        assert_eq!(Lending::ends_by(Side::Short, 2_501), 16_799);
        // All six end in block 20,000, in the order of their sets: the long of block 10
        // before the short of block 700. Of the one set of two, the short ends before the
        // long.
        let mut ended = Vec::new();
        System::reset_events();
        jump_lending_to(20_000);
        for event in lending_events() {
            match event {
                Event::LongExpired { who, .. } => ended.push((Side::Long, who)),
                Event::ShortExpired { who, .. } => ended.push((Side::Short, who)),
                _ => {}
            }
        }
        assert_eq!(
            ended,
            vec![
                (Side::Long, alice()),
                (Side::Short, alice()),
                (Side::Long, bob()),
                (Side::Short, bob()),
                (Side::Short, carol()),
                (Side::Long, carol()),
            ]
        );
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

// Each side has its own duration. A position that is not due does not hold up a younger
// position of the other side that is.
#[test]
fn a_side_that_is_not_due_does_not_hold_up_the_other() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // A long at block 1 with the launch duration of seven days, and a short at block
        // 50 that is due after a day.
        open_standard_long(alice(), netuid);
        System::set_block_number(50);
        open_standard(bob(), netuid);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_duration_blocks: 7_200,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        run_lending_to(7_249);
        assert!(position(bob(), netuid).is_some());
        run_lending_to(7_250);
        // The short is gone. The long, which is older, is not due and is still open.
        assert!(position(bob(), netuid).is_none());
        assert!(long(alice(), netuid).is_some());
        assert_invariants();
    });
}

#[test]
fn raising_the_duration_extends_open_longs() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        open_standard_long(alice(), netuid);
        run_lending_to(7_000);
        set_long_params(|params| params.max_long_duration_blocks = 10_000);
        assert_eq!(Lending::ends_from(Side::Long, 1), 10_001);
        run_lending_to(10_000);
        assert!(long(alice(), netuid).is_some());
        run_lending_to(10_001);
        assert!(long(alice(), netuid).is_none());
        assert!(matches!(last_event(), Event::LongExpired { .. }));
        assert_invariants();
    });
}

#[test]
fn a_long_of_a_dissolving_subnet_is_not_charged_and_does_not_expire() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        let other = another_subnet(1);
        give_stake(bob(), long_hotkey(), other, START_STAKE);
        open_standard_long(bob(), other);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        run_lending_to(7_300);
        // Bob's long on the live subnet paid its charges and expired. Alice's, on the
        // subnet being dissolved, lost its index entries and waits for the settlement:
        // nothing was charged and none of its collateral was sold.
        let events = lending_events();
        assert!(events.iter().all(|event| match event {
            Event::LongInterestCharged { who, netuid, .. }
            | Event::LongExpired { who, netuid, .. }
            | Event::LongAlphaSqueezeBurned { who, netuid, .. } => {
                *who == bob() && *netuid == other
            }
            _ => false,
        }));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::LongExpired { .. }))
        );
        assert!(long(bob(), other).is_none());
        assert_eq!(long(alice(), netuid), Some(opened));
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert_invariants();
    });
}

#[test]
fn the_refund_goes_to_the_stake_on_the_hotkey_of_the_open() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        // Alice has stake on two hotkeys; the long takes its collateral from the second.
        let hotkey = U256::from(4_244);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &hotkey
        ));
        give_stake(alice(), hotkey, netuid, LONG_COLLATERAL);
        assert_ok!(Lending::open_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            hotkey
        ));
        assert_eq!(stake_on(alice(), hotkey, netuid), 0);
        let staked = stake(alice(), netuid);
        run_lending_to(7_201);
        let (_, alpha_refunded, _) = expired();
        assert!(alpha_refunded > 3_000 * RAO);
        // All of the refund is on the hotkey of the open, none on the other.
        assert_eq!(stake_on(alice(), hotkey, netuid), alpha_refunded);
        assert_eq!(stake(alice(), netuid), staked);
        assert_invariants();
    });
}

#[test]
fn a_refund_reaches_the_holder_when_the_hotkey_was_removed() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        let hotkey = U256::from(4_245);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &hotkey
        ));
        give_stake(alice(), hotkey, netuid, 10_000 * RAO);
        assert_ok!(Lending::open_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            hotkey
        ));
        // A hotkey swap removes the old hotkey's account.
        Owner::<Test>::remove(hotkey);
        assert!(!SubtensorModule::hotkey_account_exists(&hotkey));
        let staked = stake_on(alice(), hotkey, netuid);
        run_lending_to(7_201);
        let (_, alpha_refunded, _) = expired();
        // The refund is on the holder's stake on that hotkey, and the hotkey exists again,
        // for the holder: the stake can be moved or unstaked.
        assert_eq!(stake_on(alice(), hotkey, netuid), staked + alpha_refunded);
        assert!(SubtensorModule::hotkey_account_exists(&hotkey));
        assert_eq!(Owner::<Test>::get(hotkey), alice());
        assert_invariants();
    });
}
