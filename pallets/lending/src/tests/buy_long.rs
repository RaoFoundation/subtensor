//! A buying long (`SPEC-longs.md` section 20): the holder locks alpha, the pool lifts TAO,
//! and the same call spends that TAO on alpha that stays locked. It has its own switch, and
//! it shares the lift cap, the cover, the interest, the duration and the dissolution with
//! the borrow.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{
    assert_noop, assert_ok,
    storage::{TransactionOutcome, with_transaction},
};
use pallet_subtensor::{SubnetAlphaIn, SubnetAlphaOut, SubnetTAO};
use pallet_subtensor_swap::SwapBalancer;
use sp_core::U256;
use sp_runtime::{DispatchError, Perquintill};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    BuyLongLockedCollateral, BuyLongPositions, Error, Event, IsBuyLongingEnabled, IsLongingEnabled,
    LongParamsStore,
    params::LongParams,
    views::{BuyLongCloseQuote, BuyLongOpenQuote},
};

fn close(who: U256, netuid: NetUid) -> frame_support::dispatch::DispatchResult {
    Lending::close_buy_long(RuntimeOrigin::signed(who), netuid)
}

fn set_long_duration(blocks: u32) {
    assert_ok!(Lending::set_long_params(
        RuntimeOrigin::root(),
        LongParams {
            max_long_duration_blocks: blocks,
            ..LongParamsStore::<Test>::get()
        }
    ));
}

#[test]
fn conviction_locked_collateral_is_accepted_and_returns_still_locked() {
    for collateral in [LONG_COLLATERAL / 2, LONG_COLLATERAL] {
        new_test_ext().execute_with(|| {
            let netuid = long_subnet();
            // Only the conviction-locked collateral is on this wallet's source hotkey.
            assert_ok!(SubtensorModule::remove_stake(
                RuntimeOrigin::signed(alice()),
                long_hotkey(),
                netuid,
                AlphaBalance::from(START_STAKE - LONG_COLLATERAL),
            ));
            assert_ok!(Lending::set_is_buy_longing_enabled(
                RuntimeOrigin::root(),
                true
            ));
            assert_ok!(SubtensorModule::do_lock_stake(
                &alice(),
                netuid,
                &long_hotkey(),
                AlphaBalance::from(collateral),
            ));
            assert_noop!(
                open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
                Error::<Test>::InsufficientStake
            );
            assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
            let (_, lock) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
            assert_eq!(lock.locked_mass.to_u64(), collateral);
            assert!(
                pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none()
            );
            if collateral == LONG_COLLATERAL {
                // Closing immediately at a loss (swap fee) would burn locked collateral
                // and must be rejected without touching free wallet TAO; closing after a
                // price rise preserves the full lock.
                let tao_before = balance(&alice());
                assert_noop!(close(alice(), netuid), Error::<Test>::CloseInsolvent);
                assert_eq!(balance(&alice()), tao_before);
                let alpha = pool_alpha(netuid);
                SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 2));
                begin_block_on(netuid);
            }
            let tao_before_close = balance(&alice());
            assert_ok!(close(alice(), netuid));
            assert_eq!(balance(&alice()), tao_before_close);
            let returned =
                pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).unwrap();
            assert!(returned.locked_mass > AlphaBalance::ZERO);
            assert!(returned.locked_mass <= AlphaBalance::from(LONG_COLLATERAL));
            assert!(returned.locked_mass <= lock.locked_mass);
            assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
            assert_invariants();
        });
    }
}

#[test]
fn an_open_buy_long_lock_keeps_decaying_without_being_recreated_at_close() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        begin_block(200);
        let decayed = SubtensorModule::get_coldkey_lock(&alice(), netuid).unwrap();
        assert!(decayed.locked_mass.to_u64() < LONG_COLLATERAL);
        assert_ok!(close(alice(), netuid));
        let returned =
            pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).unwrap();
        assert!(returned.locked_mass <= decayed.locked_mass);
        assert_invariants();
    });
}
#[test]
fn a_natural_lock_expiry_clears_the_buy_long_lock_record() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let expiry = pallet_subtensor::UnlockRate::<Test>::get() * 50;
        begin_block(expiry);
        // Ordinary stake accounting uses this cleanup path, not the exact-hotkey test helper.
        SubtensorModule::cleanup_lock_if_zero(&alice(), netuid);
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert_invariants();
    });
}

#[test]
fn additional_stake_locked_on_the_source_keeps_its_own_conviction_accounting() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        begin_block(100);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(10 * RAO),
        ));
        let extra = SubtensorModule::get_coldkey_lock(&alice(), netuid)
            .unwrap()
            .locked_mass
            .saturating_sub(
                BuyLongLockedCollateral::<Test>::get(netuid, alice())
                    .unwrap()
                    .1
                    .locked_mass,
            );
        assert!(extra >= AlphaBalance::from(10 * RAO));
        assert_invariants();
        assert_ok!(close(alice(), netuid));
        let remaining = SubtensorModule::get_coldkey_lock(&alice(), netuid).unwrap();
        assert!(remaining.locked_mass >= extra);
        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert_invariants();
    });
}

#[test]
fn an_explicit_move_with_other_locked_stake_preserves_only_the_collateral_contribution() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let destination = U256::from(99);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &bob(),
            &destination
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        begin_block(100);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(10 * RAO),
        ));
        let collateral_mass = BuyLongLockedCollateral::<Test>::get(netuid, alice())
            .unwrap()
            .1
            .locked_mass;
        assert_ok!(SubtensorModule::do_move_lock(
            &alice(),
            &destination,
            netuid
        ));
        let moved = pallet_subtensor::Lock::<Test>::get((alice(), netuid, destination)).unwrap();
        let (_, side) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        assert!(side.locked_mass > AlphaBalance::ZERO);
        let combined = SubtensorModule::get_coldkey_lock(&alice(), netuid).unwrap();
        assert!(moved.locked_mass > AlphaBalance::ZERO);
        assert!(side.locked_mass <= collateral_mass);
        assert!(combined.locked_mass <= collateral_mass + AlphaBalance::from(10 * RAO));
        // This destination is owned by another coldkey, so the ordinary move resets conviction.
        assert_eq!(
            moved.conviction,
            substrate_fixed::types::U64F64::from_num(0)
        );
        assert_eq!(side.conviction, substrate_fixed::types::U64F64::from_num(0));
        run_lending_to(1_801);
        let (_, side) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        assert!(side.locked_mass < collateral_mass);
        // Conviction restarts at zero, then matures normally with the surviving mass.
        assert!(
            side.conviction < substrate_fixed::types::U64F64::from_num(collateral_mass.to_u64())
        );
        assert_ok!(close(alice(), netuid));
        assert_invariants();
    });
}

#[test]
fn moving_a_buy_long_lock_moves_its_position_and_future_reductions() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let destination = U256::from(99);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &destination
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert_ok!(SubtensorModule::do_move_lock(
            &alice(),
            &destination,
            netuid
        ));
        assert_eq!(buy_long(alice(), netuid).unwrap().hotkey, destination);
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, destination)).is_none());
        let (source, side) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        assert_eq!(source, destination);
        assert!(side.locked_mass > AlphaBalance::ZERO);
        assert_invariants();
        run_lending_to(1_801);
        assert!(long_charges()[0].2 > 0);
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        let (_, side) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        let moved = SubtensorModule::get_coldkey_lock(&alice(), netuid).unwrap();
        assert_eq!(side.locked_mass, moved.locked_mass);
        assert_eq!(side.conviction, moved.conviction);
        assert_ok!(close(alice(), netuid));
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, destination)).is_some());
        assert_invariants();
    });
}

