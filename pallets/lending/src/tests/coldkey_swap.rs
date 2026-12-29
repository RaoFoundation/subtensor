//! The coldkey-swap hooks: a holder's positions, shorts and longs, move to the new coldkey
//! atomically (section 11 of both specs).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_err_ignore_postinfo, assert_noop, assert_ok};
use pallet_subtensor::{
    ColdkeySwapAnnouncements, DestinationHoldsLendingPositions, LendingInterface,
};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    Error, Event, HolderPositions, ShortLiftTotal, ShortProceedsTotal, TotalPositions, WeightInfo,
};

fn fresh() -> U256 {
    U256::from(77_001)
}

/// The re-key hook, for a destination that holds no position.
fn swap(old: &U256, new: &U256) -> frame_support::weights::Weight {
    try_swap(old, new).expect("the destination holds no open position")
}

/// The re-key hook as the coldkey swap calls it inside its transaction.
fn try_swap(
    old: &U256,
    new: &U256,
) -> Result<frame_support::weights::Weight, DestinationHoldsLendingPositions> {
    <Lending as LendingInterface<U256>>::on_coldkey_swap(old, new)
}

fn destination_ok(old: &U256, new: &U256) -> bool {
    <Lending as LendingInterface<U256>>::coldkey_swap_destination_ok(old, new)
}

// A coldkey swap carries an active lock's perpetual terms onto a fresh destination and
// reconciles the separated contribution under the source policy.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn a_perpetual_buy_long_lock_keeps_its_source_terms_across_a_coldkey_swap() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL)
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        let (_, before) = crate::BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();

        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &fresh()));

        let (_, moved) = crate::BuyLongLockedCollateral::<Test>::get(netuid, fresh()).unwrap();
        assert_eq!(moved.locked_mass, before.locked_mass);
        assert_eq!(moved.conviction, before.conviction);
        assert!(SubtensorModule::is_perpetual_lock(&fresh(), netuid));
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            long_hotkey(),
            fresh()
        )));
        assert!(!pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            long_hotkey(),
            alice()
        )));
        assert_eq!(
            pallet_subtensor::HotkeyLock::<Test>::get(netuid, long_hotkey())
                .unwrap()
                .locked_mass,
            moved.locked_mass
        );
        assert_invariants();
    });
}

// Moving a lock away from the subnet-owner hotkey must roll its off-stake contribution
// under the old owner policy before ordinary decay starts.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn a_buy_long_lock_moving_off_the_owner_hotkey_uses_the_source_policy() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let owner = pallet_subtensor::SubnetOwnerHotkey::<Test>::get(netuid);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &owner,
            AlphaBalance::from(LONG_COLLATERAL)
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        begin_block(100);
        assert_ok!(SubtensorModule::do_move_lock(
            &alice(),
            &long_hotkey(),
            netuid
        ));

        let (_, moved) = crate::BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        assert!(moved.locked_mass < AlphaBalance::from(LONG_COLLATERAL));
        assert!(moved.locked_mass > AlphaBalance::ZERO);
        assert!(moved.conviction < substrate_fixed::types::U64F64::from_num(LONG_COLLATERAL));
        assert!(moved.conviction > substrate_fixed::types::U64F64::from_num(0));
        assert_invariants();
    });
}

// An owner-hotkey stake fallback does not transfer the conviction lock to that hotkey.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn an_owner_hotkey_fallback_keeps_the_lock_on_its_source() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        let fallback = U256::from(77_002);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &bob(),
            &fallback
        ));
        pallet_subtensor::SubnetOwnerHotkey::<Test>::insert(netuid, fallback);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL)
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        pallet_subtensor::Owner::<Test>::remove(long_hotkey());
        pallet_subtensor::ColdkeySwapDestinationReservations::<Test>::insert(long_hotkey(), bob());
        pallet_subtensor::ColdkeySwapAnnouncements::<Test>::insert(
            bob(),
            (
                System::block_number(),
                <Test as frame_system::Config>::Hash::default(),
            ),
        );

        // Raise pool price so voluntary close does not burn locked collateral.
        let alpha = pool_alpha(netuid);
        pallet_subtensor::SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 2));

        assert_ok!(Lending::close_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid
        ));

        // Fallback return moves the lock and its aggregate to `fallback` (taken_by).
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, fallback)).is_some());
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, fallback).is_some());
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, long_hotkey()).is_none());
        assert!(crate::BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert_invariants();
    });
}

/// The weight of a re-key of `moved` positions: the measured weight of that many shorts or
/// that many longs. Lock reconciliation is bounded separately by the holder-list capacity.
fn rekey_weight(moved: u32) -> frame_support::weights::Weight {
    <() as WeightInfo>::rekey_positions(moved)
        .max(<() as WeightInfo>::rekey_long_positions(moved))
        .saturating_add(
            <Test as frame_system::Config>::DbWeight::get()
                .reads_writes(2 * u64::from(moved), u64::from(moved)),
        )
        .saturating_add(collateral_proofs(moved))
}

