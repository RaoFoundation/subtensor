//! Shorts whose collateral is the holder's own root stake (`open_short_with_root_stake`):
//! the stake stays staked and earns, only `C` of it is locked, and every path that ends or
//! charges the short draws from it.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok, weights::Weight};
use pallet_subtensor::{
    BasketShares, Error as SubtensorError, FirstEmissionBlockNumber, LendingInterface,
    NetworkRegistrationAllowed, PendingBasketDeposits, RootClaimableThreshold, SubnetAlphaOut,
    SubnetFastMovingPrice, SubtokenEnabled, Uids,
};
use sp_core::U256;
use substrate_fixed::types::I96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    Error, Event, HolderPositions, LendingParamsStore, RootStakeLockedTotal, ShortRootCollateral,
    positions::CloseBy,
};

/// What Alice stakes on root before she opens.
const ROOT_STAKE: u64 = 1_000 * RAO;

fn root_hotkey() -> U256 {
    U256::from(9_001)
}

fn new_root_hotkey() -> U256 {
    U256::from(9_002)
}

fn fresh() -> U256 {
    U256::from(77_001)
}

/// Alice's root stake on `hotkey`, in rao.
fn root_stake(who: U256, hotkey: U256) -> u64 {
    stake_on(who, hotkey, NetUid::ROOT)
}

/// Ensures the root subnet exists so stake and draws can settle 1:1 into its account.
fn ensure_root_network() {
    if SubtensorModule::if_subnet_exist(NetUid::ROOT) {
        return;
    }
    SubtensorModule::init_new_network(NetUid::ROOT, 10);
    NetworkRegistrationAllowed::<Test>::insert(NetUid::ROOT, true);
    FirstEmissionBlockNumber::<Test>::insert(NetUid::ROOT, 0);
    SubtokenEnabled::<Test>::insert(NetUid::ROOT, true);
}

/// Alice owns the root hotkey and stakes `ROOT_STAKE` of free TAO on it on root.
fn stake_on_root(who: U256) {
    ensure_root_network();
    assert_ok!(SubtensorModule::create_account_if_non_existent(
        &who,
        &root_hotkey()
    ));
    if balance(&who) < ROOT_STAKE + EXISTENTIAL_DEPOSIT {
        fund(&who, ROOT_STAKE + EXISTENTIAL_DEPOSIT);
    }
    assert_ok!(SubtensorModule::add_stake(
        RuntimeOrigin::signed(who),
        root_hotkey(),
        NetUid::ROOT,
        TaoBalance::from(ROOT_STAKE),
    ));
    assert_eq!(root_stake(who, root_hotkey()), ROOT_STAKE);
}

fn open_with_root(who: U256, netuid: NetUid, collateral: u64) -> sp_runtime::DispatchResult {
    ensure_block_began(netuid);
    Lending::open_short_with_root_stake(
        RuntimeOrigin::signed(who),
        netuid,
        Q,
        collateral,
        0,
        root_hotkey(),
    )
    .map(|_| ())
    .map_err(|e| e.error)
}

/// A lending subnet on which Alice holds the standard short with `COLLATERAL` of her root
/// stake locked.
fn root_short() -> NetUid {
    let netuid = lending_subnet();
    uncap(netuid);
    stake_on_root(alice());
    assert_ok!(open_with_root(alice(), netuid, COLLATERAL));
    netuid
}

fn locked(who: U256, netuid: NetUid) -> u64 {
    ShortRootCollateral::<Test>::get(netuid, who).map_or(0, |lock| lock.locked)
}

fn unstake(who: U256, hotkey: U256, alpha: u64) -> sp_runtime::DispatchResult {
    SubtensorModule::remove_stake(
        RuntimeOrigin::signed(who),
        hotkey,
        NetUid::ROOT,
        AlphaBalance::from(alpha),
    )
    .map(|_| ())
    .map_err(|e| e.error)
}

#[test]
fn an_open_locks_root_stake_in_place_and_custody_holds_only_the_proceeds() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        stake_on_root(alice());
        let free = balance(&alice());
        System::reset_events();
        assert_ok!(open_with_root(alice(), netuid, COLLATERAL));

        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, COLLATERAL);
        let lock = ShortRootCollateral::<Test>::get(netuid, alice()).unwrap();
        assert_eq!(lock.hotkey, root_hotkey());
        assert_eq!(lock.locked, COLLATERAL);
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()),
            COLLATERAL
        );
        // The stake stays staked; the free balance pays nothing.
        assert_eq!(root_stake(alice(), root_hotkey()), ROOT_STAKE);
        assert_eq!(balance(&alice()), free);
        assert_eq!(
            balance(&custody(alice(), netuid)),
            pos.proceeds + pos.lifted_tao
        );
        assert!(
            lending_events().contains(&Event::ShortRootCollateralLocked {
                who: alice(),
                netuid,
                hotkey: root_hotkey(),
                locked: COLLATERAL,
            })
        );
        assert_invariants();

        // The free-TAO open is unchanged: no lock, and custody holds `C + P + L`.
        open_standard(bob(), netuid);
        let bobs = position(bob(), netuid).unwrap();
        assert!(!ShortRootCollateral::<Test>::contains_key(netuid, bob()));
        assert_eq!(balance(&custody(bob(), netuid)), bobs.custody_books());
        assert_invariants();
    });
}

#[test]
fn an_open_needs_free_root_stake_that_covers_the_collateral() {
    new_test_ext().execute_with(|| {
        let first = lending_subnet();
        let second = another_subnet(1);
        uncap(first);
        stake_on_root(alice());
        assert_noop!(
            open_with_root(alice(), first, 0),
            Error::<Test>::InvalidAmount
        );
        assert_noop!(
            open_with_root(alice(), first, ROOT_STAKE + 1),
            SubtensorError::<Test>::StakeUnavailable
        );
        assert_ok!(open_with_root(alice(), first, COLLATERAL));
        // The second short on the same hotkey only sees the stake the first left free.
        assert_noop!(
            open_with_root(alice(), second, ROOT_STAKE - COLLATERAL + 1),
            SubtensorError::<Test>::StakeUnavailable
        );
        assert_ok!(open_with_root(alice(), second, ROOT_STAKE - COLLATERAL));
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()),
            ROOT_STAKE
        );
        assert_invariants();
    });
}