#[test]
fn a_buying_long_locks_the_bought_alpha_and_pays_the_holder_no_tao() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let held = balance(&alice());
        let staked = stake(alice(), netuid);
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::BuyLongingDisabled
        );
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        let pool = (pool_tao(netuid), pool_alpha(netuid));
        let issued = alpha_issuance(netuid);
        let quote = Lending::quote_open_buy_long(netuid, LIFT, LONG_COLLATERAL).unwrap();
        // The cover is the cover of a borrow of the same lift.
        let required = required_alpha(netuid, LIFT, LONG_COLLATERAL);
        System::reset_events();
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        // The holder does not receive the lifted TAO.
        assert_eq!(balance(&alice()), held);
        let pos = buy_long(alice(), netuid).unwrap();
        assert_eq!(pos.lifted_tao, LIFT);
        let Event::BuyLongOpened {
            alpha_bought,
            collateral_locked,
            lifted_alpha,
            ..
        } = last_event()
        else {
            panic!("the buying long opened");
        };
        // The quote is the open.
        assert_eq!(
            quote,
            BuyLongOpenQuote {
                lifted_alpha,
                required_alpha: required,
                alpha_bought,
            }
        );
        // The lift takes alpha in the pool's own ratio: 100 TAO of 50,000 is 1,000 alpha of
        // 500,000. The buy returns a little less than that: it pays the price impact and
        // the swap fee.
        assert_eq!(lifted_alpha, 1_000 * RAO);
        assert!(alpha_bought > 990 * RAO && alpha_bought < 1_000 * RAO);
        assert_eq!(collateral_locked, LONG_COLLATERAL + alpha_bought);
        assert_eq!(pos.collateral, collateral_locked);
        assert_eq!(pos.lifted_alpha, lifted_alpha);
        assert_eq!(stake(alice(), netuid), staked - LONG_COLLATERAL);
        // The lifted TAO is back in the pool, less the swap fee of the buy. The pool holds
        // less alpha: the lifted alpha and the bought alpha are on the position's books.
        assert!(pool_tao(netuid) <= pool.0 && pool_tao(netuid) > pool.0 - LIFT / 100);
        assert_eq!(pool_alpha(netuid), pool.1 - lifted_alpha - alpha_bought);
        // No alpha is minted or burned.
        assert_eq!(alpha_issuance(netuid), issued);
        assert_eq!(lift_total(netuid), LIFT);
        assert_eq!(collateral_total(netuid), collateral_locked);
        assert_invariants();

        // A close in the same block sells locked alpha for the lifted TAO and returns the
        // rest. The holder pays the price impact of the round trip, in alpha.
        let quote = Lending::quote_close_buy_long(&alice(), netuid).unwrap();
        System::reset_events();
        assert_ok!(close(alice(), netuid));
        let Event::BuyLongClosed {
            lifted_tao,
            alpha_sold,
            collateral_returned,
            interest_burned,
            ..
        } = last_event()
        else {
            panic!("the buying long closed");
        };
        assert_eq!(
            quote,
            BuyLongCloseQuote {
                interest_burned,
                interest_alpha_sold: 0,
                lifted_tao,
                alpha_sold,
                lifted_alpha,
                collateral_returned,
            }
        );
        assert_eq!((lifted_tao, interest_burned), (LIFT, 0));
        assert_eq!(collateral_returned, collateral_locked - alpha_sold);
        assert!(alpha_sold > alpha_bought);
        assert!(buy_long(alice(), netuid).is_none());
        assert_eq!(balance(&alice()), held);
        assert_eq!(
            stake(alice(), netuid),
            staked - LONG_COLLATERAL + collateral_returned
        );
        assert!(stake(alice(), netuid) < staked);
        // The pool has its alpha back, and the alpha the round trip cost the holder.
        assert_eq!(pool_alpha(netuid), pool.1 + alpha_sold - alpha_bought);
        assert_eq!((lift_total(netuid), collateral_total(netuid)), (0, 0));
        assert_invariants();
    });
}

#[test]
fn the_buying_long_has_its_own_switch() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        for who in [alice(), bob()] {
            give_stake(who, long_hotkey(), netuid, START_STAKE);
        }
        assert!(!IsLongingEnabled::<Test>::get() && !IsBuyLongingEnabled::<Test>::get());
        // Shorting is on, so the chain has the pool of this block. Both kinds of long are
        // off.
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::LongingDisabled
        );
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::BuyLongingDisabled
        );
        // The switch of the borrow does not open a buying long.
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::BuyLongingDisabled
        );
        assert_noop!(
            Lending::quote_open_buy_long(netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::BuyLongingDisabled
        );
        // The switch of the buying long does not open a borrow.
        assert_ok!(Lending::set_is_longing_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_eq!(
            last_event(),
            Event::IsBuyLongingEnabledSet { enabled: true }
        );
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::LongingDisabled
        );
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        // The switch is root-only, and it stops new opens only: the open one still closes.
        assert_noop!(
            Lending::set_is_buy_longing_enabled(RuntimeOrigin::signed(alice()), false),
            DispatchError::BadOrigin
        );
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_noop!(
            open_buy_long(bob(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::BuyLongingDisabled
        );
        assert_ok!(close(alice(), netuid));
        let view = Lending::long_params_view();
        assert!(!view.is_longing_enabled && !view.is_buy_longing_enabled);
        assert_invariants();
    });
}

#[test]
fn a_stable_subnet_refuses_a_buying_long_open_and_quote() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        pallet_subtensor::SubnetMechanism::<Test>::insert(netuid, 0);
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::StableSubnetNotAllowed
        );
        assert_noop!(
            Lending::quote_open_buy_long(netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::StableSubnetNotAllowed
        );
        assert_invariants();
    });
}

#[test]
fn only_root_is_excluded_and_emission_flags_do_not_gate_a_buying_long_open() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_noop!(
            open_buy_long(alice(), NetUid::ROOT, LIFT, LONG_COLLATERAL),
            Error::<Test>::SubnetNotInEmission
        );
        assert_noop!(
            Lending::quote_open_buy_long(NetUid::ROOT, LIFT, LONG_COLLATERAL),
            Error::<Test>::SubnetNotInEmission
        );
        assert_noop!(
            open_buy_long(alice(), NetUid::from(77), LIFT, LONG_COLLATERAL),
            Error::<Test>::StableSubnetNotAllowed
        );
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(netuid, false);
        pallet_subtensor::NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert!(buy_long(alice(), netuid).is_some());
        assert_invariants();
    });
}

#[test]
fn flipping_emission_flags_after_open_does_not_stop_a_buying_long_charge_or_close() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(netuid, false);
        pallet_subtensor::NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        run_lending_to(1_801);
        assert_eq!(long_charges().len(), 1);
        assert_ok!(close(alice(), netuid));
        assert!(buy_long(alice(), netuid).is_none());
        assert_invariants();
    });
}

#[test]
fn the_checks_of_an_open_are_those_of_a_borrow_and_the_bought_alpha_covers_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        // Size and minimum size.
        assert_noop!(
            open_buy_long(alice(), netuid, 0, LONG_COLLATERAL),
            Error::<Test>::InvalidAmount
        );
        assert_noop!(
            open_buy_long(alice(), netuid, 10 * RAO - 1, LONG_COLLATERAL),
            Error::<Test>::BelowMinNotional
        );
        // The cover: the least collateral a borrow of the same lift needs, to the rao. The
        // alpha the buy adds, about 1,000 alpha here, does not count towards it.
        let least = least_collateral_for(netuid, LIFT);
        assert!(least > 5_000 * RAO);
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, least - 1),
            Error::<Test>::CoverageNotMet
        );
        assert_noop!(
            open_long(alice(), netuid, LIFT, least - 1),
            Error::<Test>::CoverageNotMet
        );
        // Stake the holder does not have.
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, START_STAKE + 1),
            Error::<Test>::InsufficientStake
        );
        // The bound on the buy: one rao more than the buy returns is refused.
        let bought = Lending::quote_open_buy_long(netuid, LIFT, least)
            .unwrap()
            .alpha_bought;
        assert_noop!(
            Lending::open_buy_long(
                RuntimeOrigin::signed(alice()),
                netuid,
                LIFT,
                least,
                long_hotkey(),
                bought + 1
            )
            .map_err(|e| e.error),
            Error::<Test>::SlippageExceeded
        );
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            least,
            long_hotkey(),
            bought
        ));
        assert_eq!(
            buy_long(alice(), netuid).unwrap().collateral,
            least + bought
        );
        // One buying long per coldkey per subnet. A borrow and a short next to it are
        // their own positions.
        begin_block_on(netuid);
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::PositionExists
        );
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        open_standard(alice(), netuid);
        assert_eq!(crate::HolderPositions::<Test>::get(alice()).len(), 3);
        assert_eq!(Lending::buy_longs_of(&alice()).len(), 1);
        assert_eq!(Lending::longs_of(&alice()).len(), 1);
        assert_eq!(Lending::positions_of(&alice()).len(), 1);
        assert_invariants();
    });
}

#[test]
fn borrows_and_buying_longs_share_the_lift_cap() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        // The cap is 1% of the pool TAO the lift leaves: about 495 TAO on 50,000.
        let room = Lending::market_view(netuid).unwrap().long_cap_room;
        assert!(room > 494 * RAO && room < 496 * RAO);
        assert_ok!(open_long(alice(), netuid, 300 * RAO, 50_000 * RAO));
        begin_block_on(netuid);
        // A buying long of 200 TAO would take the sum past the cap; one of 190 fits.
        assert_noop!(
            open_buy_long(bob(), netuid, 200 * RAO, 50_000 * RAO),
            Error::<Test>::LongInterestCapExceeded
        );
        assert_ok!(open_buy_long(bob(), netuid, 190 * RAO, 50_000 * RAO));
        assert_eq!(lift_total(netuid), 490 * RAO);
        begin_block_on(netuid);
        assert_noop!(
            open_long(carol(), netuid, 10 * RAO, 50_000 * RAO),
            Error::<Test>::LongInterestCapExceeded
        );
        // A close of either frees its part.
        assert_ok!(close(bob(), netuid));
        begin_block_on(netuid);
        assert_ok!(open_long(carol(), netuid, 10 * RAO, 50_000 * RAO));
        assert_invariants();
    });
}