fn proof_correction() -> frame_support::weights::Weight {
    use frame_support::{StorageHasher as _, traits::StorageInfoTrait as _};

    let holder_proof = u64::from(
        HolderPositions::<Test>::storage_info()
            .first()
            .and_then(|info| info.max_size)
            .unwrap_or(u32::MAX),
    );
    let old_holder_proof = u64::try_from(
        frame_support::Blake2_128Concat::max_len::<<Test as frame_system::Config>::AccountId>()
            .saturating_add(4usize.saturating_mul(32).saturating_add(2)),
    )
    .unwrap_or(u64::MAX);
    frame_support::weights::Weight::from_parts(0, holder_proof.saturating_sub(old_holder_proof))
}

fn collateral_proofs(positions: u32) -> frame_support::weights::Weight {
    use codec::MaxEncodedLen as _;
    use frame_support::StorageHasher as _;

    let collateral_proof = u64::try_from(
        frame_support::Identity::max_len::<subtensor_runtime_common::NetUid>()
            .saturating_add(frame_support::Blake2_128Concat::max_len::<
                <Test as frame_system::Config>::AccountId,
            >())
            .saturating_add(<(
                <Test as frame_system::Config>::AccountId,
                pallet_subtensor::staking::lock::LockState,
            )>::max_encoded_len())
            .saturating_add(2475),
    )
    .unwrap();
    frame_support::weights::Weight::from_parts(
        0,
        collateral_proof.saturating_mul(u64::from(positions)),
    )
}

fn reconciliation_weight(positions: u32) -> frame_support::weights::Weight {
    use codec::MaxEncodedLen as _;
    use frame_support::{StorageHasher as _, traits::StorageInfoTrait as _};

    type Account = <Test as frame_system::Config>::AccountId;
    type NetUid = subtensor_runtime_common::NetUid;
    type LockState = pallet_subtensor::staking::lock::LockState;
    let account_key = frame_support::Blake2_128Concat::max_len::<Account>();
    let netuid_key = frame_support::Identity::max_len::<NetUid>();
    let holder_proof = HolderPositions::<Test>::storage_info()
        .first()
        .and_then(|info| info.max_size)
        .map_or(u64::MAX, |size| u64::from(size).saturating_add(2475));
    let collateral_proof = u64::try_from(
        netuid_key
            .saturating_add(account_key)
            .saturating_add(<(Account, LockState)>::max_encoded_len())
            .saturating_add(2475),
    )
    .unwrap();
    let migrated_lock_proof = u64::try_from(
        2usize
            .saturating_mul(account_key)
            .saturating_add(netuid_key)
            .saturating_add(LockState::max_encoded_len())
            .saturating_add(2475),
    )
    .unwrap();
    let buy_long_proof = crate::BuyLongPositions::<Test>::storage_info()
        .first()
        .and_then(|info| info.max_size)
        .map_or(u64::MAX, |size| {
            u64::from(size)
                .saturating_add(u64::try_from(netuid_key + account_key).unwrap())
                .saturating_add(2475)
        });
    let decay_policy_proof = u64::try_from(
        2usize
            .saturating_mul(u64::max_encoded_len().saturating_add(2475))
            .saturating_add(netuid_key + Account::max_encoded_len() + 2475)
            .saturating_add(account_key + netuid_key + bool::max_encoded_len() + 2475),
    )
    .unwrap();
    <Test as frame_system::Config>::DbWeight::get()
        .reads_writes(9 * u64::from(positions) + 1, 5 * u64::from(positions))
        .saturating_add(frame_support::weights::Weight::from_parts(
            0,
            holder_proof
                .saturating_add(collateral_proof)
                .saturating_add(
                    migrated_lock_proof
                        .saturating_add(buy_long_proof)
                        .saturating_add(decay_policy_proof)
                        .saturating_mul(u64::from(positions)),
                ),
        ))
}

