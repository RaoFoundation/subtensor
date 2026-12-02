//! The default of a long and its expiry (`SPEC-longs.md` sections 8 and 9; invariants 5, 7
//! and 9): a missed interest charge, the collateral the pool keeps, the refund, the
//! stakers' gap, and the expiry index and budget longs share with shorts.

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
    DebtIndexes, Due, Event, Expiries, HolderPositions, LendingParamsStore, LongParamsStore,
    ShortParamsStore, TotalPositions,
    math::RATE_DEN,
    params::{LendingParams, LongParams, ShortParams, WorkBudgets},
};

/// The interest of `lifted` TAO over `blocks` blocks at `bps` a year, rounded down.
fn interest_at(lifted: u64, bps: u32, blocks: u64) -> u64 {
    (u128::from(lifted) * u128::from(bps) * u128::from(blocks) / RATE_DEN) as u64
}

/// The least part of `collateral` whose sale into the pool of `netuid` now pays at least
/// `debt`, or all of it if no part does: what a default keeps, by a search of its own.
fn kept_for(netuid: NetUid, collateral: u64, debt: u64) -> u64 {
    if sale(netuid, collateral) < debt {
        return collateral;
    }
    let (mut low, mut high) = (0u64, collateral);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if sale(netuid, mid) >= debt {
            high = mid;
        } else {
            low = mid;
        }
    }
    high
}

fn set_long_params(change: impl FnOnce(&mut LongParams)) {
    let mut params = LongParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), params));
}

fn set_lending_params(change: impl FnOnce(&mut LendingParams)) {
    let mut params = LendingParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), params));
}

/// Opens a long for `who` with the least collateral whose sale pays its lift once, and the
/// interest balance `interest`.
fn open_thin_long(who: U256, netuid: NetUid, interest: u64) {
    set_long_params(|params| params.cover_bps = 10_000);
    let collateral = kept_for(netuid, START_STAKE, LIFT);
    assert_ok!(open_long(who, netuid, LIFT, collateral, interest));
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
    assert_eq!(Due::<Test>::iter().count(), 0);
    assert_eq!(Expiries::<Test>::iter().count(), 0);
    assert!(HolderPositions::<Test>::get(who).is_empty());
    assert_eq!(TotalPositions::<Test>::get(), 0);
    assert_eq!(lift_total(netuid), 0);
    assert!(!DebtIndexes::<Test>::contains_key(netuid));
}

#[test]
fn a_long_with_no_interest_balance_defaults_at_its_first_charge() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let sale_at_open = sale(netuid, LONG_COLLATERAL);
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        let pos = long(alice(), netuid).unwrap();
        System::reset_events();
        // Nothing happens before the first charge, 1,800 blocks after the open.
        run_lending_to(1_800);
        assert!(lending_events().is_empty());
        let before = snapshot(alice(), netuid);
        // What the long owes at the charge, and the collateral whose sale pays it.
        let unpaid = interest_at(LIFT, 2_000, 1_800);
        let debt = LIFT + unpaid;
        let kept = kept_for(netuid, LONG_COLLATERAL, debt);
        assert!(sale(netuid, kept) >= debt && sale(netuid, kept - 1) < debt);

        run_lending_to(1_801);
        // The charge burned nothing: there was nothing to burn. The long defaulted.
        assert_eq!(
            lending_events(),
            vec![Event::LongDefaulted {
                who: alice(),
                netuid,
                lifted_tao: LIFT,
                lifted_alpha: pos.lifted_alpha,
                alpha_kept: kept,
                alpha_refunded: LONG_COLLATERAL - kept,
                unpaid_interest: unpaid,
                tao_burned: 0,
                refund: 0,
            }]
        );
        assert_no_long_left(alice(), netuid);
        let after = snapshot(alice(), netuid);
        // The pool got the lifted alpha back and the kept collateral, and no TAO: the
        // lifted TAO stays with the holder, and the price fell.
        assert_eq!(after.pool_tao, before.pool_tao);
        assert_eq!(
            after.pool_alpha,
            before.pool_alpha + pos.lifted_alpha + kept
        );
        assert_eq!(after.alpha_out, before.alpha_out - pos.lifted_alpha - kept);
        // The rest of the collateral is back on the holder's stake.
        assert_eq!(after.stake, before.stake + LONG_COLLATERAL - kept);
        // Invariant 5: no alpha and no TAO was minted or burned.
        assert_eq!(after.alpha_issuance, before.alpha_issuance);
        assert_eq!(after.tao_issuance, before.tao_issuance);
        assert_eq!(after.balance, before.balance);
        // The pool kept a little more than a quarter of the collateral: the open needed a
        // sale value of four times the lift.
        assert!(kept > LONG_COLLATERAL / 5 && kept < LONG_COLLATERAL / 3);
        // The holder did not beat a plain sale of the collateral at the open: it has the
        // lifted TAO and collateral that now sells for less than the rest of that sale.
        let left = sale(netuid, LONG_COLLATERAL - kept);
        assert!(LIFT + left < sale_at_open);
        assert_invariants();
    });
}

