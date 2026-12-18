#![allow(clippy::unwrap_used)]
use super::mock::*;
use crate::{Error, OwnedHotkeys, Owner, StakingHotkeys};
use frame_support::{assert_noop, assert_ok};
use sp_core::U256;

#[test]
fn ordinary_coldkey_can_own_a_protected_hotkey() {
    new_test_ext(1).execute_with(|| {
        let classical = U256::from(10);
        let protected_cold = U256::from(11);
        let protected_hot = U256::from(12);
        ProtectedOwnerAccounts::set(vec![protected_cold, protected_hot]);
        assert_ok!(SubtensorModule::try_associate_hotkey(
            RuntimeOrigin::signed(classical),
            protected_hot
        ));
        assert_eq!(Owner::<Test>::get(protected_hot), classical);
        assert_ok!(SubtensorModule::set_hotkey_owner(
            &protected_cold,
            &protected_hot
        ));
        assert_eq!(Owner::<Test>::get(protected_hot), protected_cold);
        // Ordinary ownership remains unchanged for ordinary accounts.
        let ordinary_hot = U256::from(13);
        assert_ok!(SubtensorModule::try_associate_hotkey(
            RuntimeOrigin::signed(classical),
            ordinary_hot
        ));
        assert_eq!(Owner::<Test>::get(ordinary_hot), classical);
    });
}

#[test]
fn hotkey_swap_can_claim_a_formerly_protected_destination() {
    new_test_ext(1).execute_with(|| {
        let cold = U256::from(20);
        let old_hot = U256::from(21);
        let protected_hot = U256::from(22);
        ProtectedOwnerAccounts::set(vec![protected_hot]);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &cold, &old_hot
        ));
        add_balance_to_coldkey_account(
            &cold,
            SubtensorModule::get_key_swap_cost() + ExistentialDeposit::get(),
        );
        // All-subnet swap: ownership no longer blocks claiming a formerly protected
        // destination hotkey.
        assert_ok!(SubtensorModule::do_swap_hotkey(
            RuntimeOrigin::signed(cold),
            &old_hot,
            &protected_hot,
            None,
            false,
        ));
        assert_eq!(Owner::<Test>::get(protected_hot), cold);
    });
}

#[test]
fn coldkey_swap_refuses_downgrade_before_moving_any_ownership() {
    new_test_ext(1).execute_with(|| {
        let protected_cold = U256::from(30);
        let protected_hot = U256::from(31);
        let classical = U256::from(32);
        ProtectedOwnerAccounts::set(vec![protected_cold, protected_hot]);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &protected_cold,
            &protected_hot
        ));
        add_balance_to_coldkey_account(
            &protected_cold,
            SubtensorModule::get_key_swap_cost() + ExistentialDeposit::get(),
        );
        crate::assert_noop_ignore_postinfo!(
            SubtensorModule::swap_coldkey(RuntimeOrigin::signed(protected_cold), classical),
            Error::<Test>::HotkeyOwnerPolicyViolation
        );
        for policy_import_mode in [
            crate::swap::swap_coldkey::ColdkeySwapPolicyImportMode::CurrentDestination,
            crate::swap::swap_coldkey::ColdkeySwapPolicyImportMode::Reject,
            crate::swap::swap_coldkey::ColdkeySwapPolicyImportMode::IgnoreDestinationBalance,
        ] {
            let (_, error) = SubtensorModule::do_announced_coldkey_swap(
                &protected_cold,
                &classical,
                policy_import_mode,
                false,
            )
            .unwrap_err();
            assert_eq!(error, Error::<Test>::HotkeyOwnerPolicyViolation.into());
        }
        assert_noop!(
            SubtensorModule::do_swap_coldkey(&protected_cold, &classical),
            Error::<Test>::HotkeyOwnerPolicyViolation
        );
        assert_eq!(Owner::<Test>::get(protected_hot), protected_cold);
        assert_eq!(
            OwnedHotkeys::<Test>::get(protected_cold),
            vec![protected_hot]
        );
        assert_eq!(
            StakingHotkeys::<Test>::get(protected_cold),
            vec![protected_hot]
        );
        assert!(OwnedHotkeys::<Test>::get(classical).is_empty());
        assert!(StakingHotkeys::<Test>::get(classical).is_empty());
    });
}

#[test]
fn ordinary_coldkey_can_recreate_a_retired_protected_hotkey() {
    new_test_ext(1).execute_with(|| {
        let classical = U256::from(40);
        let retired_hot = U256::from(41);
        ProtectedOwnerAccounts::set(vec![retired_hot]);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &classical,
            &retired_hot
        ));
        assert_eq!(Owner::<Test>::get(retired_hot), classical);
        assert_eq!(OwnedHotkeys::<Test>::get(classical), vec![retired_hot]);
    });
}