#[test]
fn a_swap_moves_every_short_with_its_custody_schedule_and_expiry() {
    new_test_ext().execute_with(|| {
        let first = lending_subnet();
        let second = another_subnet(1);
        open_standard(alice(), first);
        System::set_block_number(40);
        open_standard(alice(), second);
        open_standard(bob(), first);
        step_lending(100);
        let before = [
            position(alice(), first).unwrap(),
            position(alice(), second).unwrap(),
        ];
        let old_custody = [custody(alice(), first), custody(alice(), second)];
        let held = [balance(&old_custody[0]), balance(&old_custody[1])];
        let issued = tao_issuance();
        assert!(destination_ok(&alice(), &fresh()));
        System::reset_events();

        let weight = swap(&alice(), &fresh());

        assert_eq!(weight, rekey_weight(2));
        assert_eq!(
            lending_events(),
            vec![
                Event::PositionRekeyed {
                    old: alice(),
                    new: fresh(),
                    netuid: first,
                },
                Event::PositionRekeyed {
                    old: alice(),
                    new: fresh(),
                    netuid: second,
                },
            ]
        );
        for (index, netuid) in [first, second].into_iter().enumerate() {
            // The position is the same, under the new key.
            assert!(position(alice(), netuid).is_none());
            assert_eq!(position(fresh(), netuid), Some(before[index]));
            // Its TAO moved to the custody account the new key derives, all of it.
            let new_custody = custody(fresh(), netuid);
            assert_ne!(new_custody, old_custody[index]);
            assert_eq!(balance(&new_custody), held[index]);
            assert_eq!(balance(&old_custody[index]), 0);
            // So did its scheduled charge and its expiry entry.
            let pos = before[index];
            assert!(Lending::charge_is_scheduled(
                Side::Short,
                netuid,
                &fresh(),
                pos.charge_by
            ));
            assert!(!Lending::charge_is_scheduled(
                Side::Short,
                netuid,
                &alice(),
                pos.charge_by
            ));
            let opened = pos.opened_at;
            assert!(Lending::end_is_scheduled(
                Side::Short,
                netuid,
                &fresh(),
                opened
            ));
            assert!(!Lending::end_is_scheduled(
                Side::Short,
                netuid,
                &alice(),
                opened
            ));
        }
        assert_eq!(
            HolderPositions::<Test>::get(fresh()).to_vec(),
            vec![(Side::Short, first), (Side::Short, second)]
        );
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        // Nobody else's short moved, no TAO was created or burned, and the books are whole.
        assert!(position(bob(), first).is_some());
        assert_eq!(TotalPositions::<Test>::get(), 3);
        assert_eq!(tao_issuance(), issued);
        assert_invariants();
    });
}

#[test]
fn the_new_key_is_charged_and_closes_the_moved_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        swap(&alice(), &fresh());
        fund(&fresh(), 10 * RAO);
        // The charge runs under the new key, at the block the tests name for it.
        let interest = flat_interest(&opened, netuid, 2_000, 1_800).owed;
        System::reset_events();
        run_lending_to(1_801);
        assert!(matches!(
            lending_events()[..],
            [Event::InterestCharged {
                who,
                tao,
                rate_bps: 2_000,
                ..
            }] if who == fresh() && tao == interest
        ));
        // The old key has no short; the new one closes it.
        assert_noop!(
            Lending::close_short(RuntimeOrigin::signed(alice()), netuid, u64::MAX),
            Error::<Test>::NoPosition
        );
        let before = balance(&fresh());
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(fresh()),
            netuid,
            u64::MAX
        ));
        // The refund goes to the new key.
        assert!(balance(&fresh()) > before + 390 * RAO);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_invariants();
    });
}

#[test]
fn a_moved_short_expires_under_the_new_key_on_its_own_clock() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(30_000);
        swap(&alice(), &fresh());
        System::reset_events();
        run_lending_to(50_400);
        assert!(position(fresh(), netuid).is_some());
        run_lending_to(50_401);
        assert!(matches!(
            last_event(),
            Event::ShortExpired { who, .. } if who == fresh()
        ));
        assert_invariants();
    });
}

// Decision of 2026-12-03: a coldkey swap is refused if the new coldkey has any open
// lending position, whatever the old coldkey holds.
#[test]
fn a_destination_with_any_open_position_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let other = another_subnet(1);
        open_standard(alice(), netuid);
        open_standard(bob(), other);
        // Dave holds a long and no short.
        open_standard_long(dave(), netuid);
        // A destination with a short or with a long is refused: from a source with
        // positions, and from a source with none.
        assert!(!destination_ok(&alice(), &bob()));
        assert!(!destination_ok(&bob(), &alice()));
        assert!(!destination_ok(&fresh(), &alice()));
        assert!(!destination_ok(&carol(), &bob()));
        assert!(!destination_ok(&alice(), &dave()));
        assert!(!destination_ok(&carol(), &dave()));
        // A destination with none is fine, and so is a swap of a coldkey to itself, which
        // moves nothing.
        assert!(destination_ok(&alice(), &fresh()));
        assert!(destination_ok(&carol(), &fresh()));
        assert!(destination_ok(&alice(), &alice()));

        // The subtensor swap refuses each of them and moves nothing.
        for (old, new) in [
            (alice(), bob()),
            (carol(), bob()),
            (alice(), dave()),
            (carol(), dave()),
        ] {
            assert_noop!(
                SubtensorModule::do_swap_coldkey(&old, &new),
                pallet_subtensor::Error::<Test>::ColdkeySwapDestinationHasLendingPositions
            );
        }
        assert!(position(alice(), netuid).is_some());
        assert!(position(bob(), other).is_some());
        assert!(long(dave(), netuid).is_some());
        assert_invariants();
    });
}