#[test]
fn a_buying_long_pays_interest_by_sales_of_its_locked_alpha() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let opened = buy_long(alice(), netuid).unwrap();
        let held = balance(&alice());
        let issued = tao_issuance();
        System::reset_events();
        // The first scheduled charge: 1,800 blocks at the base rate of 20% a year.
        run_lending_to(1_801);
        let due = interest_at(LIFT, 2_000, 1_800);
        let charges = long_charges();
        assert_eq!(charges.len(), 1);
        let (who, burned, alpha_sold, rate_bps) = charges[0];
        assert_eq!((who, rate_bps), (alice(), 2_000));
        assert!(burned >= due && burned <= due + 2);
        assert!(alpha_sold > 0);
        let pos = buy_long(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, opened.collateral - alpha_sold);
        assert_eq!(collateral_total(netuid), pos.collateral);
        assert_eq!(pos.charge_by, 5_399);
        // The TAO the sale paid is burned, and nothing is taken from the holder.
        assert_eq!(tao_issuance(), issued - burned);
        assert_eq!(balance(&alice()), held);
        assert_invariants();
    });
}

#[test]
fn interest_reduces_the_buy_long_lock_and_hotkey_aggregate() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let held = balance(&alice());
        let aggregate_before =
            pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, long_hotkey()).unwrap();
        run_lending_to(1_801);
        let sold = long_charges()[0].2;
        assert!(sold > 0);
        let (_, lock) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        let aggregate =
            pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, long_hotkey()).unwrap();
        assert!(lock.locked_mass < AlphaBalance::from(LONG_COLLATERAL));
        assert!(aggregate.locked_mass < aggregate_before.locked_mass);
        assert_eq!(
            BuyLongLockedCollateral::<Test>::get(netuid, alice()),
            Some((long_hotkey(), lock))
        );
        assert_eq!(balance(&alice()), held);
        assert_invariants();
    });
}

#[test]
fn a_close_returns_more_alpha_after_a_rise_and_is_refused_under_water() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        uncover_longs();
        // A thin position: 100 TAO of buying against 200 alpha of the holder's own.
        assert_ok!(open_buy_long(alice(), netuid, LIFT, 200 * RAO));
        let opened = buy_long(alice(), netuid).unwrap();
        let bought = opened.collateral - 200 * RAO;
        let staked = stake(alice(), netuid);
        let held = balance(&alice());

        // The price falls to a tenth. All the locked alpha sells for less than the lifted
        // TAO: the close is refused, the position stays, and nothing is taken from the
        // holder.
        let alpha = pool_alpha(netuid);
        set_spot(netuid, 0.01);
        assert!(sale(netuid, opened.collateral) < LIFT);
        assert_noop!(close(alice(), netuid), Error::<Test>::CloseInsolvent);
        assert_noop!(
            Lending::quote_close_buy_long(&alice(), netuid),
            Error::<Test>::CloseInsolvent
        );
        assert_eq!(buy_long(alice(), netuid), Some(opened.clone()));
        assert_eq!(balance(&alice()), held);

        // The price doubles from the open. The lifted TAO now costs about half of the
        // alpha it bought: the holder gets back its own alpha and about half of the bought.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 2));
        begin_block_on(netuid);
        System::reset_events();
        assert_ok!(close(alice(), netuid));
        let Event::BuyLongClosed {
            alpha_sold,
            collateral_returned,
            ..
        } = last_event()
        else {
            panic!("the buying long closed");
        };
        assert!(alpha_sold < bought * 6 / 10 && alpha_sold > bought * 4 / 10);
        assert_eq!(collateral_returned, opened.collateral - alpha_sold);
        assert_eq!(stake(alice(), netuid), staked + collateral_returned);
        assert!(collateral_returned > 200 * RAO + bought * 4 / 10);
        assert_eq!(balance(&alice()), held);
        assert_invariants();
    });
}

#[test]
fn a_buying_long_expires_with_emission_flags_off() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        set_long_duration(7_200);
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(netuid, false);
        pallet_subtensor::NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        run_lending_to(7_201);
        assert!(lending_events().iter().any(|event| matches!(
            event,
            Event::BuyLongExpired { who, .. } if *who == alice()
        )));
        assert!(buy_long(alice(), netuid).is_none());
        assert_invariants();
    });
}

#[test]
fn an_expired_buying_long_defaults_and_nothing_is_taken_from_the_holder() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        set_long_duration(7_200);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let staked = stake(alice(), netuid);
        let held = balance(&alice());
        let pool_a = pool_alpha(netuid);
        System::reset_events();
        run_lending_to(7_201);
        assert!(buy_long(alice(), netuid).is_none());
        let expired = lending_events()
            .into_iter()
            .find_map(|event| match event {
                Event::BuyLongExpired {
                    who,
                    lifted_tao,
                    lifted_alpha,
                    alpha_kept,
                    alpha_refunded,
                    ..
                } => Some((who, lifted_tao, lifted_alpha, alpha_kept, alpha_refunded)),
                _ => None,
            })
            .expect("the buying long expired");
        let (who, lifted_tao, lifted_alpha, alpha_kept, alpha_refunded) = expired;
        assert_eq!((who, lifted_tao), (alice(), LIFT));
        // The pool keeps the alpha whose sale would pay the lifted TAO, about what the TAO
        // bought, and the rest goes back to the stake.
        assert!(alpha_kept > 900 * RAO && alpha_kept < 1_100 * RAO);
        assert_eq!(stake(alice(), netuid), staked + alpha_refunded);
        assert!(alpha_refunded > LONG_COLLATERAL - 200 * RAO);
        let sold_for_interest: u64 = long_charges().iter().map(|charge| charge.2).sum();
        assert_eq!(
            pool_alpha(netuid),
            pool_a + sold_for_interest + lifted_alpha + alpha_kept
        );
        // The holder never received the lifted TAO, and none is asked of it.
        assert_eq!(balance(&alice()), held);
        assert_eq!((lift_total(netuid), collateral_total(netuid)), (0, 0));
        let lock = pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey()))
            .expect("the surviving collateral remains conviction locked");
        assert!(lock.locked_mass < AlphaBalance::from(alpha_refunded));
        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert_invariants();
    });
}

#[test]
fn a_charge_that_uses_up_the_locked_alpha_defaults_the_buying_long() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        // Interest has eaten nearly all of the locked alpha: the test writes the books.
        BuyLongPositions::<Test>::mutate(netuid, alice(), |pos| {
            let pos = pos.as_mut().unwrap();
            crate::LongCollateralTotal::<Test>::mutate(netuid, |total| {
                *total = *total - pos.collateral + 1_000;
            });
            pos.collateral = 1_000;
            pallet_subtensor::DecayingHotkeyLock::<Test>::mutate(netuid, long_hotkey(), |lock| {
                lock.as_mut().unwrap().locked_mass = AlphaBalance::from(1_000);
            });
            crate::BuyLongLockedCollateral::<Test>::mutate(netuid, alice(), |entry| {
                entry.as_mut().unwrap().1.locked_mass = AlphaBalance::from(1_000);
            });
        });
        System::reset_events();
        run_lending_to(1_801);
        assert!(buy_long(alice(), netuid).is_none());
        assert!(lending_events().iter().any(|event| matches!(
            event,
            Event::BuyLongDefaulted {
                alpha_kept: 0,
                alpha_refunded: 0,
                ..
            }
        )));
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert_invariants();
    });
}

#[test]
fn a_dissolution_settles_a_buying_long_on_the_share_of_its_locked_alpha() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let pos = buy_long(alice(), netuid).unwrap();
        let held = balance(&alice());
        let events = dissolve_to_completion(netuid);
        let settled: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::LongSettledOnDissolution {
                    who, paid, refund, ..
                } => Some((*who, *paid, *refund)),
                _ => None,
            })
            .collect();
        assert_eq!(settled.len(), 1);
        let (who, paid, refund) = settled[0];
        assert_eq!(who, alice());
        // The lifted TAO is deducted from the share, and the holder is paid the rest.
        assert_eq!(paid, LIFT);
        assert!(refund > 0);
        // The cleanup also pays the holder for the stake it still has.
        assert!(balance(&alice()) >= held + refund);
        assert!(pos.collateral > LONG_COLLATERAL);
        assert!(buy_long(alice(), netuid).is_none());
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        assert!(!has_lending_records(netuid));
        assert_invariants();
    });
}