#[test]
fn dividends_above_the_lock_stay_free() {
    new_test_ext().execute_with(|| {
        let _netuid = root_short();
        // Root dividends credited to the hotkey's stakers.
        let dividends = 50 * RAO;
        SubtensorModule::increase_stake_for_hotkey_on_subnet(
            &root_hotkey(),
            NetUid::ROOT,
            AlphaBalance::from(dividends),
        );
        let staked = root_stake(alice(), root_hotkey());
        assert!(staked >= ROOT_STAKE + dividends - 1);
        let free = staked - COLLATERAL;
        assert_noop!(
            unstake(alice(), root_hotkey(), free + 1),
            SubtensorError::<Test>::StakeUnavailable
        );
        assert_ok!(unstake(alice(), root_hotkey(), free));
        assert_eq!(root_stake(alice(), root_hotkey()), COLLATERAL);
        assert_invariants();
    });
}

#[test]
fn the_locked_part_cannot_be_unstaked_moved_transferred_or_swapped() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &new_root_hotkey()
        ));
        let over = ROOT_STAKE - COLLATERAL + RAO;
        assert_noop!(
            unstake(alice(), root_hotkey(), over),
            SubtensorError::<Test>::StakeUnavailable
        );
        assert_eq!(
            SubtensorModule::move_stake(
                RuntimeOrigin::signed(alice()),
                root_hotkey(),
                new_root_hotkey(),
                NetUid::ROOT,
                NetUid::ROOT,
                AlphaBalance::from(over),
            )
            .unwrap_err()
            .error,
            SubtensorError::<Test>::StakeUnavailable.into()
        );
        assert_eq!(
            SubtensorModule::transfer_stake(
                RuntimeOrigin::signed(alice()),
                bob(),
                root_hotkey(),
                NetUid::ROOT,
                NetUid::ROOT,
                AlphaBalance::from(over),
            )
            .unwrap_err()
            .error,
            SubtensorError::<Test>::StakeUnavailable.into()
        );
        assert_eq!(
            SubtensorModule::swap_stake(
                RuntimeOrigin::signed(alice()),
                root_hotkey(),
                NetUid::ROOT,
                netuid,
                AlphaBalance::from(over),
            )
            .unwrap_err()
            .error,
            SubtensorError::<Test>::StakeUnavailable.into()
        );
        assert_eq!(
            SubtensorModule::available_to_unstake(&alice(), NetUid::ROOT),
            AlphaBalance::from(ROOT_STAKE - COLLATERAL)
        );
        assert_invariants();
    });
}

#[test]
fn interest_is_drawn_from_the_locked_stake_and_burned() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        let custody_before = balance(&custody(alice(), netuid));
        let issuance = tao_issuance();
        run_lending_to(short_charge_block(alice(), netuid));

        let pos = position(alice(), netuid).unwrap();
        let drawn = COLLATERAL - locked(alice(), netuid);
        assert!(drawn > 0, "a charge drew interest");
        assert_eq!(pos.collateral, locked(alice(), netuid));
        assert_eq!(root_stake(alice(), root_hotkey()), ROOT_STAKE - drawn);
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()),
            COLLATERAL - drawn
        );
        assert_eq!(tao_issuance(), issuance - drawn);
        assert_eq!(balance(&custody(alice(), netuid)), custody_before);
        assert!(lending_events().iter().any(|event| matches!(
            event,
            Event::InterestCharged { tao, .. } if *tao == drawn
        )));
        assert_invariants();
    });
}

#[test]
fn stake_below_the_lock_is_collateral_exhaustion() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        thin_cover();
        // The stake under the lock falls by a path the guards do not see.
        SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(
            &root_hotkey(),
            &alice(),
            NetUid::ROOT,
            AlphaBalance::from(ROOT_STAKE),
        );
        run_lending_to(short_charge_block(alice(), netuid));
        // Nothing backs the lock: the charge leaves no collateral and defaults the short.
        assert!(position(alice(), netuid).is_none());
        assert!(!ShortRootCollateral::<Test>::contains_key(netuid, alice()));
        assert_eq!(RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()), 0);
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::ShortDefaulted { .. }))
        );
        assert_invariants();
    });
}

#[test]
fn a_close_draws_only_what_the_buy_back_needs_and_releases_the_rest() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        step_lending(10);
        let pos = position(alice(), netuid).unwrap();
        let lock = locked(alice(), netuid);
        let free = balance(&alice());
        let stake = root_stake(alice(), root_hotkey());
        System::reset_events();
        let closed = Lending::do_close_short(&alice(), netuid, u64::MAX, CloseBy::Holder).unwrap();

        assert!(position(alice(), netuid).is_none());
        assert!(!ShortRootCollateral::<Test>::contains_key(netuid, alice()));
        assert_eq!(RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()), 0);
        // The buy-back takes the proceeds first; only the rest comes off the stake.
        let interest = closed.interest;
        let drawn = closed.cost.saturating_sub(pos.proceeds);
        assert_eq!(closed.refund, pos.proceeds.saturating_sub(closed.cost));
        assert_eq!(root_stake(alice(), root_hotkey()), stake - interest - drawn);
        assert_eq!(balance(&alice()), free + closed.refund);
        assert!(
            lending_events().contains(&Event::ShortRootCollateralReleased {
                who: alice(),
                netuid,
                hotkey: root_hotkey(),
                released: lock - interest - drawn,
            })
        );
        // All of the stake is free again.
        assert_ok!(unstake(
            alice(),
            root_hotkey(),
            root_stake(alice(), root_hotkey())
        ));
        assert_invariants();
    });
}