// The hook that the swap calls inside its transaction refuses the same destination by
// itself: it moves nothing and returns an error, which makes the swap revert whole.
#[test]
fn the_hook_moves_nothing_and_fails_when_the_destination_holds_a_position() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let other = another_subnet(1);
        open_standard(alice(), netuid);
        open_standard(bob(), other);
        System::reset_events();
        assert_eq!(
            try_swap(&alice(), &bob()),
            Err(DestinationHoldsLendingPositions)
        );
        // Also from a source that holds nothing.
        assert_eq!(
            try_swap(&carol(), &bob()),
            Err(DestinationHoldsLendingPositions)
        );
        assert!(lending_events().is_empty());
        assert!(position(alice(), netuid).is_some());
        assert!(position(bob(), other).is_some());
        assert_eq!(
            HolderPositions::<Test>::get(alice()).to_vec(),
            vec![(Side::Short, netuid)]
        );
        assert_eq!(
            HolderPositions::<Test>::get(bob()).to_vec(),
            vec![(Side::Short, other)]
        );
        assert_invariants();
    });
}

// The request with the destination in clear is the signed `swap_coldkey`, which swaps at
// once since PR #3397. A destination that holds a position is refused: nothing moves and no
// fee is kept. The announce calls are closed and store nothing.
#[test]
#[allow(deprecated)]
fn a_request_with_a_destination_that_holds_a_position_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(bob(), netuid);
        let before = balance(&alice());
        let state = sp_io::storage::root(sp_runtime::StateVersion::V1);
        assert_err_ignore_postinfo!(
            SubtensorModule::swap_coldkey(RuntimeOrigin::signed(alice()), bob()),
            pallet_subtensor::Error::<Test>::ColdkeySwapDestinationHasLendingPositions
        );
        assert_eq!(state, sp_io::storage::root(sp_runtime::StateVersion::V1));
        assert_eq!(balance(&alice()), before);
        assert_noop!(
            SubtensorModule::announce_coldkey_swap_v2(RuntimeOrigin::signed(alice()), bob()),
            pallet_subtensor::Error::<Test>::Deprecated
        );
        assert!(!ColdkeySwapAnnouncements::<Test>::contains_key(alice()));
    });
}

// A destination that opens a position after the request: the swap is refused when it is
// carried out. The whole swap reverts: no position, no balance and no stake moves, and the
// announcement stays.
#[test]
fn a_swap_carried_out_onto_a_holder_reverts_whole() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard(alice(), netuid);
        fund(&fresh(), START_BALANCE);
        // The request, made before the announce calls closed: the destination holds nothing
        // yet.
        let when = restore_v2_coldkey_swap_announcement(alice(), fresh());
        // The destination opens a short of its own during the delay.
        open_standard(fresh(), netuid);
        System::set_block_number(when);
        let alice_short = position(alice(), netuid).unwrap();
        let fresh_short = position(fresh(), netuid).unwrap();
        let balances = (balance(&alice()), balance(&fresh()));
        let stakes = (stake(alice(), netuid), stake(fresh(), netuid));
        assert!(stakes.0 > 0);
        let state = sp_io::storage::root(sp_runtime::StateVersion::V1);
        assert_err_ignore_postinfo!(
            SubtensorModule::swap_coldkey_announced(RuntimeOrigin::signed(alice()), fresh()),
            pallet_subtensor::Error::<Test>::ColdkeySwapDestinationHasLendingPositions
        );
        // Nothing moved: no storage changed at all.
        assert_eq!(state, sp_io::storage::root(sp_runtime::StateVersion::V1));
        assert_eq!(position(alice(), netuid), Some(alice_short));
        assert_eq!(position(fresh(), netuid), Some(fresh_short));
        assert_eq!((balance(&alice()), balance(&fresh())), balances);
        assert_eq!((stake(alice(), netuid), stake(fresh(), netuid)), stakes);
        assert!(ColdkeySwapAnnouncements::<Test>::contains_key(alice()));
        assert_invariants();

        // When the destination has closed its short, the same swap goes through and moves
        // every position of the old coldkey.
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(fresh()),
            netuid,
            u64::MAX
        ));
        assert_ok!(SubtensorModule::swap_coldkey_announced(
            RuntimeOrigin::signed(alice()),
            fresh()
        ));
        assert_eq!(position(fresh(), netuid), Some(alice_short));
        assert!(position(alice(), netuid).is_none());
        assert_eq!(stake(fresh(), netuid), stakes.0 + stakes.1);
        assert_invariants();
    });
}

#[test]
fn the_subtensor_coldkey_swap_moves_the_shorts_with_the_balance() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        let free = balance(&alice());
        System::reset_events();
        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &fresh()));
        assert!(lending_events().contains(&Event::PositionRekeyed {
            old: alice(),
            new: fresh(),
            netuid,
        }));
        assert_eq!(position(fresh(), netuid), Some(pos));
        assert!(position(alice(), netuid).is_none());
        assert_eq!(balance(&fresh()), free);
        assert_eq!(balance(&alice()), 0);
        assert_eq!(
            balance(&custody(fresh(), netuid)),
            pos.proceeds + pos.collateral
        );
        assert_invariants();
    });
}