#[test]
fn a_coldkey_swap_moves_a_buying_long() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let pos = buy_long(alice(), netuid).unwrap();
        let new = U256::from(9_001);
        assert_ok!(Lending::rekey_positions(&alice(), &new));
        assert!(buy_long(alice(), netuid).is_none());
        assert_eq!(buy_long(new, netuid), Some(pos));
        assert_eq!(Lending::buy_longs_of(&new).len(), 1);
        assert_invariants();
    });
}

// Separating conviction collateral must preserve unrelated main locked stake and leave
// 90k available after taking 10k collateral from 100k stake.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn a_partial_buy_long_lock_is_separate_and_returns_without_erasing_the_remainder() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let collateral = LONG_COLLATERAL;
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(collateral),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, collateral));
        let main = pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey()));
        assert!(main.is_none());
        let (_, side) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        assert_eq!(side.locked_mass, AlphaBalance::from(collateral));
        assert_eq!(
            SubtensorModule::available_to_unstake(&alice(), netuid),
            AlphaBalance::from(90_000 * RAO)
        );
        run_lending_to(1_801);
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        let before = SubtensorModule::get_coldkey_lock(&alice(), netuid).unwrap();
        assert_ok!(close(alice(), netuid));
        let returned =
            pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).unwrap();
        assert!(returned.locked_mass <= before.locked_mass);
        assert!(returned.locked_mass > AlphaBalance::ZERO);
        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert_invariants();
    });
}

// A sibling lock backed only by stake on the buy-long source cannot be used as collateral.
// The fixture starts with 40k on the sibling, then adds 10k so the buy-long can proceed.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn a_second_hotkeys_lock_cannot_back_a_buy_long() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let other = U256::from(9_777);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &other
        ));
        give_stake(alice(), other, netuid, 40_000 * RAO);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &other,
            AlphaBalance::from(50_000 * RAO),
        ));
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::InsufficientStake
        );
        give_stake(alice(), other, netuid, 10_000 * RAO);
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert_invariants();
    });
}

// An open buy-long's separated lock cannot leave its hotkey through a stake transfer.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn an_open_buy_long_lock_cannot_move_on_a_same_subnet_transfer() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let side = BuyLongLockedCollateral::<Test>::get(netuid, alice());
        // Sender with no normal Lock and a live BuyLongLockedCollateral can transfer
        // unrelated free stake while the off-stake buy-long lock stays intact.
        assert_ok!(SubtensorModule::transfer_lock_with_policy(
            &alice(),
            &bob(),
            &long_hotkey(),
            netuid,
            AlphaBalance::from(100 * RAO),
            None,
            false,
        ));
        assert_eq!(BuyLongLockedCollateral::<Test>::get(netuid, alice()), side);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(100 * RAO),
        ));
        let other = U256::from(9_778);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &other
        ));
        assert_noop!(
            SubtensorModule::do_lock_stake(&alice(), netuid, &other, AlphaBalance::from(RAO)),
            pallet_subtensor::Error::<Test>::LockHotkeyMismatch
        );
        // Recipient with a live BuyLongLockedCollateral rejects incoming locked stake on a
        // different hotkey so two Lock rows on different hotkeys cannot be created.
        give_stake(bob(), other, netuid, 1_000 * RAO);
        let bob_total = SubtensorModule::total_coldkey_alpha_on_subnet(&bob(), netuid);
        assert_ok!(SubtensorModule::do_lock_stake(
            &bob(),
            netuid,
            &other,
            bob_total,
        ));
        assert_noop!(
            SubtensorModule::transfer_lock_with_policy(
                &bob(),
                &alice(),
                &other,
                netuid,
                AlphaBalance::from(1_000 * RAO),
                None,
                false,
            ),
            pallet_subtensor::Error::<Test>::LockHotkeyMismatch
        );
        assert_invariants();
    });
}

// A separated contribution must move aggregate buckets before the perpetual policy flips.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn switching_perpetual_mode_rebuckets_a_separated_buy_long_lock() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        begin_block(100);
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        let (_, side) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        let perpetual = pallet_subtensor::HotkeyLock::<Test>::get(netuid, long_hotkey()).unwrap();
        assert!(side.locked_mass < AlphaBalance::from(LONG_COLLATERAL));
        assert!(side.locked_mass > AlphaBalance::ZERO);
        assert_eq!(perpetual.locked_mass, side.locked_mass);
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, long_hotkey()).is_none());
        assert_ok!(close(alice(), netuid));
        assert_invariants();
    });
}

// A same-block open/close must not launder a perpetual lock through gross collateral sales.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn one_block_perpetual_open_and_close_preserves_the_returned_lock() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let before = SubtensorModule::get_coldkey_lock(&alice(), netuid).unwrap();
        // Same-block close at a loss (swap fee) cannot burn perpetual locked collateral
        // and never debits free wallet TAO even when the holder holds plenty of free TAO.
        let tao_before = balance(&alice());
        assert!(tao_before >= START_BALANCE);
        assert_noop!(close(alice(), netuid), Error::<Test>::CloseInsolvent);
        assert_eq!(balance(&alice()), tao_before);
        // Once the position is in profit so sellable alpha covers the loan without burning
        // locked collateral, close succeeds and returns the full perpetual lock.
        let alpha = pool_alpha(netuid);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 2));
        assert_ok!(close(alice(), netuid));
        assert_eq!(balance(&alice()), tao_before);
        let returned =
            pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).unwrap();
        assert_eq!(returned.locked_mass, before.locked_mass);
        assert!(pallet_subtensor::HotkeyLock::<Test>::get(netuid, long_hotkey()).is_some());
        assert_invariants();
    });
}

fn xorshift(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn log_uniform(state: &mut u64, lo: u64, hi: u64) -> u64 {
    if lo >= hi {
        return lo;
    }
    let t = (xorshift(state) % 10_000) as f64 / 10_000.0;
    let value = ((lo as f64).ln() + t * ((hi as f64).ln() - (lo as f64).ln())).exp();
    (value as u64).clamp(lo, hi)
}

// The close of a buying long sells the alpha the pool formula gives for the lifted TAO,
// rounded up, in one sale with no margin. This search measures how far that sale can come
// up short of the lifted TAO although the locked alpha is worth more. A close that refused
// every such sale would refuse closes for a rounding miss, so the close counts the sale
// as paid when the pool takes all of it. The miss is at most a few rao.
#[test]
fn the_sale_of_a_close_misses_the_lifted_tao_by_rounding_only() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(u64::MAX / 2));
        let mut rng = 0x0BAD_5EED_1234_5678_u64;
        let mut cases: Vec<(u64, u64, u64, u64)> = Vec::new();
        for weight in [1, 50, 99] {
            for lift in [RAO / 10, 10 * RAO, 400 * RAO] {
                cases.push((50_000 * RAO, RAO, lift, weight));
                cases.push((50_000 * RAO, 500_000 * RAO, lift, weight));
                cases.push((1_000 * RAO, 1_000_000_000 * RAO, lift, weight));
            }
        }
        for _ in 0..2_000 {
            let weight = [1, 10, 50, 90, 99][(xorshift(&mut rng) % 5) as usize];
            let tao = log_uniform(&mut rng, 100 * RAO, 1_000_000 * RAO);
            let price = log_uniform(&mut rng, 1, 50_000 * RAO);
            let alpha = (u128::from(tao) * u128::from(RAO) / u128::from(price)).max(2);
            if alpha > u128::from(u64::MAX / 4) {
                continue;
            }
            // A lift between the smallest size and a twentieth of the pool.
            let lift = log_uniform(&mut rng, RAO / 10, tao / 20);
            cases.push((tao, alpha as u64, lift, weight));
        }

        let (mut checked, mut misses, mut worst) = (0u32, 0u32, 0u64);
        let mut worst_case = String::new();
        for (tao, alpha, lift, weight) in cases {
            SubnetTAO::<Test>::insert(netuid, TaoBalance::from(tao));
            SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha));
            let mut balancer = SwapBalancer::<Test>::get(netuid);
            balancer
                .set_quote_weight(Perquintill::from_percent(weight))
                .unwrap();
            SwapBalancer::<Test>::insert(netuid, balancer);
            // Locked alpha worth well above the lifted TAO.
            let locked = alpha;
            let worth = sale(netuid, locked);
            if worth < lift {
                continue;
            }
            let sold = Lending::alpha_to_raise(netuid, locked, worth, lift);
            let sale = with_transaction(|| {
                let sale = SubtensorModule::lending_sell(netuid, AlphaBalance::from(sold));
                TransactionOutcome::Rollback(
                    sale.map(|(taken, paid)| (taken.to_u64(), paid.to_u64())),
                )
            });
            let Ok((taken, paid)) = sale else { continue };
            // The pool takes the whole sale: the close does not refuse it.
            assert_eq!(taken, sold, "tao {tao} alpha {alpha} lift {lift} weight {weight}%");
            checked += 1;
            if paid < lift {
                misses += 1;
                if lift - paid > worst {
                    worst = lift - paid;
                    worst_case = format!(
                        "tao {tao} alpha {alpha} lift {lift} weight {weight}% sold {sold} paid {paid}"
                    );
                }
            }
        }
        eprintln!(
            "close sale: {checked} sales, {misses} short of the lifted TAO, worst {worst} rao ({worst_case})"
        );
        assert!(checked > 1_000, "the search priced only {checked} sales");
        // A miss is the rounding of the formula: a few rao, never a part of the debt.
        assert!(
            worst <= 10,
            "a close sale came up short by {worst} rao: {worst_case}"
        );
    });
}

