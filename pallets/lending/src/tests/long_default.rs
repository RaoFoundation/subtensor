//! The default of a long (`SPEC-longs.md` sections 8 and 9; invariants 5, 7 and 9): a long
//! never ends by time, and defaults only at a scheduled charge that leaves it no
//! collateral. The refund of collateral at a close goes to the hotkey of the open. Other
//! defaults at a charge are in `long_interest`.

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
use crate::{DebtIndexes, Event, HolderPositions, TotalPositions};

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
    assert!(HolderPositions::<Test>::get(who).is_empty());
    assert_eq!(TotalPositions::<Test>::get(), 0);
    assert_eq!(lift_total(netuid), 0);
    assert!(!DebtIndexes::<Test>::contains_key(netuid));
}

/// The `LongClosed` event that is the last lending event: the collateral returned.
fn closed() -> u64 {
    let Event::LongClosed {
        collateral_returned,
        ..
    } = last_event()
    else {
        panic!("the long closed");
    };
    collateral_returned
}

#[test]
fn a_long_that_pays_its_charges_never_ends_by_time() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        System::reset_events();
        // Twice the former launch duration of seven days: every scheduled charge is paid
        // and nothing ends the long.
        run_lending_to(2 * 50_400 + 1);
        let events = lending_events();
        assert!(events.len() >= 55);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, Event::LongInterestCharged { .. }))
        );
        let pos = long(alice(), netuid).expect("the long stays open");
        assert!(pos.collateral > 0 && pos.collateral < LONG_COLLATERAL);
        assert_eq!(TotalPositions::<Test>::get(), 1);
        assert_eq!(scheduled_charges(), 1);
        assert_invariants();
    });
}

// Decision of 2026-12-03: a default of a long whose trade fails. All of the long's alpha,
// its collateral and its lifted alpha, goes into the pool, and nothing goes to the holder.
#[test]
fn a_charge_on_a_pool_that_cannot_be_sold_into_defaults_and_puts_all_the_alpha_into_the_pool() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        run_lending_to(7_200);
        let pos = long(alice(), netuid).unwrap();
        // The pool has no TAO to pay a sale with: the collateral sells for nothing.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
        assert_eq!(sale(netuid, pos.collateral), 0);
        let before = snapshot(alice(), netuid);
        let at = charge_block(Side::Long, alice(), netuid);
        System::reset_events();
        run_lending_to(at);
        // The hook did not fail. The collateral sells for nothing, so the rate is the cap
        // and no part of the collateral pays the interest: all of it is put up for the
        // interest sale. The pool does not take that trade. The sale counts as done all
        // the same: the alpha goes into the pool, nothing is burned, and no interest is
        // left unpaid. The charge left no collateral, so the long defaults with nothing
        // to keep or to refund.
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
        let after = snapshot(alice(), netuid);
        // Nothing went to the holder: no stake and no TAO.
        assert_eq!((after.stake, after.balance), (before.stake, before.balance));
        // All of the long's alpha is in the pool.
        assert_eq!(
            after.pool_alpha,
            before.pool_alpha + pos.collateral + opened.lifted_alpha
        );
        assert_eq!(after.alpha_issuance, before.alpha_issuance);
        assert_eq!(after.tao_issuance, before.tao_issuance);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn a_long_of_a_dissolving_subnet_is_not_charged() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let opened = long(alice(), netuid).unwrap();
        let other = another_subnet(1);
        give_stake(bob(), long_hotkey(), other, START_STAKE);
        open_standard_long(bob(), other);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        run_lending_to(7_300);
        // Bob's long on the live subnet paid its charges and is still open. Alice's, on
        // the subnet being dissolved, lost its index entry and waits for the settlement:
        // nothing was charged and none of its collateral was sold.
        let events = lending_events();
        assert!(!events.is_empty());
        assert!(events.iter().all(|event| match event {
            Event::LongInterestCharged { who, netuid, .. } => *who == bob() && *netuid == other,
            _ => false,
        }));
        assert!(long(bob(), other).is_some());
        assert_eq!(long(alice(), netuid), Some(opened));
        assert_eq!(scheduled_charges(), 1);
        assert_invariants();
    });
}

#[test]
fn the_refund_goes_to_the_stake_on_the_hotkey_of_the_open() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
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
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        let returned = closed();
        assert!(returned > 3_000 * RAO);
        // All of the refund is on the hotkey of the open, none on the other.
        assert_eq!(stake_on(alice(), hotkey, netuid), returned);
        assert_eq!(stake(alice(), netuid), staked);
        assert_invariants();
    });
}

#[test]
fn a_refund_reaches_the_holder_when_the_hotkey_was_removed() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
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
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        let returned = closed();
        // The refund is on the holder's stake on that hotkey, and the hotkey exists again,
        // for the holder: the stake can be moved or unstaked.
        assert_eq!(stake_on(alice(), hotkey, netuid), staked + returned);
        assert!(SubtensorModule::hotkey_account_exists(&hotkey));
        assert_eq!(Owner::<Test>::get(hotkey), alice());
        assert_invariants();
    });
}