#[test]
fn the_old_key_can_open_again_in_the_block_of_the_swap() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        System::set_block_number(9);
        open_standard(alice(), netuid);
        let moved = position(alice(), netuid).unwrap();
        swap(&alice(), &fresh());
        // Same holder, same subnet, same block: the custody account the first short was
        // opened with is free again, because its TAO moved with the short.
        open_standard(alice(), netuid);
        let again = position(alice(), netuid).unwrap();
        assert_eq!(again.opened_at, moved.opened_at);
        assert_ne!(custody(alice(), netuid), custody(fresh(), netuid));
        assert_eq!(
            balance(&custody(alice(), netuid)),
            again.proceeds + again.collateral
        );
        assert_eq!(
            balance(&custody(fresh(), netuid)),
            moved.proceeds + moved.collateral
        );
        assert_eq!(TotalPositions::<Test>::get(), 2);
        assert_invariants();
        // Both run their own course.
        run_lending_to(9 + 1_800);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(fresh()),
            netuid,
            u64::MAX
        ));
        assert_invariants();
    });
}

#[test]
fn the_position_limit_is_enforced_at_open_and_atomic_swap_stays_bounded() {
    new_test_ext().execute_with(|| {
        fund(
            &alice(),
            MAX_POSITIONS_PER_HOLDER as u64 * COLLATERAL + 1_000 * RAO,
        );
        pallet_subtensor::SubnetLimit::<Test>::put((MAX_POSITIONS_PER_HOLDER + 1) as u16);
        pallet_subtensor::NetworkMinLockCost::<Test>::put(TaoBalance::new(0));
        pallet_subtensor::NetworkLastLockCost::<Test>::put(TaoBalance::new(0));
        assert_ok!(Lending::set_max_positions_per_holder(
            RuntimeOrigin::root(),
            MAX_POSITIONS_PER_HOLDER
        ));
        let mut subnets = vec![lending_subnet()];
        for index in 1..MAX_POSITIONS_PER_HOLDER as u64 {
            subnets.push(another_subnet(index));
        }
        for netuid in &subnets {
            open_standard(alice(), *netuid);
        }
        // A holder at the limit swaps to a fresh key, all positions at once.
        assert!(destination_ok(&alice(), &fresh()));
        assert_eq!(
            swap(&alice(), &fresh()),
            rekey_weight(MAX_POSITIONS_PER_HOLDER)
        );
        assert_eq!(
            HolderPositions::<Test>::get(fresh()).len(),
            MAX_POSITIONS_PER_HOLDER as usize
        );
        // The pre-dispatch lending bound uses as much of the supplied block budget as
        // possible, without extrapolating the measured re-key formulas past 32 positions.
        let budget = <Lending as LendingInterface<U256>>::coldkey_swap_actual_weight(32);
        assert_eq!(
            <Lending as LendingInterface<U256>>::coldkey_swap_weight(budget),
            <Lending as LendingInterface<U256>>::coldkey_swap_actual_weight(32)
        );
        assert!(
            !<Lending as LendingInterface<U256>>::coldkey_swap_actual_weight(33).all_lte(budget)
        );
        assert_eq!(
            <Lending as LendingInterface<U256>>::coldkey_swap_actual_weight(
                MAX_POSITIONS_PER_HOLDER
            ),
            <() as WeightInfo>::coldkey_swap_destination_ok()
                .saturating_add(proof_correction())
                .saturating_add(reconciliation_weight(MAX_POSITIONS_PER_HOLDER))
                .saturating_add(<Test as frame_system::Config>::DbWeight::get().reads(1))
                .saturating_add(rekey_weight(MAX_POSITIONS_PER_HOLDER))
        );

        // The default mock has no normal-extrinsic ref-time budget. The measured cap remains
        // in force in that degenerate case, and the oversized swap is refused before mutation.
        let other = fresh();
        let state = sp_io::storage::root(sp_runtime::StateVersion::V1);
        assert_noop!(
            SubtensorModule::do_swap_coldkey(&other, &alice()),
            pallet_subtensor::Error::<Test>::ColdkeySwapTooHeavy
        );
        assert_eq!(sp_io::storage::root(sp_runtime::StateVersion::V1), state);
        assert_eq!(HolderPositions::<Test>::get(other).len(), 256);
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        assert_invariants();
    });
}

#[test]
fn a_swap_with_nothing_to_move_does_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        System::reset_events();
        let nothing = <() as WeightInfo>::coldkey_swap_destination_ok();
        assert_eq!(
            <Lending as LendingInterface<U256>>::coldkey_swap_admission_weight(),
            nothing.saturating_add(proof_correction())
        );
        // A source with no short, and a swap onto itself.
        assert_eq!(swap(&carol(), &fresh()), nothing);
        assert_eq!(swap(&alice(), &alice()), nothing);
        assert!(lending_events().is_empty());
        assert!(position(alice(), netuid).is_some());
        assert_invariants();
    });
}