#[test]
fn buy_long_principal_cannot_print_flow_at_open_close_or_expiry() {
    for expire in [true, false] {
        new_test_ext().execute_with(|| {
            let net = buy_long_subnet();
            set_long_duration(7200);
            SubtensorModule::start_flow();
            assert_ok!(open_buy_long(alice(), net, LIFT, LONG_COLLATERAL));
            assert_eq!(SubtensorModule::credited_flow(net), Default::default());
            if expire {
                run_lending_to(7201);
                assert!(buy_long(alice(), net).is_none());
                // Only the sale paying interest can debit the pool.
                assert!(SubtensorModule::credited_flow(net).0 <= 0);
            } else {
                assert_ok!(close(alice(), net));
                assert_eq!(SubtensorModule::credited_flow(net), Default::default());
            }
        });
    }
}

#[test]
fn cash_borrow_debits_lift_and_repayment_does_not_touch_unmatured_u() {
    new_test_ext().execute_with(|| {
        let net = long_subnet();
        SubtensorModule::start_flow();
        open_standard_long(alice(), net);
        assert_eq!(SubtensorModule::credited_flow(net).0, -i128::from(LIFT));
        assert!(crate::LongFlowOpened::<Test>::contains_key(net, alice()));
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), net));
        assert!(!crate::LongFlowOpened::<Test>::contains_key(net, alice()));
        let (n, u, r) = SubtensorModule::credited_flow(net);
        assert_eq!(n, 0);
        assert_eq!(u.to_num::<u64>(), 0);
        assert_eq!(r.to_num::<i128>(), 0);
        assert_eq!(SubtensorModule::pending_short_covers(net), 0);
    });
}

#[test]
fn finding3_cash_borrow_long_churn_100x_and_held_close_never_shrink_u_or_pump_r() {
    use substrate_fixed::types::{I96F32, U64F64};
    // (a) & (c): 100x same-block open_long + close_long leaves DeltaN = 0, DeltaU = 0, DeltaR = 0
    // both when U = 0 and when U > 0 (never shrinks someone else's U).
    for with_u in [false, true] {
        new_test_ext().execute_with(|| {
            let net = long_subnet();
            SubtensorModule::start_flow();
            if with_u {
                assert_ok!(SubtensorModule::add_stake(
                    RuntimeOrigin::signed(bob()),
                    long_hotkey(),
                    net,
                    TaoBalance::from(50 * RAO),
                ));
            }
            let before = SubtensorModule::credited_flow(net);
            if with_u {
                assert!(before.1 > U64F64::default());
            }
            for _ in 0..100 {
                open_standard_long(alice(), net);
                let during = SubtensorModule::credited_flow(net);
                assert_eq!(during.0, before.0 - i128::from(LIFT));
                assert_eq!(during.1, before.1);
                assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), net));
                assert_eq!(SubtensorModule::credited_flow(net), before);
            }
        });
    }

    // (b): holding a cash-borrow long for dt > 0 and closing gives DeltaR <= 0 (never pumps R).
    new_test_ext().execute_with(|| {
        let net = long_subnet();
        SubtensorModule::start_flow();
        open_standard_long(alice(), net);
        run_lending_to(1_000);
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), net));
        let (n, u, r) = SubtensorModule::credited_flow(net);
        assert_eq!(u, U64F64::default());
        assert!(n <= 0);
        assert!(r <= I96F32::default());
    });
}

#[test]
fn buy_long_unwind_cannot_mature_an_external_purchase() {
    new_test_ext().execute_with(|| {
        let net = buy_long_subnet();
        SubtensorModule::start_flow();
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(alice()),
            long_hotkey(),
            net,
            TaoBalance::from(RAO)
        ));
        let held = SubtensorModule::credited_flow(net);
        assert!(held.0 > 0);
        assert_ok!(open_buy_long(alice(), net, LIFT, LONG_COLLATERAL));
        assert_eq!(SubtensorModule::credited_flow(net), held);
        assert_ok!(close(alice(), net));
        assert_eq!(SubtensorModule::credited_flow(net), held);
    });
}

#[test]
fn audit_fix_1_set_perpetual_lock_rebuckets_normal_and_buy_long_together() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        // Lock both a buy-long portion and an additional normal portion on the same hotkey.
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL * 2),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_some());
        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_some());

        begin_block(100);
        // Flip decaying -> perpetual: both locks must roll under decaying and move to HotkeyLock.
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        let normal = pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).unwrap();
        let (_, side) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        let perp = pallet_subtensor::HotkeyLock::<Test>::get(netuid, long_hotkey()).unwrap();
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, long_hotkey()).is_none());
        assert_eq!(
            perp.locked_mass,
            normal.locked_mass.saturating_add(side.locked_mass)
        );
        assert_eq!(
            perp.conviction,
            normal.conviction.saturating_add(side.conviction)
        );
        assert_invariants();

        // Flip perpetual -> decaying: both locks must move cleanly back to DecayingHotkeyLock.
        begin_block(200);
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            false,
        ));
        let normal2 =
            pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).unwrap();
        let (_, side2) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        let dec = pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, long_hotkey()).unwrap();
        assert!(pallet_subtensor::HotkeyLock::<Test>::get(netuid, long_hotkey()).is_none());
        assert_eq!(
            dec.locked_mass,
            normal2.locked_mass.saturating_add(side2.locked_mass)
        );
        assert_invariants();
    });
}

#[test]
fn audit_fix_2_lock_stake_inner_does_not_double_count_buy_long_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let extra = 500 * RAO;
        // Leave alice with exactly LONG_COLLATERAL + extra on-stake alpha.
        assert_ok!(SubtensorModule::remove_stake(
            RuntimeOrigin::signed(alice()),
            long_hotkey(),
            netuid,
            AlphaBalance::from(START_STAKE - LONG_COLLATERAL - extra),
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        // Only `extra` remains on-stake; trying to lock more than `extra` must fail.
        assert_noop!(
            SubtensorModule::do_lock_stake(
                &alice(),
                netuid,
                &long_hotkey(),
                AlphaBalance::from(extra + 1),
            ),
            pallet_subtensor::Error::<Test>::InsufficientStakeForLock
        );
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(extra),
        ));
        assert_invariants();
    });
}

#[test]
fn audit_fix_4_voluntary_close_rejects_interest_or_loss_burn_of_locked_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let before_pos = BuyLongPositions::<Test>::get(netuid, alice()).unwrap();
        let before_lock = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();

        // Advance time so interest accrues and would burn into the perpetual locked collateral.
        run_lending_to(500);
        // Voluntary close rejects with CloseInsolvent rather than burning locked collateral
        // or debiting free wallet TAO (even when Alice holds plenty of free TAO).
        let tao_before = balance(&alice());
        assert!(tao_before >= START_BALANCE);
        assert_noop!(close(alice(), netuid), Error::<Test>::CloseInsolvent);
        assert_eq!(balance(&alice()), tao_before);
        // Storage layer rolled back cleanly: position and locked collateral are unchanged.
        assert_eq!(
            BuyLongPositions::<Test>::get(netuid, alice()),
            Some(before_pos)
        );
        assert_eq!(
            BuyLongLockedCollateral::<Test>::get(netuid, alice()),
            Some(before_lock)
        );
        assert_invariants();
    });
}

#[test]
fn audit_fix_5_locking_coldkeys_preserved_on_self_move_and_zero_normal_lock() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL * 2),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        // Self-move must not delete LockingColdkeys.
        assert_ok!(SubtensorModule::do_move_lock(
            &alice(),
            &long_hotkey(),
            netuid
        ));
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            long_hotkey(),
            alice()
        )));

        // Zeroing the normal Lock while BuyLongLockedCollateral is live must keep LockingColdkeys.
        SubtensorModule::insert_lock_state(
            &alice(),
            netuid,
            &long_hotkey(),
            pallet_subtensor::staking::lock::LockState {
                locked_mass: AlphaBalance::ZERO,
                conviction: substrate_fixed::types::U64F64::from_num(0),
                last_update: System::block_number(),
            },
        );
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            long_hotkey(),
            alice()
        )));
    });
}