#[test]
fn a_missed_charge_burns_the_interest_balance_and_defaults_the_long() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let owed = interest_at(LIFT, 2_000, 1_800);
        let funded = owed - 4_000_000;
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, funded));
        let pos = long(alice(), netuid).unwrap();
        run_lending_to(1_800);
        let before = snapshot(alice(), netuid);
        let debt = LIFT + 4_000_000;
        let kept = kept_for(netuid, LONG_COLLATERAL, debt);
        System::reset_events();
        run_lending_to(1_801);
        // Whatever was in the balance is burned; the rest is unpaid interest in the debt.
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: funded,
                    rate_bps: 2_000,
                },
                Event::LongDefaulted {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: pos.lifted_alpha,
                    alpha_kept: kept,
                    alpha_refunded: LONG_COLLATERAL - kept,
                    unpaid_interest: 4_000_000,
                    tao_burned: funded,
                    refund: 0,
                },
            ]
        );
        let after = snapshot(alice(), netuid);
        // Invariant 6: the interest charged is the TAO burned.
        assert_eq!(after.tao_issuance, before.tao_issuance - funded);
        assert_eq!(after.pool_tao, before.pool_tao);
        assert_eq!(after.balance, before.balance);
        assert_eq!(after.alpha_issuance, before.alpha_issuance);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn a_charge_that_is_paid_to_the_rao_does_not_default() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let owed = interest_at(LIFT, 2_000, 1_800);
        // Exactly the first charge, and one rao less for Bob.
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, owed));
        assert_ok!(open_long(bob(), netuid, LIFT, LONG_COLLATERAL, owed - 1));
        run_lending_to(1_801);
        let pos = long(alice(), netuid).unwrap();
        assert_eq!((pos.interest, pos.accrual.due), (0, 0));
        assert!(long(bob(), netuid).is_none());
        // Invariant 7: no stored long has a shortfall with interest due.
        assert_invariants();
        // Alice's next charge finds nothing and defaults her.
        run_lending_to(3_601);
        assert!(long(alice(), netuid).is_none());
        assert_invariants();
    });
}

#[test]
fn a_default_below_water_keeps_all_the_collateral_and_the_stakers_take_the_gap() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid, 0);
        let pos = long(alice(), netuid).unwrap();
        // The price falls to a twentieth: the collateral sells for about a twentieth of the
        // lift.
        set_spot(netuid, 0.005);
        run_lending_to(1_800);
        let before = snapshot(alice(), netuid);
        let worth = sale(netuid, pos.collateral);
        // The rate is at the cap: the collateral is worth far less than the long owes.
        let unpaid = interest_at(LIFT, 20_000, 1_800);
        let debt = LIFT + unpaid;
        assert!(worth < debt / 5);
        System::reset_events();
        run_lending_to(1_801);
        assert_eq!(
            lending_events(),
            vec![Event::LongDefaulted {
                who: alice(),
                netuid,
                lifted_tao: LIFT,
                lifted_alpha: pos.lifted_alpha,
                alpha_kept: pos.collateral,
                alpha_refunded: 0,
                unpaid_interest: unpaid,
                tao_burned: 0,
                refund: 0,
            }]
        );
        let after = snapshot(alice(), netuid);
        // The pool keeps everything and the holder gets no alpha back. The pool is short of
        // the gap `D - sale(A)`: its stakers take it.
        assert_eq!(after.stake, before.stake);
        assert_eq!(
            after.pool_alpha,
            before.pool_alpha + pos.lifted_alpha + pos.collateral
        );
        assert_eq!(after.pool_tao, before.pool_tao);
        assert!(debt - worth > 4 * LIFT / 5);
        assert_eq!(after.alpha_issuance, before.alpha_issuance);
        assert_eq!(after.tao_issuance, before.tao_issuance);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn a_default_on_a_pool_that_cannot_be_sold_into_keeps_all_the_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        run_lending_to(1_800);
        // The pool has no TAO to pay a sale with: the collateral sells for nothing.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
        assert_eq!(sale(netuid, LONG_COLLATERAL), 0);
        let staked = stake(alice(), netuid);
        System::reset_events();
        run_lending_to(1_801);
        // The hook did not fail: the default kept everything.
        assert!(matches!(
            last_event(),
            Event::LongDefaulted {
                alpha_kept: LONG_COLLATERAL,
                alpha_refunded: 0,
                ..
            }
        ));
        assert_eq!(stake(alice(), netuid), staked);
        assert!(long(alice(), netuid).is_none());
    });
}