/// A root-stake draw flushes pending basket deposits on the hotkey first (best effort),
/// so share minting sees the pre-draw stake; the drawn amount is then taken from that stake.
#[test]
fn draw_flushes_pending_basket_deposits_then_draws_stake() {
    new_test_ext().execute_with(|| {
        ensure_root_network();
        stake_on_root(alice());
        // Flush needs a root UID so the credit is kept, not recycled as a straggler.
        Uids::<Test>::insert(NetUid::ROOT, root_hotkey(), 0u16);
        RootClaimableThreshold::<Test>::insert(NetUid::ROOT, I96F32::from_num(0));

        let origin = another_subnet(7);
        // Production seeds the fast EMA from spot on first block; setup_pool only sets
        // SubnetMovingPrice. Without FastMovingPrice, deposit admission fails closed
        // (SlippageTooHigh) and the credit is requeued — best-effort flush looks like a no-op.
        SubnetFastMovingPrice::<Test>::insert(origin, spot(origin));
        let credit = 1_000_000u64;
        SubnetAlphaOut::<Test>::mutate(origin, |alpha| {
            *alpha = alpha.saturating_add(credit.into());
        });
        SubtensorModule::enqueue_basket_deposit(&root_hotkey(), origin, credit.into());
        assert!(PendingBasketDeposits::<Test>::contains_key(
            root_hotkey(),
            origin
        ));
        let shares_before = BasketShares::<Test>::get(root_hotkey());
        let stake_before = root_stake(alice(), root_hotkey());
        let draw = 100 * RAO;

        let (drawn, flush_weight) = SubtensorModule::lending_draw_root_stake_for_burn(
            &alice(),
            &root_hotkey(),
            AlphaBalance::from(draw),
        );

        assert_eq!(drawn.to_u64(), draw);
        assert_eq!(root_stake(alice(), root_hotkey()), stake_before - draw);
        assert!(
            !PendingBasketDeposits::<Test>::contains_key(root_hotkey(), origin),
            "draw must flush pending basket deposits before reading stake"
        );
        assert!(
            BasketShares::<Test>::get(root_hotkey()) > shares_before,
            "flushed credit must mint basket shares against pre-draw stake"
        );
        assert!(
            flush_weight.ref_time() > 0,
            "flush work must be reported for on_initialize accounting"
        );
    });
}

#[test]
fn a_force_settle_draws_all_the_locked_stake() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        step_lending(10);
        let pos = position(alice(), netuid).unwrap();
        let free = balance(&alice());
        let stake = root_stake(alice(), root_hotkey());
        let lending = LendingParamsStore::<Test>::get();
        Lending::force_settle_short(netuid, &alice(), pos, System::block_number(), &lending);

        assert!(position(alice(), netuid).is_none());
        assert!(!ShortRootCollateral::<Test>::contains_key(netuid, alice()));
        assert_eq!(RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()), 0);
        // The whole lock left the stake (interest burned, the rest bought back); the free
        // stake above it and the free balance are untouched.
        assert_eq!(root_stake(alice(), root_hotkey()), stake - pos.collateral);
        assert_eq!(balance(&alice()), free);
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::ShortDefaulted { .. }))
        );
        assert_invariants();
    });
}

#[test]
fn a_dissolution_moves_the_locked_stake_its_payment_needs() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        let pos = position(alice(), netuid).unwrap();
        let stake = root_stake(alice(), root_hotkey());
        let free = balance(&alice());
        // The settlement price is high: the debt is more than custody holds.
        let price = Lending::spot_price(netuid) * crate::math::Price::from_num(3);
        crate::ShortSettlePrice::<Test>::insert(netuid, price);
        flag(netuid);
        System::reset_events();
        settle_now(netuid);

        assert!(position(alice(), netuid).is_none());
        assert!(!ShortRootCollateral::<Test>::contains_key(netuid, alice()));
        assert_eq!(RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()), 0);
        let (paid, refund) = lending_events()
            .into_iter()
            .find_map(|event| match event {
                Event::ShortSettledOnDissolution { paid, refund, .. } => Some((paid, refund)),
                _ => None,
            })
            .unwrap();
        let drawn = stake - root_stake(alice(), root_hotkey());
        assert!(drawn > 0 && drawn <= pos.collateral);
        assert_eq!(paid + refund, pos.proceeds + pos.lifted_tao + drawn);
        assert_eq!(refund, 0);
        assert_eq!(balance(&alice()), free);
    });
}

#[test]
fn a_coldkey_swap_moves_the_lock_with_the_short() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &fresh()));

        let lock = ShortRootCollateral::<Test>::get(netuid, fresh()).unwrap();
        assert_eq!(lock.locked, COLLATERAL);
        assert_eq!(lock.hotkey, root_hotkey());
        assert!(!ShortRootCollateral::<Test>::contains_key(netuid, alice()));
        assert_eq!(RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()), 0);
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(fresh(), root_hotkey()),
            COLLATERAL
        );
        assert_eq!(root_stake(fresh(), root_hotkey()), ROOT_STAKE);
        assert_noop!(
            unstake(fresh(), root_hotkey(), ROOT_STAKE - COLLATERAL + 1),
            SubtensorError::<Test>::StakeUnavailable
        );
        assert_invariants();
    });
}

#[test]
fn a_hotkey_swap_that_moves_the_stake_moves_the_lock() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &new_root_hotkey()
        ));
        assert_ok!(SubtensorModule::perform_hotkey_swap_on_all_subnets(
            &root_hotkey(),
            &new_root_hotkey(),
            &alice(),
            &mut Weight::zero(),
            false,
        ));

        let lock = ShortRootCollateral::<Test>::get(netuid, alice()).unwrap();
        assert_eq!(lock.hotkey, new_root_hotkey());
        assert_eq!(lock.locked, COLLATERAL);
        assert_eq!(RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()), 0);
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), new_root_hotkey()),
            COLLATERAL
        );
        assert_eq!(root_stake(alice(), new_root_hotkey()), ROOT_STAKE);
        assert_noop!(
            unstake(alice(), new_root_hotkey(), ROOT_STAKE - COLLATERAL + 1),
            SubtensorError::<Test>::StakeUnavailable
        );
        // Interest draws from the stake on the new hotkey.
        run_lending_to(short_charge_block(alice(), netuid));
        let drawn = COLLATERAL - locked(alice(), netuid);
        assert!(drawn > 0);
        assert_eq!(root_stake(alice(), new_root_hotkey()), ROOT_STAKE - drawn);
        assert_invariants();
    });
}