#[test]
fn audit_fix_7_conviction_debit_before_zeroing_and_zero_mass_reduce() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let src = U256::from(9_801);
        let dst = U256::from(9_802);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &src
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &bob(),
            &dst
        ));

        let now = System::block_number();
        // Conviction-only residual lock (locked_mass = 0, conviction > 0) on `src`.
        let residual = pallet_subtensor::staking::lock::LockState {
            locked_mass: AlphaBalance::ZERO,
            conviction: substrate_fixed::types::U64F64::from_num(500 * RAO),
            last_update: now,
        };
        pallet_subtensor::DecayingHotkeyLock::<Test>::insert(netuid, src, residual.clone());

        // Migrating with preserve_conviction = false must debit source conviction before returning None.
        let moved = SubtensorModule::lending_lock_after_migration(
            &alice(),
            netuid,
            &src,
            &dst,
            &residual,
            Some(false),
            Some(false),
            Some(false),
            Some(false),
            false,
        );
        assert!(moved.is_none());
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, src).is_none());
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, dst).is_none());

        // Reducing a conviction-only lock with remaining_collateral = 0 must debit aggregate conviction.
        pallet_subtensor::DecayingHotkeyLock::<Test>::insert(netuid, src, residual.clone());
        let reduced = SubtensorModule::lending_reduce_buy_long_lock(
            netuid,
            &alice(),
            &src,
            residual,
            AlphaBalance::ZERO,
        )
        .unwrap();
        assert!(reduced.is_zero());
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, src).is_none());
    });
}

#[test]
fn audit_fix_10_take_buy_long_stake_subtracts_sibling_miner_collateral_and_rolls() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let sibling = U256::from(9_810);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &sibling
        ));
        // Sibling has 20_000 RAO stake, 15_000 RAO locked, and 10_000 RAO miner collateral.
        // Remaining unencumbered sibling stake is 20_000 - 10_000 = 10_000 < 15_000 locked,
        // so taking buy-long stake from `long_hotkey()` must be rejected.
        give_stake(alice(), sibling, netuid, 20_000 * RAO);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &sibling,
            AlphaBalance::from(15_000 * RAO),
        ));
        pallet_subtensor::MinerCollateral::<Test>::insert(
            (netuid, sibling, alice()),
            pallet_subtensor::MinerCollateralState {
                locked: AlphaBalance::from(10_000 * RAO),
                drain_ratio: substrate_fixed::types::U64F64::from_num(0),
                min_locked: AlphaBalance::ZERO,
                earned: AlphaBalance::ZERO,
            },
        );
        pallet_subtensor::ColdkeyMinerCollateral::<Test>::insert(
            netuid,
            alice(),
            AlphaBalance::from(10_000 * RAO),
        );
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::InsufficientStake
        );

        // After enough blocks pass, the decaying sibling lock rolls down below 10_000 RAO,
        // so rolling forward allows the buy-long open to succeed.
        begin_block(1_000_000);
        begin_block_on(netuid);
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert_invariants();
    });
}

#[test]
fn audit_fix_11_set_subnet_owner_hotkey_rolls_incoming_buy_long_before_insert() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let incoming = U256::from(9_820);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &incoming
        ));
        give_stake(alice(), incoming, netuid, LONG_COLLATERAL);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &incoming,
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            incoming,
            0,
        ));
        begin_block(100);
        // Promoting `incoming` to SubnetOwnerHotkey is O(1) lazy: individual locks settle
        // on next touch, preserving decayed locked_mass and try_state invariants.
        assert_ok!(SubtensorModule::set_subnet_owner_hotkey(netuid, &incoming));
        let (_, side) = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        let rolled = SubtensorModule::lending_roll_lock(&alice(), netuid, &incoming, side);
        assert!(rolled.locked_mass < AlphaBalance::from(LONG_COLLATERAL));
        assert_invariants();
    });
}

#[test]
fn audit_fix_12_auto_lock_owner_cut_targets_buy_long_hotkey() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let owner_ck = pallet_subtensor::SubnetOwner::<Test>::get(netuid);
        let owner_hk = pallet_subtensor::SubnetOwnerHotkey::<Test>::get(netuid);
        let other_hk = U256::from(9_830);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &owner_ck, &other_hk
        ));
        give_stake(owner_ck, other_hk, netuid, LONG_COLLATERAL);
        assert_ok!(SubtensorModule::do_lock_stake(
            &owner_ck,
            netuid,
            &other_hk,
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(owner_ck),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            other_hk,
            0,
        ));
        assert!(pallet_subtensor::Lock::<Test>::get((owner_ck, netuid, other_hk)).is_none());

        pallet_subtensor::OwnerCutAutoLockEnabled::<Test>::insert(netuid, true);
        let cut = AlphaBalance::from(1_000 * RAO);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &owner_hk, &owner_ck, netuid, cut,
        );
        SubtensorModule::auto_lock_owner_cut(netuid, cut);

        let lock = pallet_subtensor::Lock::<Test>::get((owner_ck, netuid, other_hk))
            .expect("auto_lock_owner_cut must lock onto the owner's buy-long hotkey");
        assert_eq!(lock.locked_mass, cut);
        assert!(pallet_subtensor::Lock::<Test>::get((owner_ck, netuid, owner_hk)).is_none());
        assert_invariants();
    });
}

#[test]
fn buy_long_default_cleans_up_locking_coldkeys_and_allows_new_lock_on_other_hotkey() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let other_hk = U256::from(9_840);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &other_hk
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            long_hotkey(),
            alice()
        )));

        // Exhaust collateral via scheduled interest charge -> default.
        BuyLongPositions::<Test>::mutate(netuid, alice(), |pos| {
            let pos = pos.as_mut().unwrap();
            crate::LongCollateralTotal::<Test>::mutate(netuid, |total| {
                *total = *total - pos.collateral + 1_000;
            });
            pos.collateral = 1_000;
            pallet_subtensor::DecayingHotkeyLock::<Test>::mutate(netuid, long_hotkey(), |lock| {
                lock.as_mut().unwrap().locked_mass = AlphaBalance::from(1_000);
            });
            crate::BuyLongLockedCollateral::<Test>::mutate(netuid, alice(), |entry| {
                entry.as_mut().unwrap().1.locked_mass = AlphaBalance::from(1_000);
            });
        });
        System::reset_events();
        run_lending_to(1_801);

        assert!(buy_long(alice(), netuid).is_none());
        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert!(
            !pallet_subtensor::LockingColdkeys::<Test>::contains_key((
                netuid,
                long_hotkey(),
                alice()
            )),
            "defaulting a buy-long must remove stale LockingColdkeys on the old hotkey"
        );

        // Creating a new conviction lock on another hotkey succeeds cleanly without stale index.
        give_stake(alice(), other_hk, netuid, 5_000 * RAO);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &other_hk,
            AlphaBalance::from(5_000 * RAO),
        ));
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            other_hk,
            alice()
        )));
        assert!(!pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            long_hotkey(),
            alice()
        )));
        assert_invariants();
    });
}

#[test]
fn buy_long_lock_decay_removal_in_hooks_cleans_up_locking_coldkeys() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let incoming = U256::from(9_845);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &incoming
        ));
        give_stake(alice(), incoming, netuid, LONG_COLLATERAL);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &incoming,
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            incoming,
            0,
        ));
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, incoming)).is_none());
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            incoming,
            alice()
        )));

        // Advance past full decay of the decaying lock, then trigger on_lock_policy_change.
        begin_block(100_000_000);
        <Lending as pallet_subtensor::LendingInterface<U256>>::on_lock_policy_change(
            &alice(),
            netuid,
            &incoming,
        );

        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert!(
            !pallet_subtensor::LockingColdkeys::<Test>::contains_key((netuid, incoming, alice())),
            "removing a decayed BuyLongLockedCollateral in hooks must clean up LockingColdkeys"
        );
        assert_invariants();
    });
}

#[test]
fn move_buy_long_lock_releases_unused_old_hotkey_from_staking_hotkeys() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let old_hk = U256::from(9_850);
        let new_hk = U256::from(9_851);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &old_hk
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &new_hk
        ));
        give_stake(alice(), old_hk, netuid, LONG_COLLATERAL);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &old_hk,
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            old_hk,
            0,
        ));
        assert!(pallet_subtensor::StakingHotkeys::<Test>::get(alice()).contains(&old_hk));

        assert_ok!(SubtensorModule::do_move_lock(&alice(), &new_hk, netuid));

        assert_eq!(buy_long(alice(), netuid).unwrap().hotkey, new_hk);
        assert!(
            !pallet_subtensor::StakingHotkeys::<Test>::get(alice()).contains(&old_hk),
            "old hotkey with no remaining stake or positions must be removed from StakingHotkeys"
        );
        assert_invariants();
    });
}

