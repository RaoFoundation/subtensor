#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use crate::{Attestation, Attestations, Error, Event, HoldReason, mock::*};
use frame_support::{
    assert_noop, assert_ok,
    traits::fungible::{Inspect, InspectHold},
};
use sp_runtime::TokenError;
use subtensor_runtime_common::{TaoBalance, Token};

#[test]
fn attest_update_and_revoke_conserve_hold() {
    new_test_ext().execute_with(|| {
        let attester = 1u64;
        let coldkey = 10u64;
        let initial_free = Balances::balance(&attester);
        let deposit = AttestationDeposit::get();
        let id1 = [1u8; 32];
        let id2 = [2u8; 32];

        assert_ok!(Personhood::attest(
            RuntimeOrigin::signed(attester),
            coldkey,
            id1,
            Some(100),
        ));
        assert_eq!(
            Attestations::<Test>::get(attester, coldkey),
            Some(Attestation {
                person_id: id1,
                expires_at: Some(100),
                deposit,
            })
        );
        assert_eq!(
            Balances::balance_on_hold(&HoldReason::Attestation.into(), &attester),
            deposit
        );
        assert_eq!(Balances::balance(&attester), initial_free - deposit);
        System::assert_last_event(
            Event::Attested {
                attester,
                coldkey,
                person_id: id1,
                expires_at: Some(100),
            }
            .into(),
        );

        // In-place update preserves the original hold without holding twice.
        assert_ok!(Personhood::attest(
            RuntimeOrigin::signed(attester),
            coldkey,
            id2,
            None,
        ));
        assert_eq!(
            Attestations::<Test>::get(attester, coldkey),
            Some(Attestation {
                person_id: id2,
                expires_at: None,
                deposit,
            })
        );
        assert_eq!(
            Balances::balance_on_hold(&HoldReason::Attestation.into(), &attester),
            deposit
        );
        assert_eq!(Balances::balance(&attester), initial_free - deposit);

        assert_ok!(Personhood::revoke(RuntimeOrigin::signed(attester), coldkey));
        assert!(Attestations::<Test>::get(attester, coldkey).is_none());
        assert_eq!(
            Balances::balance_on_hold(&HoldReason::Attestation.into(), &attester),
            TaoBalance::ZERO
        );
        assert_eq!(Balances::balance(&attester), initial_free);
        System::assert_last_event(
            Event::Revoked {
                attester,
                coldkey,
                person_id: id2,
            }
            .into(),
        );
    });
}

#[test]
fn unlink_returns_hold_to_attester_not_coldkey() {
    new_test_ext().execute_with(|| {
        let attester = 1u64;
        let coldkey = 10u64;
        let attester_initial = Balances::balance(&attester);
        let coldkey_initial = Balances::balance(&coldkey);
        let id = [3u8; 32];

        assert_ok!(Personhood::attest(
            RuntimeOrigin::signed(attester),
            coldkey,
            id,
            None,
        ));
        assert_ok!(Personhood::unlink(RuntimeOrigin::signed(coldkey), attester));

        assert!(Attestations::<Test>::get(attester, coldkey).is_none());
        assert_eq!(
            Balances::balance_on_hold(&HoldReason::Attestation.into(), &attester),
            TaoBalance::ZERO
        );
        assert_eq!(Balances::balance(&attester), attester_initial);
        assert_eq!(Balances::balance(&coldkey), coldkey_initial);
        System::assert_last_event(
            Event::Unlinked {
                attester,
                coldkey,
                person_id: id,
            }
            .into(),
        );
    });
}

#[test]
fn attesters_are_isolated_per_coldkey() {
    new_test_ext().execute_with(|| {
        let coldkey = 10u64;
        assert_ok!(Personhood::attest(
            RuntimeOrigin::signed(1),
            coldkey,
            [11u8; 32],
            None,
        ));
        assert_ok!(Personhood::attest(
            RuntimeOrigin::signed(2),
            coldkey,
            [22u8; 32],
            None,
        ));

        assert_ok!(Personhood::revoke(RuntimeOrigin::signed(1), coldkey));
        assert!(Attestations::<Test>::get(1, coldkey).is_none());
        assert_eq!(
            Attestations::<Test>::get(2, coldkey).map(|a| a.person_id),
            Some([22u8; 32])
        );
    });
}

#[test]
fn expiry_semantics_and_cleanup() {
    new_test_ext().execute_with(|| {
        let attester = 1u64;
        let coldkey = 10u64;
        let id = [4u8; 32];

        System::set_block_number(10);
        assert_noop!(
            Personhood::attest(RuntimeOrigin::signed(attester), coldkey, id, Some(10)),
            Error::<Test>::InvalidExpiry
        );
        assert_noop!(
            Personhood::attest(RuntimeOrigin::signed(attester), coldkey, id, Some(9)),
            Error::<Test>::InvalidExpiry
        );

        assert_ok!(Personhood::attest(
            RuntimeOrigin::signed(attester),
            coldkey,
            id,
            Some(15),
        ));
        assert_eq!(
            Personhood::get_attestation_status(&attester, &coldkey),
            Some((true, id, Some(15)))
        );

        // Expiry is inclusive (`now <= expires_at`).
        System::set_block_number(15);
        assert_eq!(
            Personhood::get_attestation_status(&attester, &coldkey),
            Some((true, id, Some(15)))
        );

        System::set_block_number(16);
        assert_eq!(
            Personhood::get_attestation_status(&attester, &coldkey),
            Some((false, id, Some(15)))
        );

        // Expired rows remain revocable so the attester reclaims the hold.
        assert_ok!(Personhood::revoke(RuntimeOrigin::signed(attester), coldkey));
        assert!(Attestations::<Test>::get(attester, coldkey).is_none());
        assert_eq!(
            Balances::balance_on_hold(&HoldReason::Attestation.into(), &attester),
            TaoBalance::ZERO
        );
    });
}

#[test]
fn error_paths_are_noop() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Personhood::attest(RuntimeOrigin::signed(1), 10, [0u8; 32], None),
            Error::<Test>::InvalidPersonId
        );
        assert_noop!(
            Personhood::revoke(RuntimeOrigin::signed(1), 10),
            Error::<Test>::AttestationNotFound
        );
        assert_noop!(
            Personhood::unlink(RuntimeOrigin::signed(10), 1),
            Error::<Test>::AttestationNotFound
        );
        // Unfunded attester cannot post hold.
        assert_noop!(
            Personhood::attest(RuntimeOrigin::signed(99), 10, [5u8; 32], None),
            TokenError::FundsUnavailable
        );
        assert!(Attestations::<Test>::get(99, 10).is_none());
    });
}