fn assert_root_collateral_on(netuid: NetUid, hotkey: U256) {
    assert_eq!(
        RootStakeLockedTotal::<Test>::get(alice(), hotkey),
        COLLATERAL
    );
    let lock = ShortRootCollateral::<Test>::get(netuid, alice()).unwrap();
    assert_eq!(lock.hotkey, hotkey);
    assert_eq!(lock.locked, COLLATERAL);
}

// A lock move and a non-root swap leave the root stake under every short in place.
#[test]
fn moving_a_nonroot_conviction_lock_does_not_move_root_short_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        give_stake(alice(), long_hotkey(), netuid, START_STAKE);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(10 * RAO),
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alice(),
            &new_root_hotkey()
        ));
        assert_root_collateral_on(netuid, root_hotkey());

        assert_ok!(SubtensorModule::move_lock(
            RuntimeOrigin::signed(alice()),
            new_root_hotkey(),
            netuid,
        ));

        assert_root_collateral_on(netuid, root_hotkey());
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), new_root_hotkey()),
            0
        );
        assert_invariants();
    });
}

// A single-subnet non-root hotkey swap moves no root stake or short collateral.
#[test]
fn nonroot_single_subnet_hotkey_swap_does_not_move_root_short_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        give_stake(alice(), long_hotkey(), netuid, START_STAKE);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(10 * RAO),
        ));
        fund(&alice(), 1_000_000_000_000);
        pallet_subtensor::Owner::<Test>::insert(long_hotkey(), alice());
        pallet_subtensor::Owner::<Test>::insert(new_root_hotkey(), alice());
        assert_root_collateral_on(netuid, root_hotkey());

        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(alice()),
            long_hotkey(),
            new_root_hotkey(),
            Some(netuid),
            false,
        ));

        assert_root_collateral_on(netuid, root_hotkey());
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), new_root_hotkey()),
            0
        );
        assert_invariants();
    });
}

// Root hotkey swaps must re-key the root stake lock even without a root
// conviction lock, and its weight must cover the actual number of shorts.
#[test]
fn root_hotkey_swap_moves_and_prices_each_short_without_a_root_conviction_lock() {
    new_test_ext().execute_with(|| {
        let netuid = root_short();
        assert!(
            pallet_subtensor::Lock::<Test>::iter_prefix((alice(), NetUid::ROOT))
                .next()
                .is_none()
        );
        let one_short =
            <Lending as LendingInterface<U256>>::root_hotkey_swap_weight(&alice(), &root_hotkey());
        let second = another_subnet(90);
        assert_ok!(open_with_root(alice(), second, COLLATERAL));
        assert!(root_stake(alice(), root_hotkey()) > COLLATERAL);
        let two_shorts =
            <Lending as LendingInterface<U256>>::root_hotkey_swap_weight(&alice(), &root_hotkey());
        assert!(two_shorts.ref_time() > one_short.ref_time());
        assert!(two_shorts.proof_size() > one_short.proof_size());

        // An unrelated hotkey with RootStakeLockedTotal == 0 must short-circuit to 1 read.
        let zero_locked = <Lending as LendingInterface<U256>>::root_hotkey_swap_weight(
            &alice(),
            &new_root_hotkey(),
        );
        let db = <Test as frame_system::Config>::DbWeight::get();
        assert_eq!(zero_locked.ref_time(), db.reads(1).ref_time());
        assert!(zero_locked.ref_time() < one_short.ref_time());

        let declared = SubtensorModule::swap_hotkey_v2_dispatch_weight(
            &root_hotkey(),
            &Some(NetUid::ROOT),
            false,
        );
        assert!(declared.all_gte(two_shorts));
        let mut actual = Weight::zero();
        assert_ok!(SubtensorModule::perform_hotkey_swap_on_all_subnets(
            &root_hotkey(),
            &new_root_hotkey(),
            &alice(),
            &mut actual,
            false,
        ));
        assert!(actual.all_gte(two_shorts));
        for position_netuid in [netuid, second] {
            let lock = ShortRootCollateral::<Test>::get(position_netuid, alice()).unwrap();
            assert_eq!(lock.hotkey, new_root_hotkey());
        }
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), new_root_hotkey()),
            2 * COLLATERAL
        );
        assert_eq!(RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()), 0);
        assert_invariants();
    });
}

#[test]
fn root_collateral_weight_covers_wallet_shorts_and_empty_wallets() {
    new_test_ext().execute_with(|| {
        let db = <Test as frame_system::Config>::DbWeight::get();
        let empty =
            <Lending as LendingInterface<U256>>::root_hotkey_swap_weight(&alice(), &root_hotkey());
        assert_eq!(empty.ref_time(), db.reads(1).ref_time());
        assert!(empty.proof_size() > 0);
        let first = root_short();
        let one =
            <Lending as LendingInterface<U256>>::root_hotkey_swap_weight(&alice(), &root_hotkey());
        assert!(one.ref_time() > empty.ref_time());
        let second = another_subnet(91);
        assert_ok!(open_with_root(alice(), second, COLLATERAL));
        let two =
            <Lending as LendingInterface<U256>>::root_hotkey_swap_weight(&alice(), &root_hotkey());
        assert!(two.ref_time() >= one.ref_time() + db.reads_writes(1, 1).ref_time());
        assert!(two.proof_size() > one.proof_size());
        assert_eq!(HolderPositions::<Test>::get(alice()).len(), 2);
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()),
            2 * COLLATERAL
        );
        assert!(first != second);
    });
}