#[test]
fn a_short_moved_before_the_settlement_is_settled_once_under_the_new_key() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        let holders: Vec<U256> = (0..6).map(trader).collect();
        for who in &holders {
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(*who),
                netuid,
                120 * RAO,
                48 * RAO,
                0
            ));
        }
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        // Between the flag and the settlement, four of the shorts change hands.
        for (index, who) in holders.iter().take(4).enumerate() {
            swap(who, &U256::from(88_000 + index as u64));
        }
        let done = settle_now(netuid);
        assert_eq!(done.shorts, 6);
        // Six settlements: two under the old keys, four under the new, none twice.
        let settled: Vec<U256> = lending_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::ShortSettledOnDissolution { who, .. } => Some(who),
                _ => None,
            })
            .collect();
        assert_eq!(settled.len(), 6);
        let mut unique = settled.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 6);
        assert_eq!(
            settled
                .iter()
                .filter(|who| **who >= U256::from(88_000))
                .count(),
            4
        );
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_invariants();
    });
}

#[test]
fn a_swap_moves_every_long_with_its_schedule_and_expiry() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // Alice holds a short and a long on the subnet; Bob a long of his own.
        open_standard(alice(), netuid);
        open_standard_long(alice(), netuid);
        open_standard_long(bob(), netuid);
        step_lending(100);
        let before = long(alice(), netuid).unwrap();
        let bob_before = long(bob(), netuid).unwrap();
        let issued = (tao_issuance(), alpha_issuance(netuid));
        let lifted = lift_total(netuid);
        let pool = (pool_tao(netuid), pool_alpha(netuid));
        assert!(destination_ok(&alice(), &fresh()));
        System::reset_events();

        let weight = swap(&alice(), &fresh());

        // Two positions moved: one event each.
        assert_eq!(weight, rekey_weight(2));
        assert_eq!(
            lending_events(),
            vec![
                Event::PositionRekeyed {
                    old: alice(),
                    new: fresh(),
                    netuid,
                };
                2
            ]
        );
        // The long is the new key's, with every field as it was: the lift, the collateral,
        // the hotkey of the open, the accrual and the schedule. A long locks no TAO, so
        // there is no custody to move.
        assert!(long(alice(), netuid).is_none());
        assert_eq!(long(fresh(), netuid), Some(before.clone()));
        // Its scheduled charge and its expiry entry moved with it.
        assert!(Lending::charge_is_scheduled(
            Side::Long,
            netuid,
            &fresh(),
            before.charge_by
        ));
        assert!(!Lending::charge_is_scheduled(
            Side::Long,
            netuid,
            &alice(),
            before.charge_by
        ));
        let opened = before.opened_at;
        assert!(Lending::end_is_scheduled(
            Side::Long,
            netuid,
            &fresh(),
            opened
        ));
        assert!(!Lending::end_is_scheduled(
            Side::Long,
            netuid,
            &alice(),
            opened
        ));
        assert_eq!(
            HolderPositions::<Test>::get(fresh()).to_vec(),
            vec![(Side::Short, netuid), (Side::Long, netuid)]
        );
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        // Nobody else's long moved, nothing was minted or burned, the pool did not move
        // and the books are whole.
        assert_eq!(long(bob(), netuid), Some(bob_before));
        assert_eq!((tao_issuance(), alpha_issuance(netuid)), issued);
        assert_eq!((pool_tao(netuid), pool_alpha(netuid)), pool);
        assert_eq!(lift_total(netuid), lifted);
        assert_eq!(TotalPositions::<Test>::get(), 3);
        assert_invariants();
    });
}

#[test]
fn a_swap_moves_a_locked_buy_long_and_charges_the_new_key() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        let (_, before) = crate::BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &fresh()));
        assert!(crate::BuyLongLockedCollateral::<Test>::get(netuid, alice()).is_none());
        assert_eq!(
            crate::BuyLongLockedCollateral::<Test>::get(netuid, fresh()),
            Some((long_hotkey(), before.clone()))
        );
        assert!(pallet_subtensor::Lock::<Test>::get((fresh(), netuid, long_hotkey())).is_none());
        assert_invariants();
        run_lending_to(1_801);
        assert!(
            long_charges()
                .iter()
                .any(|(who, _, sold, _)| *who == fresh() && *sold > 0)
        );
        let (_, lock) = crate::BuyLongLockedCollateral::<Test>::get(netuid, fresh()).unwrap();
        assert!(lock.locked_mass < before.locked_mass);
        assert_ok!(Lending::close_buy_long(
            RuntimeOrigin::signed(fresh()),
            netuid
        ));
        assert!(pallet_subtensor::Lock::<Test>::get((fresh(), netuid, long_hotkey())).is_some());
        assert_invariants();
    });
}