#[test]
fn an_expiry_defaults_the_long_and_refunds_what_is_left_of_the_interest_balance() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        open_standard_long(alice(), netuid);
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(Lending::long_expires_at(pos.opened_at), 7_201);
        // Three charges are paid on the way; the fourth falls on the expiry block.
        run_lending_to(7_200);
        let paid = interest_at(LIFT, 2_000, 5_400);
        assert_eq!(
            long(alice(), netuid).unwrap().interest,
            LONG_INTEREST - paid
        );
        let before = snapshot(alice(), netuid);
        let last = interest_at(LIFT, 2_000, 7_200) - paid;
        let kept = kept_for(netuid, LONG_COLLATERAL, LIFT);
        System::reset_events();
        run_lending_to(7_201);
        // The interest is charged first; it is paid, so nothing is unpaid and the rest of
        // the balance goes back. Then the long defaults for its lifted TAO alone.
        let refund = LONG_INTEREST - paid - last;
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: last,
                    rate_bps: 2_000,
                },
                Event::LongExpired {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: pos.lifted_alpha,
                    alpha_kept: kept,
                    alpha_refunded: LONG_COLLATERAL - kept,
                    unpaid_interest: 0,
                    tao_burned: last,
                    refund,
                },
            ]
        );
        let after = snapshot(alice(), netuid);
        // The chain did not take the lifted TAO from the holder: the balance only grew, by
        // the refund.
        assert_eq!(after.balance, before.balance + refund);
        assert_eq!(after.stake, before.stake + LONG_COLLATERAL - kept);
        assert_eq!(after.pool_tao, before.pool_tao);
        assert_eq!(
            after.pool_alpha,
            before.pool_alpha + pos.lifted_alpha + kept
        );
        assert_eq!(after.tao_issuance, before.tao_issuance - last);
        assert_eq!(after.alpha_issuance, before.alpha_issuance);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn an_expiry_with_a_missed_last_charge_adds_the_unpaid_interest_to_the_debt() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        // One charge a day: the first one falls on the expiry block.
        set_lending_params(|params| params.charge_interval_blocks = 7_200);
        let funded = 30_000_000;
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, funded));
        let pos = long(alice(), netuid).unwrap();
        assert_eq!(pos.charge_at, 7_201);
        run_lending_to(7_200);
        let owed = interest_at(LIFT, 2_000, 7_200);
        assert!(owed > funded);
        let unpaid = owed - funded;
        let kept = kept_for(netuid, LONG_COLLATERAL, LIFT + unpaid);
        // More collateral is kept than for the lifted TAO alone.
        assert!(kept > kept_for(netuid, LONG_COLLATERAL, LIFT));
        System::reset_events();
        run_lending_to(7_201);
        assert_eq!(
            lending_events(),
            vec![
                Event::LongInterestCharged {
                    who: alice(),
                    netuid,
                    burned: funded,
                    rate_bps: 2_000,
                },
                Event::LongExpired {
                    who: alice(),
                    netuid,
                    lifted_tao: LIFT,
                    lifted_alpha: pos.lifted_alpha,
                    alpha_kept: kept,
                    alpha_refunded: LONG_COLLATERAL - kept,
                    unpaid_interest: unpaid,
                    tao_burned: funded,
                    refund: 0,
                },
            ]
        );
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn an_expiry_below_water_leaves_the_stakers_the_gap() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_thin_long(alice(), netuid, 50 * RAO);
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        let pos = long(alice(), netuid).unwrap();
        run_lending_to(7_000);
        set_spot(netuid, 0.02);
        run_lending_to(7_200);
        let staked = stake(alice(), netuid);
        let worth = sale(netuid, pos.collateral);
        assert!(worth < LIFT / 3);
        let held = balance(&alice());
        System::reset_events();
        run_lending_to(7_201);
        let Event::LongExpired {
            alpha_kept,
            alpha_refunded,
            unpaid_interest,
            refund,
            ..
        } = last_event()
        else {
            panic!("the long expired");
        };
        // The interest was paid, so the long owes its lifted TAO, and its collateral sells
        // for less: the pool keeps it all and its stakers take the gap. The rest of the
        // interest balance still goes back to the holder.
        assert_eq!((alpha_kept, alpha_refunded), (pos.collateral, 0));
        assert_eq!(unpaid_interest, 0);
        assert!(refund > 49 * RAO);
        assert_eq!(balance(&alice()), held + refund);
        assert_eq!(stake(alice(), netuid), staked);
        assert_no_long_left(alice(), netuid);
        assert_invariants();
    });
}