#[test]
fn swap_hotkey_weight_is_storage_free_and_post_dispatch_short_circuits_when_root_locked_zero() {
    new_test_ext().execute_with(|| {
        let declared_before = SubtensorModule::swap_hotkey_v2_dispatch_weight(
            &root_hotkey(),
            &Some(NetUid::ROOT),
            false,
        );
        // Open two root-collateral shorts on root_hotkey().
        let _first = root_short();
        let second = another_subnet(92);
        assert_ok!(open_with_root(alice(), second, COLLATERAL));

        // Pre-dispatch declared weight must NOT depend on storage scans.
        let declared_after = SubtensorModule::swap_hotkey_v2_dispatch_weight(
            &root_hotkey(),
            &Some(NetUid::ROOT),
            false,
        );
        assert_eq!(declared_before, declared_after);

        // Post-dispatch weight with RootStakeLockedTotal > 0 exceeds weight with == 0.
        let mut actual_with_lock = Weight::zero();
        assert_ok!(SubtensorModule::perform_hotkey_swap_on_all_subnets(
            &root_hotkey(),
            &new_root_hotkey(),
            &alice(),
            &mut actual_with_lock,
            false,
        ));
        // Now close both shorts so RootStakeLockedTotal(alice, new_root_hotkey) == 0,
        // then swap new_root_hotkey -> another fresh hotkey and compare weight.
        let third_hotkey = U256::from(77_001);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            NetUid::from(1),
            u64::MAX,
        ));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            second,
            u64::MAX,
        ));
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), new_root_hotkey()),
            0
        );
        let mut actual_without_lock = Weight::zero();
        assert_ok!(SubtensorModule::perform_hotkey_swap_on_all_subnets(
            &new_root_hotkey(),
            &third_hotkey,
            &alice(),
            &mut actual_without_lock,
            false,
        ));
        assert!(
            actual_with_lock.ref_time() > actual_without_lock.ref_time(),
            "swap with locked root shorts ({actual_with_lock:?}) must charge more than without ({actual_without_lock:?})"
        );
        assert_invariants();
    });
}

#[test]
fn o1_maps_stay_consistent_across_open_swap_rekey_and_close() {
    new_test_ext().execute_with(|| {
        use crate::{ColdkeyRootStakeLockedTotal, HolderHotkeyUseCount};

        assert_eq!(ColdkeyRootStakeLockedTotal::<Test>::get(alice()), 0);
        assert_eq!(HolderHotkeyUseCount::<Test>::get(alice(), root_hotkey()), 0);
        assert!(!<Lending as LendingInterface<U256>>::uses_staking_hotkey(
            &alice(),
            &root_hotkey()
        ));
        assert_eq!(
            <Lending as LendingInterface<U256>>::total_root_stake_locked(&alice()),
            0
        );

        let first = root_short();
        let second = another_subnet(93);
        assert_ok!(open_with_root(alice(), second, COLLATERAL));

        assert_eq!(
            ColdkeyRootStakeLockedTotal::<Test>::get(alice()),
            2 * COLLATERAL
        );
        assert_eq!(
            <Lending as LendingInterface<U256>>::total_root_stake_locked(&alice()),
            2 * COLLATERAL
        );
        assert_eq!(HolderHotkeyUseCount::<Test>::get(alice(), root_hotkey()), 2);
        assert!(<Lending as LendingInterface<U256>>::uses_staking_hotkey(
            &alice(),
            &root_hotkey()
        ));
        assert_invariants();

        // Root hotkey swap moves HolderHotkeyUseCount to new_root_hotkey while keeping
        // ColdkeyRootStakeLockedTotal unchanged.
        let mut w = Weight::zero();
        assert_ok!(SubtensorModule::perform_hotkey_swap_on_all_subnets(
            &root_hotkey(),
            &new_root_hotkey(),
            &alice(),
            &mut w,
            false,
        ));
        assert_eq!(HolderHotkeyUseCount::<Test>::get(alice(), root_hotkey()), 0);
        assert_eq!(
            HolderHotkeyUseCount::<Test>::get(alice(), new_root_hotkey()),
            2
        );
        assert_eq!(
            ColdkeyRootStakeLockedTotal::<Test>::get(alice()),
            2 * COLLATERAL
        );

        // Coldkey swap moves both maps (and root stake) from alice() to fresh().
        fund(&alice(), 10 * RAO);
        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &fresh()));
        assert_eq!(ColdkeyRootStakeLockedTotal::<Test>::get(alice()), 0);
        assert_eq!(
            ColdkeyRootStakeLockedTotal::<Test>::get(fresh()),
            2 * COLLATERAL
        );
        assert_eq!(
            HolderHotkeyUseCount::<Test>::get(alice(), new_root_hotkey()),
            0
        );
        assert_eq!(
            HolderHotkeyUseCount::<Test>::get(fresh(), new_root_hotkey()),
            2
        );

        // Closing both shorts zeroes and removes both map entries.
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(fresh()),
            first,
            u64::MAX
        ));
        assert_eq!(
            ColdkeyRootStakeLockedTotal::<Test>::get(fresh()),
            COLLATERAL
        );
        assert_eq!(
            HolderHotkeyUseCount::<Test>::get(fresh(), new_root_hotkey()),
            1
        );
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(fresh()),
            second,
            u64::MAX
        ));
        assert_eq!(ColdkeyRootStakeLockedTotal::<Test>::get(fresh()), 0);
        assert_eq!(
            HolderHotkeyUseCount::<Test>::get(fresh(), new_root_hotkey()),
            0
        );
        assert!(!<Lending as LendingInterface<U256>>::uses_staking_hotkey(
            &fresh(),
            &new_root_hotkey()
        ));
        assert_invariants();
    });
}

#[test]
fn open_short_with_root_stake_declares_walk_bound_and_refunds_to_actual() {
    new_test_ext().execute_with(|| {
        use frame_support::dispatch::GetDispatchInfo;

        let netuid = another_subnet(94);
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        stake_on_root(alice());
        ensure_block_began(netuid);

        let call = crate::Call::<Test>::open_short_with_root_stake {
            netuid,
            q: Q,
            collateral: COLLATERAL,
            min_tao_out: 0,
            hotkey: root_hotkey(),
        };
        let declared = call.get_dispatch_info().call_weight;
        assert!(
            declared.all_gte(SubtensorModule::staking_hotkeys_walk_bound()),
            "declared weight {declared:?} must include staking_hotkeys_walk_bound"
        );

        let post = Lending::open_short_with_root_stake(
            RuntimeOrigin::signed(alice()),
            netuid,
            Q,
            COLLATERAL,
            0,
            root_hotkey(),
        )
        .expect("open_short_with_root_stake succeeds");
        let actual = post.actual_weight.expect("post-dispatch weight returned");
        assert!(
            actual.ref_time() < declared.ref_time(),
            "actual weight {actual:?} must refund unused walk bound from {declared:?}"
        );
        assert_invariants();
    });
}