#[test]
fn a_swap_into_a_perpetual_destination_does_not_inflate_the_collateral_lock() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(alice()),
            netuid,
            true
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(fresh()),
            netuid,
            true
        ));
        let (_, before) = crate::BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();
        assert_ok!(SubtensorModule::allow_coldkey_swap_from(
            RuntimeOrigin::signed(fresh()),
            Some(alice()),
        ));
        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &fresh()));
        let (_, side) = crate::BuyLongLockedCollateral::<Test>::get(netuid, fresh()).unwrap();
        assert!(pallet_subtensor::Lock::<Test>::get((fresh(), netuid, long_hotkey())).is_none());
        assert!(side.locked_mass > AlphaBalance::ZERO);
        assert!(side.conviction > substrate_fixed::types::U64F64::from_num(0));
        assert_eq!(side.locked_mass, before.locked_mass);
        assert_invariants();
    });
}

#[test]
fn the_new_key_is_charged_and_closes_the_moved_long() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        let staked_old = stake(alice(), netuid);
        swap(&alice(), &fresh());
        // The charge is the new key's.
        System::reset_events();
        run_lending_to(1_801);
        let charges = long_charges();
        assert_eq!(charges.len(), 1);
        assert_eq!(charges[0].0, fresh());
        // The old key has no long to close.
        assert_noop!(
            Lending::close_long(RuntimeOrigin::signed(alice()), netuid),
            Error::<Test>::NoPosition
        );
        // The new key closes: it pays the lifted TAO, and the collateral goes to its stake
        // on the hotkey of the open.
        fund(&fresh(), 500 * RAO);
        let collateral = long(fresh(), netuid).unwrap().collateral;
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(fresh()), netuid));
        assert_eq!(stake(fresh(), netuid), collateral);
        assert_eq!(stake(alice(), netuid), staked_old);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn a_moved_long_that_expires_refunds_the_stake_of_the_new_key() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            crate::params::LongParams {
                max_long_duration_blocks: 7_200,
                ..crate::LongParamsStore::<Test>::get()
            }
        ));
        open_standard_long(alice(), netuid);
        let staked_old = stake(alice(), netuid);
        swap(&alice(), &fresh());
        run_lending_to(7_201);
        let Event::LongExpired {
            who,
            alpha_refunded,
            ..
        } = last_event()
        else {
            panic!("the long expired");
        };
        assert_eq!(who, fresh());
        assert!(alpha_refunded > 0);
        assert_eq!(stake(fresh(), netuid), alpha_refunded);
        assert_eq!(stake(alice(), netuid), staked_old);
        assert_invariants();
    });
}

#[test]
fn a_destination_with_a_position_of_either_side_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        open_standard(bob(), netuid);
        open_standard_long(carol(), netuid);
        // A long cannot move onto a key that holds a short, or a long, and a short cannot
        // move onto a key that holds a long.
        assert!(!destination_ok(&alice(), &bob()));
        assert!(!destination_ok(&alice(), &carol()));
        assert!(!destination_ok(&bob(), &alice()));
        assert!(destination_ok(&alice(), &fresh()));
        // The hook itself moves nothing and fails.
        System::reset_events();
        assert_eq!(
            try_swap(&alice(), &bob()),
            Err(DestinationHoldsLendingPositions)
        );
        assert!(lending_events().is_empty());
        assert!(long(alice(), netuid).is_some());
        assert!(long(bob(), netuid).is_none());
        assert_invariants();
    });
}

// An announcement of the legacy form (`announce_coldkey_swap`, a bare hash of the
// destination) made before PR #3397 can still be carried out by `swap_coldkey_announced`.
// It meets the same lending check: onto a holder it is refused and nothing moves.
#[test]
fn a_legacy_announcement_carried_out_onto_a_holder_is_refused() {
    use sp_runtime::traits::Hash;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        open_standard(bob(), netuid);
        let when =
            System::block_number() + pallet_subtensor::ColdkeySwapAnnouncementDelay::<Test>::get();
        ColdkeySwapAnnouncements::<Test>::insert(
            alice(),
            (
                when,
                <Test as frame_system::Config>::Hashing::hash_of(&bob()),
            ),
        );
        System::set_block_number(when);
        let state = sp_io::storage::root(sp_runtime::StateVersion::V1);
        assert_err_ignore_postinfo!(
            SubtensorModule::swap_coldkey_announced(RuntimeOrigin::signed(alice()), bob()),
            pallet_subtensor::Error::<Test>::ColdkeySwapDestinationHasLendingPositions
        );
        assert_eq!(state, sp_io::storage::root(sp_runtime::StateVersion::V1));
        assert!(position(alice(), netuid).is_some());
        assert!(position(bob(), netuid).is_some());
        assert_invariants();
    });
}