#[test]
fn move_buy_long_lock_keeps_old_hotkey_in_staking_hotkeys_when_other_stake_exists() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let other_netuid = another_subnet(2);
        let old_hk = U256::from(9_860);
        let new_hk = U256::from(9_861);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &old_hk
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &new_hk
        ));
        give_stake(alice(), old_hk, netuid, LONG_COLLATERAL);
        give_stake(alice(), old_hk, other_netuid, 1_000 * RAO);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &old_hk,
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            old_hk,
            0,
        ));

        assert_ok!(SubtensorModule::do_move_lock(&alice(), &new_hk, netuid));

        assert_eq!(buy_long(alice(), netuid).unwrap().hotkey, new_hk);
        assert!(
            pallet_subtensor::StakingHotkeys::<Test>::get(alice()).contains(&old_hk),
            "old hotkey holding stake on another subnet must remain in StakingHotkeys"
        );
        assert_invariants();
    });
}

#[test]
fn followup_1_dual_lock_escape_rejected_on_move_lock_and_migrated_on_fallback() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let owner_hk = U256::from(9_902);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &U256::from(1),
            &owner_hk
        ));
        pallet_subtensor::SubnetOwnerHotkey::<Test>::insert(netuid, owner_hk);
        let hk1 = long_hotkey();
        let hk2 = U256::from(9_901);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &bob(),
            &hk2
        ));

        // Alice locks `A = LONG_COLLATERAL + 100` perpetually on `hk1`, stakes dust on
        // `owner_hk`, and opts into RejectStakingHotkeyGrowth.
        let total_locked = LONG_COLLATERAL + 100;
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &hk1,
            AlphaBalance::from(total_locked),
        ));
        give_stake(alice(), owner_hk, netuid, 1_000);
        pallet_subtensor::AccountFlags::<Test>::insert(
            alice(),
            pallet_subtensor::ACCOUNT_FLAGS_REJECT_STAKING_HOTKEY_GROWTH,
        );

        // Open buy-long with `A - 100`, leaving 100 rao in `Lock(alice, netuid, hk1)`.
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            hk1,
            0,
        ));
        assert_eq!(
            pallet_subtensor::Lock::<Test>::get((alice(), netuid, hk1))
                .unwrap()
                .locked_mass,
            AlphaBalance::from(100)
        );

        // Moving the lock onto unadmitted third-party `hk2` must be rejected.
        assert_noop!(
            SubtensorModule::do_move_lock(&alice(), &hk2, netuid),
            pallet_subtensor::Error::<Test>::AccountRejectsStakingHotkeyGrowth
        );
        assert_eq!(buy_long(alice(), netuid).unwrap().hotkey, hk1);

        // Directly exercise the `return_collateral` fallback path: retire `hk1`, reserve
        // it as a coldkey-swap destination so `return_collateral` falls back to `owner_hk`,
        // and raise the pool price so sellable alpha covers `lifted_tao` without burning
        // locked collateral.
        pallet_subtensor::Owner::<Test>::remove(hk1);
        pallet_subtensor::ColdkeySwapReannouncementDelay::<Test>::put(1_000_000);
        restore_v2_coldkey_swap_announcement(carol(), hk1);
        let alpha = pool_alpha(netuid);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 2));
        assert_ok!(close(alice(), netuid));

        // No dual `Lock` rows: `hk1`'s 100 rao lock was atomically migrated onto `owner_hk`
        // and merged with the returned buy-long lock.
        let rows: Vec<_> = pallet_subtensor::Lock::<Test>::iter_prefix((alice(), netuid)).collect();
        assert_eq!(rows.len(), 1, "coldkey must never hold dual Lock rows");
        assert_eq!(rows[0].0, owner_hk);
        assert_eq!(rows[0].1.locked_mass, AlphaBalance::from(total_locked));
        assert!(!pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            hk1,
            alice()
        )));
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            owner_hk,
            alice()
        )));
        assert_invariants();
    });
}

#[test]
fn close_buy_long_never_debits_free_wallet_tao_and_rejects_insolvent_locked_close() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        // Give Alice abundant free TAO to prove close_buy_long never touches it.
        fund(&alice(), 50_000 * RAO);
        let tao_before = balance(&alice());
        let pos_before = buy_long(alice(), netuid).unwrap();
        let lock_before = BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();

        // 1. Entry-price close (swap-fee shortfall): rejected with CloseInsolvent, free TAO
        //    and position state completely untouched.
        assert_noop!(close(alice(), netuid), Error::<Test>::CloseInsolvent);
        assert_eq!(balance(&alice()), tao_before);
        assert_eq!(buy_long(alice(), netuid).unwrap(), pos_before);
        assert_eq!(
            BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap(),
            lock_before
        );

        // 2. Price drop (principal shortfall) + accrued interest: still rejected with
        //    CloseInsolvent, free TAO completely untouched, and storage rolled back cleanly.
        let alpha = pool_alpha(netuid);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha + alpha / 4));
        run_lending_to(200);
        assert_noop!(close(alice(), netuid), Error::<Test>::CloseInsolvent);
        assert_eq!(balance(&alice()), tao_before);
        assert_invariants();

        // 3. Normal close once sellable alpha covers lifted_tao + accrued interest: succeeds,
        //    leaves free TAO untouched, and returns the full locked collateral still locked.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 3));
        assert_ok!(close(alice(), netuid));
        assert_eq!(balance(&alice()), tao_before);
        let returned =
            pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).unwrap();
        assert_eq!(returned.locked_mass, AlphaBalance::from(LONG_COLLATERAL));
        assert_invariants();
    });
}

#[test]
fn followup_2b_12s_pump_blocked_and_day8_expiry_cannot_launder_perpetual_lock() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        set_long_duration(7_200);
        // Seed ShortSlowPrice at the unpumped pool spot.
        run_lending_to(2);
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));

        // Simulate a 12s pump in block 2 (doubling spot price) and advance to block 3 so
        // BlockStartPools records the pumped pool while ShortSlowPrice lags.
        let tao = pool_tao(netuid);
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(tao * 2));
        run_lending_to(3);
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::CoverageNotMet
        );

        // Restore unpumped pool, open legitimately, and let passive Day-8 expiry run:
        // holder receives zero liquid TAO and all surviving collateral remains locked.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(tao));
        run_lending_to(4);
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let tao_before = balance(&alice());
        run_lending_to(4 + 7_201);
        assert!(buy_long(alice(), netuid).is_none());
        assert_eq!(balance(&alice()), tao_before);
        let lock = pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey()))
            .expect("surviving collateral must remain perpetually locked");
        assert!(lock.locked_mass > AlphaBalance::ZERO);
        assert_invariants();
    });
}

#[test]
fn followup_3_expire_buy_long_is_unblockable_and_never_launders_locked_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        set_long_duration(7_200);
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));

        // Make every return hotkey unusable (retire+reserve source, remove owner hotkey).
        pallet_subtensor::Owner::<Test>::remove(long_hotkey());
        pallet_subtensor::ColdkeySwapReannouncementDelay::<Test>::put(1_000_000);
        restore_v2_coldkey_swap_announcement(carol(), long_hotkey());
        pallet_subtensor::SubnetOwnerHotkey::<Test>::remove(netuid);

        let tao_before = balance(&alice());
        System::reset_events();
        run_lending_to(7_201);

        // Expiry settles atomically without CollateralReturnRefused, retires the position,
        // and never pays liquid TAO for locked collateral.
        assert!(buy_long(alice(), netuid).is_none());
        assert!(BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert!(
            !lending_events()
                .iter()
                .any(|e| matches!(e, Event::CollateralReturnRefused { .. }))
        );
        assert_eq!(balance(&alice()), tao_before);
        assert_eq!((lift_total(netuid), collateral_total(netuid)), (0, 0));
        assert_invariants();
    });
}

#[test]
fn followup_10_take_buy_long_stake_counts_source_miner_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let sibling = U256::from(9_910);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &sibling
        ));
        // `long_hotkey()` has START_STAKE (100_000 RAO); `sibling` has 20_000 RAO locked.
        // Putting 99_500 RAO miner collateral on `long_hotkey()` leaves total - miner_collateral
        // = 20_500 RAO, so taking 1_000 RAO from `long_hotkey()` would leave 19_500 < 20_000
        // locked and must be rejected.
        give_stake(alice(), sibling, netuid, 20_000 * RAO);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &sibling,
            AlphaBalance::from(20_000 * RAO),
        ));
        let source_mc = START_STAKE - 500 * RAO;
        pallet_subtensor::MinerCollateral::<Test>::insert(
            (netuid, long_hotkey(), alice()),
            pallet_subtensor::MinerCollateralState {
                locked: AlphaBalance::from(source_mc),
                drain_ratio: substrate_fixed::types::U64F64::from_num(0),
                min_locked: AlphaBalance::ZERO,
                earned: AlphaBalance::ZERO,
            },
        );
        pallet_subtensor::ColdkeyMinerCollateral::<Test>::insert(
            netuid,
            alice(),
            AlphaBalance::from(source_mc),
        );
        assert_noop!(
            open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::InsufficientStake
        );
        assert_invariants();
    });
}