#[test]
fn admission_caps_bound_per_block_and_global_opens_and_oversized_validator_flush_skips() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        ensure_block_began(netuid);
        let now = System::block_number();

        // Per-block cap: once OpensInBlock hits MAX_OPENS_PER_BLOCK, further opens in the
        // same block are rejected with TooManyPositions, and next block resets.
        crate::OpensInBlock::<Test>::put((now, crate::MAX_OPENS_PER_BLOCK));
        assert_noop!(
            Lending::open_short(RuntimeOrigin::signed(alice()), netuid, Q, COLLATERAL, 0),
            Error::<Test>::TooManyPositions
        );
        // Next block resets the per-block open counter.
        step_lending(1);
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            Q,
            COLLATERAL,
            0
        ));

        // Global 2,048 cap is removed: high TotalPositions must NOT block new opens.
        let saved_total = crate::TotalPositions::<Test>::get();
        crate::TotalPositions::<Test>::put(2_048);
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            Q,
            COLLATERAL,
            0
        ));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(bob()),
            netuid,
            u64::MAX
        ));
        crate::TotalPositions::<Test>::put(saved_total);

        // Oversized validator basket (> 4 pending deposits) skips synchronous flush in
        // `lending_draw_root_stake` while still drawing the root stake cleanly.
        ensure_root_network();
        stake_on_root(bob());
        for i in 0..6u16 {
            PendingBasketDeposits::<Test>::insert(
                root_hotkey(),
                NetUid::from(100 + i),
                AlphaBalance::from(1_000_000),
            );
        }
        let stake_before = root_stake(bob(), root_hotkey());
        let (drawn, flush_weight) = SubtensorModule::lending_draw_root_stake_for_burn(
            &bob(),
            &root_hotkey(),
            AlphaBalance::from(10 * RAO),
        );
        assert_eq!(drawn.to_u64(), 10 * RAO);
        assert_eq!(root_stake(bob(), root_hotkey()), stake_before - 10 * RAO);
        // Skipped flush only charges the bounded lookahead reads, not a full basket flush.
        assert!(
            flush_weight.ref_time() < SubtensorModule::basket_flush_weight_bound().ref_time(),
            "oversized basket must not run full synchronous flush in hook draw"
        );
        assert!(PendingBasketDeposits::<Test>::contains_key(
            root_hotkey(),
            NetUid::from(100)
        ));
        assert_invariants();
    });
}

#[test]
fn migration_v9_backfills_hotkey_and_root_indexes_from_v8_idempotently() {
    new_test_ext().execute_with(|| {
        use crate::{ColdkeyRootStakeLockedTotal, HolderHotkeyUseCount};
        use frame_support::traits::{Hooks, StorageVersion};

        let sn1 = another_subnet(95);
        let sn2 = another_subnet(96);
        let sn3 = another_subnet(97);
        uncap(sn1);
        uncap(sn2);
        uncap(sn3);
        uncap_longs();
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));

        // 1) Two root-collateral shorts for Alice on sn1 & sn2 using `root_hotkey()`.
        stake_on_root(alice());
        let second_collateral = COLLATERAL + 50 * RAO;
        assert_ok!(open_with_root(alice(), sn1, COLLATERAL));
        assert_ok!(open_with_root(alice(), sn2, second_collateral));

        // 2) Regular TAO-collateral short for Bob on sn3 (must not appear in hotkey/root maps).
        fund(&bob(), START_BALANCE);
        open_standard(bob(), sn3);

        // 3) Live long for Alice on sn1 using `long_hotkey()`.
        give_stake(alice(), long_hotkey(), sn1, START_STAKE);
        open_standard_long(alice(), sn1);

        // 4) Live buy-long for Alice on sn2 and for Bob on sn1 using `long_hotkey()`.
        give_stake(alice(), long_hotkey(), sn2, START_STAKE);
        assert_ok!(open_buy_long(alice(), sn2, LIFT, LONG_COLLATERAL));
        give_stake(bob(), long_hotkey(), sn1, START_STAKE);
        assert_ok!(open_buy_long(bob(), sn1, LIFT, LONG_COLLATERAL));

        // Sanity: live state is valid before simulating pre-upgrade v8 storage.
        assert_invariants();

        // Simulate pre-upgrade mainnet state at storage VERSION 8: the three O(1) index
        // maps are empty (and test stale-entry cleanup with bogus rows).
        let _ = RootStakeLockedTotal::<Test>::clear(u32::MAX, None);
        let _ = ColdkeyRootStakeLockedTotal::<Test>::clear(u32::MAX, None);
        let _ = HolderHotkeyUseCount::<Test>::clear(u32::MAX, None);
        RootStakeLockedTotal::<Test>::insert(dave(), fresh(), 123);
        ColdkeyRootStakeLockedTotal::<Test>::insert(dave(), 123);
        HolderHotkeyUseCount::<Test>::insert(dave(), fresh(), 7);
        StorageVersion::new(8).put::<Lending>();

        // Before migration, do_try_state must fail on missing index entries.
        assert!(Lending::do_try_state().is_err());

        // First migration run (v8 -> v9): rebuilds maps and clears stale entries.
        #[cfg(feature = "try-runtime")]
        let before = crate::migrations::before::<Test>();
        let w_v8_to_v9 = Lending::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(crate::migrations::ensure_initialized::<Test>(before));

        let expected_locked = COLLATERAL + second_collateral;
        assert_eq!(
            StorageVersion::get::<Lending>(),
            StorageVersion::new(crate::migrations::VERSION)
        );
        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()),
            expected_locked
        );
        assert_eq!(
            ColdkeyRootStakeLockedTotal::<Test>::get(alice()),
            expected_locked
        );
        assert_eq!(HolderHotkeyUseCount::<Test>::get(alice(), root_hotkey()), 2);
        assert_eq!(HolderHotkeyUseCount::<Test>::get(alice(), long_hotkey()), 2);
        assert_eq!(HolderHotkeyUseCount::<Test>::get(bob(), long_hotkey()), 1);
        assert_eq!(RootStakeLockedTotal::<Test>::get(dave(), fresh()), 0);
        assert_eq!(ColdkeyRootStakeLockedTotal::<Test>::get(dave()), 0);
        assert_eq!(HolderHotkeyUseCount::<Test>::get(dave(), fresh()), 0);
        assert!(<Lending as LendingInterface<U256>>::uses_staking_hotkey(
            &alice(),
            &root_hotkey()
        ));
        assert!(<Lending as LendingInterface<U256>>::uses_staking_hotkey(
            &alice(),
            &long_hotkey()
        ));
        assert!(<Lending as LendingInterface<U256>>::uses_staking_hotkey(
            &bob(),
            &long_hotkey()
        ));
        assert_eq!(
            <Lending as LendingInterface<U256>>::total_root_stake_locked(&alice()),
            expected_locked
        );
        assert_eq!(
            <Lending as LendingInterface<U256>>::total_root_stake_locked(&bob()),
            0
        );
        assert_invariants();

        // Second migration run (already at v9): skips the index rebuild scan, leaves all
        // state intact, and reports strictly lower weight than the v8 -> v9 backfill.
        #[cfg(feature = "try-runtime")]
        let before2 = crate::migrations::before::<Test>();
        let w_at_v9 = Lending::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(crate::migrations::ensure_initialized::<Test>(before2));
        assert!(
            w_at_v9.ref_time() < w_v8_to_v9.ref_time(),
            "upgrade already at v9 ({w_at_v9:?}) must skip index scan and weigh less than v8->v9 ({w_v8_to_v9:?})"
        );

        // Prove the v9+ upgrade genuinely skips scanning/rebuilding the three index maps:
        // remove an entry at v9 and run `on_runtime_upgrade()` again; it must NOT rebuild it.
        HolderHotkeyUseCount::<Test>::remove(alice(), long_hotkey());
        let w_at_v9_after_corrupt = Lending::on_runtime_upgrade();
        assert_eq!(HolderHotkeyUseCount::<Test>::get(alice(), long_hotkey()), 0);
        assert!(
            w_at_v9_after_corrupt.ref_time() < w_v8_to_v9.ref_time(),
            "subsequent v9 upgrade must not include index scan weight"
        );
        // Restore entry so final invariant check passes cleanly.
        HolderHotkeyUseCount::<Test>::insert(alice(), long_hotkey(), 2);

        assert_eq!(
            RootStakeLockedTotal::<Test>::get(alice(), root_hotkey()),
            expected_locked
        );
        assert_eq!(
            ColdkeyRootStakeLockedTotal::<Test>::get(alice()),
            expected_locked
        );
        assert_eq!(HolderHotkeyUseCount::<Test>::get(alice(), root_hotkey()), 2);
        assert_eq!(HolderHotkeyUseCount::<Test>::get(alice(), long_hotkey()), 2);
        assert_eq!(HolderHotkeyUseCount::<Test>::get(bob(), long_hotkey()), 1);
        assert_invariants();
    });
}