// Through the signed `swap_coldkey` a holder with open positions moves them all to a
// destination that holds none, and the lending accounting stays whole.
#[test]
fn a_signed_swap_moves_every_position_to_a_fresh_destination() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        fund(&alice(), START_BALANCE);
        let short = position(alice(), netuid).unwrap();
        assert_ok!(SubtensorModule::swap_coldkey(
            RuntimeOrigin::signed(alice()),
            fresh()
        ));
        assert_eq!(position(alice(), netuid), None);
        assert_eq!(position(fresh(), netuid), Some(short));
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        assert_eq!(
            HolderPositions::<Test>::get(fresh()).to_vec(),
            vec![(Side::Short, netuid)]
        );
        assert_invariants();
    });
}

// Spiigot #8: a re-key whose custody holds less than the books writes the short down
// collateral first, then proceeds, then lifted TAO. The lifted TAO it writes off leaves the
// subnet's short lift total too, so the open-interest cap does not count TAO no short holds.
#[test]
fn a_custody_write_down_into_the_lift_lowers_the_short_lift_total() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let before = position(alice(), netuid).unwrap();
        assert!(before.lifted_tao > 1);
        let shortfall = before.lifted_tao / 2;
        let lift_total = ShortLiftTotal::<Test>::get(netuid);
        let proceeds_total = ShortProceedsTotal::<Test>::get(netuid);
        assert_eq!(lift_total, before.lifted_tao);
        let burned = Lending::burn(
            &custody(alice(), netuid),
            before.collateral + before.proceeds + shortfall,
        );
        assert_eq!(burned, before.collateral + before.proceeds + shortfall);

        swap(&alice(), &fresh());

        let after = position(fresh(), netuid).unwrap();
        assert_eq!(
            (after.collateral, after.proceeds, after.lifted_tao),
            (0, 0, before.lifted_tao - shortfall)
        );
        assert_eq!(
            ShortProceedsTotal::<Test>::get(netuid),
            proceeds_total - before.proceeds
        );
        assert_eq!(ShortLiftTotal::<Test>::get(netuid), lift_total - shortfall);
        assert_invariants();
    });
}

#[test]
fn audit_fix_6_coldkey_swap_preserves_buy_long_policy_with_short_on_same_subnet() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        // Open BOTH a short and a perpetual conviction-locked buy-long on the same subnet.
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
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            1_000 * RAO,
            400 * RAO,
            0,
        ));
        let (_, before_lock) =
            crate::BuyLongLockedCollateral::<Test>::get(netuid, alice()).unwrap();

        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &fresh()));

        // Perpetual policy must follow the buy-long lock (read before re-keying), and the
        // multi-position subnet must not double-debit/double-credit the aggregate.
        assert!(SubtensorModule::is_perpetual_lock(&fresh(), netuid));
        let (_, after_lock) = crate::BuyLongLockedCollateral::<Test>::get(netuid, fresh()).unwrap();
        assert_eq!(after_lock.locked_mass, before_lock.locked_mass);
        let agg = pallet_subtensor::HotkeyLock::<Test>::get(netuid, long_hotkey()).unwrap();
        assert_eq!(agg.locked_mass, after_lock.locked_mass);
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, long_hotkey()).is_none());
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            long_hotkey(),
            fresh()
        )));
        assert_invariants();
    });
}

#[test]
fn followup_7_dissolving_subnet_coldkey_swap_updates_locking_coldkeys() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            long_hotkey(),
            alice()
        )));

        // Flag subnet as dissolving, then perform coldkey swap alice -> fresh.
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_ok!(SubtensorModule::do_swap_coldkey(&alice(), &fresh()));

        assert!(
            pallet_subtensor::LockingColdkeys::<Test>::contains_key((
                netuid,
                long_hotkey(),
                fresh()
            )),
            "dissolving-subnet buy-long coldkey swap must add destination to LockingColdkeys"
        );
        assert!(
            !pallet_subtensor::LockingColdkeys::<Test>::contains_key((
                netuid,
                long_hotkey(),
                alice()
            )),
            "dissolving-subnet buy-long coldkey swap must remove old coldkey from LockingColdkeys"
        );
        assert_invariants();
    });
}

#[test]
fn followup_9_migrate_coldkey_locks_rejects_conflicting_mode_on_buy_long_only_subnet() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        // Alice has a buy-long-only perpetual lock (no ordinary `Lock` row).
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
        assert!(pallet_subtensor::Lock::<Test>::get((alice(), netuid, long_hotkey())).is_none());

        // Destination `fresh()` explicitly has decaying mode (`DecayingLock = true`),
        // conflicting with Alice's perpetual buy-long lock.
        pallet_subtensor::DecayingLock::<Test>::insert(fresh(), netuid, true);
        assert_ok!(SubtensorModule::allow_coldkey_swap_from(
            RuntimeOrigin::signed(fresh()),
            Some(alice()),
        ));

        assert_noop!(
            SubtensorModule::do_swap_coldkey(&alice(), &fresh()),
            pallet_subtensor::Error::<Test>::AccountRejectsLockedAlpha
        );
        assert_invariants();
    });
}