#[test]
fn close_buy_long_v2_allows_bounded_tao_topup_even_when_sellable_alpha_is_zero() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true,
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        fund(&alice(), 50_000 * RAO);
        let tao_before = balance(&alice());

        // Simulate scheduled interest consuming all levered/bought alpha so
        // `pos.collateral == required_locked` (sellable_alpha == 0), then advance blocks so
        // additional accrued interest is also due at close.
        let mut pos = buy_long(alice(), netuid).unwrap();
        let burned_alpha = pos.collateral.saturating_sub(LONG_COLLATERAL);
        assert!(burned_alpha > 0);
        let _ = Lending::sell_and_burn(netuid, burned_alpha);
        Lending::lower_collateral_total(netuid, burned_alpha);
        pos.collateral = LONG_COLLATERAL;
        BuyLongPositions::<Test>::insert(netuid, alice(), pos);
        run_lending_to(200);

        // 1. Legacy close_buy_long still rejects with CloseInsolvent and never debits free TAO.
        assert_noop!(close(alice(), netuid), Error::<Test>::CloseInsolvent);
        assert_eq!(balance(&alice()), tao_before);

        // 2. close_buy_long_v2 rejects when max_tao_in is below the required top-up.
        assert_noop!(
            Lending::close_buy_long_v2(
                RuntimeOrigin::signed(alice()),
                netuid,
                LIFT.saturating_sub(1),
            ),
            Error::<Test>::CloseInsolvent
        );
        assert_eq!(balance(&alice()), tao_before);

        // 3. close_buy_long_v2 succeeds when max_tao_in covers LIFT (+ any accrued interest),
        //    even with sellable_alpha == 0, and returns the full conviction-locked collateral.
        assert_ok!(Lending::close_buy_long_v2(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT + 1_000 * RAO,
        ));
        assert!(buy_long(alice(), netuid).is_none());
        let spent = tao_before - balance(&alice());
        assert!((LIFT..=LIFT + 1_000 * RAO).contains(&spent));
        let returned =
            pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).unwrap();
        assert_eq!(returned.locked_mass, AlphaBalance::from(LONG_COLLATERAL));
        assert_invariants();
    });
}

#[test]
fn former_owner_hotkey_with_more_than_8_lockers_settles_buy_long_lock_lazily() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let owner_ck = pallet_subtensor::SubnetOwner::<Test>::get(netuid);
        let new_owner_hk = U256::from(9_950);
        let dest_hk = U256::from(9_951);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &owner_ck,
            &new_owner_hk
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &dest_hk
        ));

        // Promote long_hotkey() to subnet owner hotkey at block 10.
        run_lending_to(10);
        assert_ok!(SubtensorModule::set_subnet_owner_hotkey(
            netuid,
            &long_hotkey()
        ));

        // Add 12 lockers (> MAX_EAGER_OWNER_LOCKER_ROLLS = 8) on long_hotkey().
        for i in 0..12u64 {
            let locker = U256::from(90_000 + i);
            give_stake(locker, long_hotkey(), netuid, 10 * RAO);
            assert_ok!(SubtensorModule::do_lock_stake(
                &locker,
                netuid,
                &long_hotkey(),
                AlphaBalance::from(10 * RAO),
            ));
        }
        // Alice locks and opens a buy-long on long_hotkey() (decaying lock).
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));

        // Advance and demote long_hotkey() -> new_owner_hk; with > 8 lockers this takes the
        // lazy LastOwnerHotkeyLostBlock handover path.
        run_lending_to(200);
        assert_ok!(SubtensorModule::set_subnet_owner_hotkey(
            netuid,
            &new_owner_hk
        ));
        assert_eq!(
            pallet_subtensor::LastOwnerHotkeyLostBlock::<Test>::get(netuid, long_hotkey()),
            Some(200u64)
        );

        // Advance further, then move_lock to dest_hk (exercises lending_lock_after_migration
        // with source_owner_lock = None) and verify aggregate invariants hold with zero
        // phantom conviction.
        run_lending_to(400);
        assert_ok!(SubtensorModule::move_lock(
            RuntimeOrigin::signed(alice()),
            dest_hk,
            netuid,
        ));
        assert_invariants();

        // Also test closing into a subnet owner hotkey via move_lock -> new_owner_hk and
        // close_buy_long_v2 (exercises lending_return_stake_for and dest_owner_lock roll).
        fund(&alice(), 50_000 * RAO);
        run_lending_to(405);
        assert_ok!(SubtensorModule::move_lock(
            RuntimeOrigin::signed(alice()),
            new_owner_hk,
            netuid,
        ));
        let (src, lock_on_owner) =
            BuyLongLockedCollateral::<Test>::get(netuid, alice()).expect("buy-long lock exists");
        assert_eq!(src, new_owner_hk);
        assert_eq!(
            lock_on_owner.conviction,
            substrate_fixed::types::U64F64::saturating_from_num(lock_on_owner.locked_mass.to_u64()),
            "moved buy-long lock onto SubnetOwnerHotkey must be rolled to full owner conviction"
        );
        assert_ok!(Lending::close_buy_long_v2(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT + 5_000 * RAO,
        ));
        assert_invariants();
    });
}

#[test]
fn decayed_buy_long_lock_swap_keeps_hotkey_synced_and_fallback_deposits_before_sell() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        set_long_duration(7_200);
        let c2 = U256::from(550);
        let hk1 = U256::from(551);
        let hk2 = U256::from(552);
        fund(&c2, 10 * RAO);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&c2, &hk1));
        give_stake(alice(), hk1, netuid, LONG_COLLATERAL + 10_000);
        give_stake(carol(), hk1, netuid, 10_000);

        // Alice locks 100 rao (decaying) and opens BuyLong on hk1.
        assert_ok!(SubtensorModule::lock_stake(
            RuntimeOrigin::signed(alice()),
            hk1,
            netuid,
            AlphaBalance::from(100),
        ));
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            hk1,
            0,
        ));

        // Roll DecayingHotkeyLock(netuid, hk1) to zero and delete it via Carol.
        step_lending(1);
        assert_ok!(SubtensorModule::lock_stake(
            RuntimeOrigin::signed(carol()),
            hk1,
            netuid,
            AlphaBalance::from(100),
        ));
        step_lending(1);
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(carol()),
            netuid,
            true,
        ));
        assert!(!pallet_subtensor::DecayingHotkeyLock::<Test>::contains_key(
            netuid, hk1
        ));

        // Single-subnet swap must still visit LockingColdkeys and move BuyLongPositions.hotkey to hk2.
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(c2),
            hk1,
            hk2,
            Some(netuid),
            false,
        ));
        assert_eq!(buy_long(alice(), netuid).unwrap().hotkey, hk2);
        assert!(pallet_subtensor::StakingHotkeys::<Test>::get(alice()).contains(&hk2));

        // Even if return_collateral is forced to fail at expiry (e.g. RejectStakingHotkeyGrowth +
        // hotkey removed from StakingHotkeys), fallback sell must run AFTER lending_deposit_alpha
        // so the payout matches the post-deposit pool and preserves pool invariant k.
        let pos_exp = buy_long(alice(), netuid).unwrap();
        let expiry = Lending::long_expires_at(pos_exp.opened_at);
        run_lending_to(expiry - 1);
        let pre_tao = pool_tao(netuid);
        let pre_alpha = pool_alpha(netuid);
        let lifted = buy_long(alice(), netuid).unwrap().lifted_alpha;
        let k_before_expiry = u128::from(pre_tao) * u128::from(pre_alpha);
        assert_ok!(SubtensorModule::set_reject_staking_hotkey_growth(
            RuntimeOrigin::signed(alice()),
            true,
        ));
        pallet_subtensor::StakingHotkeys::<Test>::mutate(alice(), |hks| {
            hks.retain(|h| *h != hk2 && *h != long_hotkey());
        });
        let tao_before = balance(&alice());
        System::reset_events();
        run_lending_to(expiry);
        assert!(buy_long(alice(), netuid).is_none());
        let alpha_kept = lending_events()
            .into_iter()
            .find_map(|e| match e {
                Event::BuyLongExpired { alpha_kept, .. } => Some(alpha_kept),
                _ => None,
            })
            .expect("BuyLongExpired");
        let received = balance(&alice()).saturating_sub(tao_before);
        let sold = pool_alpha(netuid).saturating_sub(pre_alpha + lifted + alpha_kept);
        let post_deposit_bound = (u128::from(pre_tao) * u128::from(sold)
            / u128::from(pre_alpha + lifted + alpha_kept + sold))
            as u64;
        let k_after = u128::from(pool_tao(netuid)) * u128::from(pool_alpha(netuid));
        assert!(sold > 0 && received > 0 && received <= post_deposit_bound);
        assert!(k_after >= k_before_expiry);
        assert_invariants();
    });
}