#[test]
fn open_long_and_open_buy_long_declare_walk_bound_and_refund_to_actual() {
    new_test_ext().execute_with(|| {
        use frame_support::dispatch::GetDispatchInfo;

        let sn_long = another_subnet(98);
        let sn_buy = another_subnet(99);
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        give_stake(alice(), long_hotkey(), sn_long, START_STAKE);
        give_stake(alice(), long_hotkey(), sn_buy, START_STAKE);
        ensure_block_began(sn_long);
        ensure_block_began(sn_buy);

        let long_call = crate::Call::<Test>::open_long {
            netuid: sn_long,
            lifted_tao: LIFT,
            collateral_alpha: LONG_COLLATERAL,
            hotkey: long_hotkey(),
        };
        let long_declared = long_call.get_dispatch_info().call_weight;
        assert!(
            long_declared.all_gte(SubtensorModule::staking_hotkeys_walk_bound()),
            "open_long declared weight {long_declared:?} must include staking_hotkeys_walk_bound"
        );
        let long_post = Lending::open_long(
            RuntimeOrigin::signed(alice()),
            sn_long,
            LIFT,
            LONG_COLLATERAL,
            long_hotkey(),
        )
        .expect("open_long succeeds");
        let long_actual = long_post.actual_weight.expect("post-dispatch weight");
        assert!(
            long_actual.ref_time() < long_declared.ref_time(),
            "open_long actual {long_actual:?} must refund unused walk bound from {long_declared:?}"
        );

        let buy_call = crate::Call::<Test>::open_buy_long {
            netuid: sn_buy,
            lifted_tao: LIFT,
            collateral_alpha: LONG_COLLATERAL,
            hotkey: long_hotkey(),
            min_alpha_out: 0,
        };
        let buy_declared = buy_call.get_dispatch_info().call_weight;
        assert!(
            buy_declared.all_gte(SubtensorModule::staking_hotkeys_walk_bound()),
            "open_buy_long declared weight {buy_declared:?} must include staking_hotkeys_walk_bound"
        );
        let buy_post = Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            sn_buy,
            LIFT,
            LONG_COLLATERAL,
            long_hotkey(),
            0,
        )
        .expect("open_buy_long succeeds");
        let buy_actual = buy_post.actual_weight.expect("post-dispatch weight");
        assert!(
            buy_actual.ref_time() < buy_declared.ref_time(),
            "open_buy_long actual {buy_actual:?} must refund unused walk bound from {buy_declared:?}"
        );
        assert_invariants();
    });
}