#[test]
fn longs_expire_by_their_own_duration_and_share_the_budget_with_shorts() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap(netuid);
        uncap_longs();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_duration_blocks: 14_400,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            WorkBudgets {
                max_expiries_per_block: 2,
                ..Lending::work_budgets()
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
            assert_ok!(open_long(who, netuid, LIFT, LONG_COLLATERAL, 20 * RAO));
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
        // The longs are due after a day; the shorts, opened in the same block, are not.
        run_lending_to(7_200);
        assert_eq!((longs(), shorts()), (3, 2));
        run_lending_to(7_201);
        // Two expiries a block: the third long waits one block (invariant 9: the backlog is
        // bounded by the budget).
        assert_eq!((longs(), shorts()), (1, 2));
        run_lending_to(7_202);
        assert_eq!((longs(), shorts()), (0, 2));
        assert_invariants();

        // New longs, opened at block 7,202, and a short duration of one block more: the
        // shorts and, after a cut of the long duration, the longs are all due at block
        // 14,402. Both sides draw on the one budget, the shorts first.
        set_long_params(|params| params.max_long_duration_blocks = 50_400);
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_duration_blocks: 14_401,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        for who in [alice(), bob(), carol()] {
            assert_ok!(open_long(who, netuid, LIFT, LONG_COLLATERAL, 20 * RAO));
        }
        run_lending_to(14_401);
        assert_eq!((longs(), shorts()), (3, 2));
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        run_lending_to(14_402);
        assert_eq!((longs(), shorts()), (3, 0));
        run_lending_to(14_403);
        assert_eq!((longs(), shorts()), (1, 0));
        run_lending_to(14_404);
        assert_eq!((longs(), shorts()), (0, 0));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn raising_the_duration_extends_open_longs() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 20 * RAO));
        run_lending_to(7_000);
        set_long_params(|params| params.max_long_duration_blocks = 10_000);
        assert_eq!(Lending::long_expires_at(1), 10_001);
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
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        let other = another_subnet(1);
        give_stake(bob(), long_hotkey(), other, START_STAKE);
        assert_ok!(open_long(bob(), other, LIFT, LONG_COLLATERAL, 0));
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        run_lending_to(7_300);
        // Bob's long on the live subnet defaulted at its first charge. Alice's, on the
        // subnet being dissolved, lost its index entries and waits for the settlement.
        assert_eq!(
            lending_events()
                .iter()
                .filter(|event| matches!(event, Event::LongDefaulted { .. }))
                .count(),
            1
        );
        assert!(long(bob(), other).is_none());
        let pos = long(alice(), netuid).unwrap();
        assert_eq!((pos.interest, pos.accrual.due), (0, 0));
        assert_eq!(Due::<Test>::iter().count(), 0);
        assert_eq!(Expiries::<Test>::iter().count(), 0);
        assert_invariants();
    });
}

#[test]
fn the_refund_goes_to_the_stake_on_the_hotkey_of_the_open() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        // More collateral, from another hotkey of the holder.
        let other = U256::from(4_244);
        give_stake(alice(), other, netuid, 2_000 * RAO);
        assert_ok!(Lending::add_long_collateral(
            RuntimeOrigin::signed(alice()),
            netuid,
            2_000 * RAO,
            other
        ));
        let staked = stake(alice(), netuid);
        run_lending_to(1_801);
        let Event::LongDefaulted { alpha_refunded, .. } = last_event() else {
            panic!("the long defaulted");
        };
        assert!(alpha_refunded > 2_000 * RAO);
        // All of the refund is on the hotkey of the open, none on the other.
        assert_eq!(stake(alice(), netuid), staked + alpha_refunded);
        assert_eq!(stake_on(alice(), other, netuid), 0);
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
            0,
            hotkey
        ));
        // A hotkey swap removes the old hotkey's account.
        Owner::<Test>::remove(hotkey);
        assert!(!SubtensorModule::hotkey_account_exists(&hotkey));
        let staked = stake_on(alice(), hotkey, netuid);
        run_lending_to(1_801);
        let Event::LongDefaulted { alpha_refunded, .. } = last_event() else {
            panic!("the long defaulted");
        };
        // The refund is on the holder's stake on that hotkey, and the hotkey exists again,
        // for the holder: the stake can be moved or unstaked.
        assert_eq!(stake_on(alice(), hotkey, netuid), staked + alpha_refunded);
        assert!(SubtensorModule::hotkey_account_exists(&hotkey));
        assert_eq!(Owner::<Test>::get(hotkey), alice());
        assert_invariants();
    });
}
