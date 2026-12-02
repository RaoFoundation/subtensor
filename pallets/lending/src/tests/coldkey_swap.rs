//! The coldkey-swap hooks: a holder's shorts move to the new coldkey atomically (spec
//! section 11).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok, weights::WeightMeter};
use pallet_subtensor::LendingInterface;
use sp_core::U256;

use super::{mock::*, setup::*};
use crate::{Due, Error, Event, Expiries, HolderPositions, TotalPositions, WeightInfo};

fn fresh() -> U256 {
    U256::from(77_001)
}

fn swap(old: &U256, new: &U256) -> frame_support::weights::Weight {
    <Lending as LendingInterface<U256>>::on_coldkey_swap(old, new)
}

fn destination_ok(old: &U256, new: &U256) -> bool {
    <Lending as LendingInterface<U256>>::coldkey_swap_destination_ok(old, new)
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

        assert_eq!(weight, <() as WeightInfo>::rekey_positions(2));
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
            assert!(Due::<Test>::contains_key(
                pos.charge_at,
                (Side::Short, netuid, fresh())
            ));
            assert!(!Due::<Test>::contains_key(
                pos.charge_at,
                (Side::Short, netuid, alice())
            ));
            let opened = pos.opened_at.to_be_bytes();
            assert!(Expiries::<Test>::contains_key((
                Side::Short,
                opened,
                netuid,
                fresh()
            )));
            assert!(!Expiries::<Test>::contains_key((
                Side::Short,
                opened,
                netuid,
                alice()
            )));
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
fn the_new_key_is_charged_tops_up_and_closes_the_moved_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        swap(&alice(), &fresh());
        fund(&fresh(), 10 * RAO);
        // The charge runs on the grid of the opening block, under the new key.
        System::reset_events();
        run_lending_to(1_801);
        let interest = flat_interest(&opened, netuid, 2_000, 1_800).owed;
        assert_eq!(
            lending_events(),
            vec![Event::InterestCharged {
                who: fresh(),
                netuid,
                burned: interest,
                rate_bps: 2_000,
            }]
        );
        // The old key has no short; the new one tops it up and closes it.
        assert_noop!(
            Lending::add_collateral(RuntimeOrigin::signed(alice()), netuid, RAO),
            Error::<Test>::NoPosition
        );
        assert_noop!(
            Lending::close_short(RuntimeOrigin::signed(alice()), netuid, u64::MAX),
            Error::<Test>::NoPosition
        );
        assert_ok!(Lending::add_collateral(
            RuntimeOrigin::signed(fresh()),
            netuid,
            RAO
        ));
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

#[test]
fn a_destination_with_shorts_of_its_own_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let other = another_subnet(1);
        open_standard(alice(), netuid);
        open_standard(bob(), other);
        // Each holds a short: the two sets cannot be merged, even on different subnets.
        assert!(!destination_ok(&alice(), &bob()));
        assert!(!destination_ok(&bob(), &alice()));
        // A source or a destination with none is fine, and so is a swap onto itself.
        assert!(destination_ok(&alice(), &fresh()));
        assert!(destination_ok(&fresh(), &alice()));
        assert!(destination_ok(&carol(), &dave()));
        assert!(destination_ok(&alice(), &alice()));

        // The subtensor swap refuses it and moves nothing.
        assert_noop!(
            SubtensorModule::do_swap_coldkey(&alice(), &bob()),
            pallet_subtensor::Error::<Test>::ColdkeySwapDestinationHasLendingPositions
        );
        // A hook called without the check moves nothing either.
        System::reset_events();
        assert_eq!(
            swap(&alice(), &bob()),
            <() as WeightInfo>::coldkey_swap_destination_ok()
        );
        assert!(lending_events().is_empty());
        assert!(position(alice(), netuid).is_some());
        assert!(position(bob(), other).is_some());
        assert_invariants();
    });
}

#[test]
fn the_subtensor_coldkey_swap_moves_the_shorts_with_the_balance() {
    new_test_ext().execute_with(|| {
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
fn the_position_limit_is_enforced_at_open_and_never_refuses_a_swap() {
    new_test_ext().execute_with(|| {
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
            <() as WeightInfo>::rekey_positions(MAX_POSITIONS_PER_HOLDER)
        );
        assert_eq!(
            HolderPositions::<Test>::get(fresh()).len(),
            MAX_POSITIONS_PER_HOLDER as usize
        );
        // The bound the swap declares covers it.
        assert_eq!(
            <Lending as LendingInterface<U256>>::coldkey_swap_weight(),
            <() as WeightInfo>::coldkey_swap_destination_ok().saturating_add(
                <() as WeightInfo>::rekey_positions(MAX_POSITIONS_PER_HOLDER)
            )
        );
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
            nothing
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
fn a_short_moved_during_a_dissolution_is_settled_once_under_the_new_key() {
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
        assert_ok!(Lending::set_work_budgets(
            RuntimeOrigin::root(),
            crate::params::WorkBudgets {
                settlement_batch_size: 2,
                ..crate::WorkBudgetsStore::<Test>::get()
            }
        ));
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        let mut meter = WeightMeter::new();
        assert!(!Lending::settle_at_dissolution(netuid, &mut meter));
        // Between two steps, every short that is still open changes hands.
        let open: Vec<U256> = holders
            .iter()
            .copied()
            .filter(|who| position(*who, netuid).is_some())
            .collect();
        assert_eq!(open.len(), 4);
        for (index, who) in open.iter().enumerate() {
            swap(who, &U256::from(88_000 + index as u64));
        }
        let mut steps = 0;
        while !Lending::settle_at_dissolution(netuid, &mut meter) {
            steps += 1;
            assert!(steps < 10);
        }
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