#[test]
fn swap_hotkey_basket_weight_is_storage_free_and_zero_on_keep_stake() {
    new_test_ext().execute_with(|| {
        let old_hk = root_hotkey();
        let w_keep_before =
            SubtensorModule::basket_claimed_swap_weight(&old_hk, &Some(NetUid::ROOT), true);
        assert_eq!(w_keep_before, Weight::zero());

        let w_move_before =
            SubtensorModule::basket_claimed_swap_weight(&old_hk, &Some(NetUid::ROOT), false);
        assert!(w_move_before.ref_time() > 0);

        // Populate 2,500 basket claimed rows (> MAX_SWAP_HOTKEY_BASKET_ROWS):
        // pre-dispatch weight must stay identical (storage-free, no prefix scans).
        for i in 0..2_500u64 {
            pallet_subtensor::BasketClaimed::<Test>::insert(old_hk, U256::from(200_000 + i), 1i128);
        }
        assert_eq!(
            SubtensorModule::basket_claimed_swap_weight(&old_hk, &Some(NetUid::ROOT), true),
            Weight::zero()
        );
        assert_eq!(
            SubtensorModule::basket_claimed_swap_weight(&old_hk, &Some(NetUid::ROOT), false),
            w_move_before
        );
    });
}

#[test]
fn root_validator_with_many_zero_short_stakers_and_basket_rows_can_swap_hotkey() {
    new_test_ext().execute_with(|| {
        let owner_ck = U256::from(500_000);
        let old_hk = U256::from(500_001);
        let new_hk = U256::from(500_002);
        let new_hk_2 = U256::from(500_003);

        fund(&owner_ck, 100 * RAO);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &owner_ck, &old_hk
        ));
        pallet_subtensor::NetworkRegisteredAt::<Test>::insert(NetUid::ROOT, 0);
        pallet_subtensor::NetworksAdded::<Test>::insert(NetUid::ROOT, true);

        // Give 300 (> 256) ordinary zero-short root stakers stake on old_hk.
        for i in 0..300u64 {
            let staker = U256::from(600_000 + i);
            give_stake(staker, old_hk, NetUid::ROOT, RAO);
        }
        // Populate 2,500 (> 2,048) BasketClaimed rows on old_hk.
        for i in 0..2_500u64 {
            pallet_subtensor::BasketClaimed::<Test>::insert(old_hk, U256::from(700_000 + i), 1i128);
        }

        // Single-subnet ROOT swap must NOT fail with HotkeySwapTooHeavy.
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(owner_ck),
            old_hk,
            new_hk,
            Some(NetUid::ROOT),
            false,
        ));
        assert_eq!(
            pallet_subtensor::BasketClaimed::<Test>::iter_prefix(old_hk).count(),
            0
        );
        assert_eq!(
            pallet_subtensor::BasketClaimed::<Test>::iter_prefix(new_hk).count(),
            2_500
        );

        // Advance past hotkey swap cooldown and verify all-subnets swap also succeeds.
        frame_system::Pallet::<Test>::set_block_number(100_000);
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(owner_ck),
            new_hk,
            new_hk_2,
            None,
            false,
        ));
        assert_eq!(
            pallet_subtensor::BasketClaimed::<Test>::iter_prefix(new_hk).count(),
            0
        );
        assert_eq!(
            pallet_subtensor::BasketClaimed::<Test>::iter_prefix(new_hk_2).count(),
            2_500
        );
    });
}

#[test]
fn on_initialize_caps_due_expiries_and_charges_per_block_and_bounds_basket_holdings_scan() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        ensure_block_began(netuid);

        // 1. Insert 90 (> MAX_DUE_EXPIRIES_PER_BLOCK = 64) ended short-expiry schedule rows
        //    and 90 (> MAX_DUE_CHARGES_PER_BLOCK = 64) ended charge schedule rows.
        for i in 0..90u64 {
            let who = U256::from(800_000 + i);
            Lending::schedule_end(crate::types::Side::Short, netuid, &who, 0);
            Lending::schedule_charge(crate::types::Side::Short, netuid, &who, 1);
        }
        let expiry_block = Lending::ends_by(crate::types::Side::Short, 0) + 10;
        System::set_block_number(expiry_block);

        let w1 = <Lending as frame_support::traits::Hooks<u64>>::on_initialize(expiry_block);
        // Worst-case on_initialize ref_time must stay well below MAXIMUM_BLOCK_WEIGHT (4.0T ps).
        assert!(
            w1.ref_time() < 2_000_000_000_000,
            "on_initialize weight {:?} must stay safely within block budget",
            w1
        );
        // Exactly 64 of the 90 entries per lane were taken; 26 remain in each lane.
        let remaining_after_1 = crate::Schedule::<Test>::iter().count();
        assert_eq!(
            remaining_after_1,
            (90 - crate::MAX_DUE_EXPIRIES_PER_BLOCK) + (90 - crate::MAX_DUE_CHARGES_PER_BLOCK)
        );

        // Next block drains the remaining 26 + 26 entries cleanly.
        System::set_block_number(expiry_block + 1);
        let _w2 = <Lending as frame_support::traits::Hooks<u64>>::on_initialize(expiry_block + 1);
        assert_eq!(crate::Schedule::<Test>::iter().count(), 0);

        // 2. Oversized basket holdings (> MAX_HOOK_FLUSH_HOLDINGS = 8) with 1 pending deposit
        //    must bound the holdings scan to MAX_HOOK_FLUSH_HOLDINGS + 1 = 9 reads and skip flush.
        ensure_root_network();
        stake_on_root(bob());
        let escrow = SubtensorModule::get_beta_escrow_account_id();
        for i in 0..20u16 {
            let n = NetUid::from(100 + i);
            give_stake(escrow, root_hotkey(), n, 1_000_000);
        }
        PendingBasketDeposits::<Test>::insert(
            root_hotkey(),
            NetUid::from(100),
            AlphaBalance::from(1_000_000),
        );
        let stake_before = root_stake(bob(), root_hotkey());
        let (drawn, flush_weight) = SubtensorModule::lending_draw_root_stake_for_burn(
            &bob(),
            &root_hotkey(),
            AlphaBalance::from(10 * RAO),
        );
        assert_eq!(drawn.to_u64(), 10 * RAO);
        assert_eq!(root_stake(bob(), root_hotkey()), stake_before - 10 * RAO);
        // Bounded lookahead reads: 1 pending + 9 holdings = 10 reads (NOT 20+).
        let db = <Test as frame_system::Config>::DbWeight::get();
        assert_eq!(flush_weight, db.reads(10));
        assert!(PendingBasketDeposits::<Test>::contains_key(
            root_hotkey(),
            NetUid::from(100)
        ));
    });
}
