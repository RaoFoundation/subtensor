#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use super::mock::*;
use crate::*;
use frame_support::{assert_noop, assert_ok};
use pallet_evm::AddressMapping;
use sp_core::H256;
use sp_runtime::AccountId32;

fn rolling(seed: &[u8; 32], index: u32) -> (p384::SecretKey, [u8; 49], KeyCommitment) {
    let secret = derive_p384_scalar(seed, index).expect("scalar");
    let public = p384_public_from_scalar(&secret);
    (secret, public, key_commitment(KeyAlg::P384Rolling, &public))
}

fn signed(seed: &[u8; 32], index: u32, payload: &[u8]) -> ([u8; 49], [u8; 96], H256) {
    let (secret, public, _) = rolling(seed, index);
    let (_, _, next) = rolling(seed, index.checked_add(1).expect("next index"));
    let signature = sign_p384_rolling(&secret, payload, &next.hash).expect("signature");
    (public, signature, next.hash)
}

#[test]
fn p384_commitments_rotate_and_reject_old_or_substituted_authorizations() {
    new_test_ext().execute_with(|| {
        let account = account(1);
        let (_, _, commitment) = rolling(&[7; 32], 0);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(account.clone()),
            commitment
        ));
        assert!(!PqKeys::is_ec_allowed(&account));
        for index in 0..3 {
            let (public, signature, next) = signed(&[7; 32], index, b"full payload");
            assert!(PqKeys::verify_p384_signature(
                &account,
                &public,
                &signature,
                b"full payload",
                next
            ));
            assert!(!PqKeys::verify_p384_signature(
                &account, &public, &signature, b"other", next
            ));
            let mut wrong = signature;
            wrong[0] ^= 1;
            assert!(!PqKeys::verify_p384_signature(
                &account,
                &public,
                &wrong,
                b"full payload",
                next
            ));
            let (_, wrong_public, _) = rolling(&[8; 32], index);
            assert!(!PqKeys::verify_p384_signature(
                &account,
                &wrong_public,
                &signature,
                b"full payload",
                next
            ));
            let current_hash = PqCommitmentOf::<Test>::get(&account).unwrap().hash;
            assert!(!PqKeys::verify_p384_signature(
                &account,
                &public,
                &signature,
                b"full payload",
                current_hash
            ));
            let (requires, provides) = PqKeys::rolling_transaction_tags(&account, next);
            assert_ne!(requires, provides);
            assert_ok!(PqKeys::commit_p384_rotation(
                &account,
                KeyCommitment {
                    alg: KeyAlg::P384Rolling,
                    hash: next,
                }
            ));
            assert_eq!(PqCommitmentOf::<Test>::get(&account).unwrap().hash, next);
            assert!(!PqKeys::verify_p384_signature(
                &account,
                &public,
                &signature,
                b"full payload",
                next
            ));
        }
    });
}

#[test]
fn committed_ml_dsa_migration_reveals_through_generic_journal() {
    new_test_ext().execute_with(|| {
        let account = account(4);
        let public = ml_dsa_65_public_from_seed(&[13; 32]);
        let commitment = key_commitment(KeyAlg::MlDsa65, &public);
        assert_ok!(PqKeys::migrate_with_commitment(
            RuntimeOrigin::none(),
            account.clone(),
            commitment,
            b"valid mock migration proof".to_vec().try_into().unwrap()
        ));
        assert!(PqCommitmentOf::<Test>::contains_key(&account));
        assert!(!PqKeyOf::<Test>::contains_key(&account));
        assert_ok!(PqKeys::reveal_committed_ml_dsa(
            &account,
            public.to_vec().try_into().unwrap()
        ));
        assert_eq!(
            PqKeyOf::<Test>::get(&account).unwrap().public.as_slice(),
            public
        );
    });
}

#[test]
fn reserved_commitments_fail_on_all_public_bind_paths() {
    new_test_ext().execute_with(|| {
        let commitment = KeyCommitment {
            alg: KeyAlg::SlhDsaShake128s,
            hash: H256::zero(),
        };
        assert_noop!(
            PqKeys::bind_with_commitment(RuntimeOrigin::signed(account(1)), commitment),
            Error::<Test>::UnsupportedKeyAlgorithm
        );
        assert_noop!(
            PqKeys::migrate_with_commitment(
                RuntimeOrigin::none(),
                account(1),
                commitment,
                b"valid mock migration proof".to_vec().try_into().unwrap()
            ),
            Error::<Test>::InvalidMigrationProof
        );
        let h160 = sp_core::H160::repeat_byte(1);
        assert_noop!(
            PqKeys::do_bind_h160_commitment(h160, commitment),
            Error::<Test>::UnsupportedKeyAlgorithm
        );
    });
}

#[test]
fn ml_dsa_commitment_reveal_requires_exact_key_and_signature() {
    new_test_ext().execute_with(|| {
        let account = account(2);
        let public = ml_dsa_65_public_from_seed(&[3; 32]);
        let commitment = key_commitment(KeyAlg::MlDsa65, &public);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(account.clone()),
            commitment
        ));
        let signature =
            sign_ml_dsa_65(&[3; 32], b"payload", PQ_TRANSACTION_CONTEXT, &[4; 32]).unwrap();
        assert!(PqKeys::verify_reveal_signature(
            &account, &public, &signature, b"payload"
        ));
        let wrong = ml_dsa_65_public_from_seed(&[4; 32]);
        assert!(!PqKeys::verify_reveal_signature(
            &account, &wrong, &signature, b"payload"
        ));
        assert_ok!(PqKeys::reveal_committed_ml_dsa(
            &account,
            public.to_vec().try_into().unwrap()
        ));
        assert_eq!(
            PqKeyOf::<Test>::get(&account).unwrap().public.as_slice(),
            public
        );
        assert!(!PqCommitmentOf::<Test>::contains_key(&account));
        assert!(PqKeys::verify_account_signature(
            &account,
            PqScheme::MlDsa65,
            &signature,
            b"payload"
        ));
        assert_noop!(
            PqKeys::reveal_committed_ml_dsa(&account, public.to_vec().try_into().unwrap()),
            Error::<Test>::RevealAlreadyBound
        );
    });
}

#[test]
fn h160_commitment_mirrors_rotation_and_reveal() {
    new_test_ext().execute_with(|| {
        let h160 = sp_core::H160::repeat_byte(9);
        let account = <Test as Config>::EvmAddressMapping::into_account_id(h160);
        let (secret, public, commitment) = rolling(&[8; 32], 0);
        assert_ok!(PqKeys::do_bind_h160_commitment(h160, commitment));
        assert!(!PqKeys::ethereum_tx_allowed(&h160));
        let (_, _, next) = rolling(&[8; 32], 1);
        let signature = sign_p384_rolling(&secret, b"call", &next.hash).unwrap();
        assert!(PqKeys::verify_p384_signature(
            &account, &public, &signature, b"call", next.hash
        ));
        assert_ok!(PqKeys::commit_p384_rotation(&account, next));
        assert_eq!(
            PqCommitmentOfH160::<Test>::get(h160).unwrap().hash,
            next.hash
        );
        assert_eq!(PqCommitmentH160OfAccount::<Test>::get(&account), Some(h160));

        let other = sp_core::H160::repeat_byte(10);
        let other_account = <Test as Config>::EvmAddressMapping::into_account_id(other);
        let ml_public = ml_dsa_65_public_from_seed(&[9; 32]);
        assert_ok!(PqKeys::do_bind_h160_commitment(
            other,
            key_commitment(KeyAlg::MlDsa65, &ml_public)
        ));
        assert_ok!(PqKeys::reveal_committed_ml_dsa(
            &other_account,
            ml_public.to_vec().try_into().unwrap()
        ));
        assert_eq!(
            PqKeyOfH160::<Test>::get(other).unwrap().public.as_slice(),
            ml_public
        );
        assert!(!PqCommitmentOfH160::<Test>::contains_key(other));
        assert_eq!(PqCommitmentH160OfAccount::<Test>::get(&other_account), None);
        assert_eq!(PqCommitmentAccountOfH160::<Test>::get(other), None);
    });
}

#[test]
fn p384_rolling_can_transition_to_ml_dsa_commitment_and_emit_distinct_events() {
    new_test_ext().execute_with(|| {
        let h160 = sp_core::H160::repeat_byte(0x44);
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id(h160);
        let (secret, public, initial) = rolling(&[44; 32], 0);
        assert_ok!(PqKeys::do_bind_h160_commitment(h160, initial));
        System::assert_has_event(RuntimeEvent::PqKeys(Event::PqCommitmentBound {
            account: mapped.clone(),
            commitment: initial,
        }));
        System::assert_last_event(RuntimeEvent::PqKeys(Event::PqH160CommitmentBound {
            address: h160,
            account: mapped.clone(),
            commitment: initial,
        }));

        let ml_public = ml_dsa_65_public_from_seed(&[45; 32]);
        let next_ml = key_commitment(KeyAlg::MlDsa65, &ml_public);
        let sig =
            sign_p384_rolling_transition(&secret, b"upgrade", next_ml.alg as u8, &next_ml.hash)
                .expect("transition signature");
        assert!(PqKeys::verify_p384_transition_signature(
            &mapped, &public, &sig, b"upgrade", next_ml
        ));
        // Variant-4 rolling signature cannot verify under variant-7 transition domain.
        let legacy_sig =
            sign_p384_rolling(&secret, b"upgrade", &next_ml.hash).expect("rolling sig");
        assert!(!PqKeys::verify_p384_transition_signature(
            &mapped,
            &public,
            &legacy_sig,
            b"upgrade",
            next_ml
        ));
        // Unsupported target algorithm is rejected.
        let unsupported = KeyCommitment {
            alg: KeyAlg::SlhDsaShake128s,
            hash: next_ml.hash,
        };
        assert_noop!(
            PqKeys::commit_p384_rotation(&mapped, unsupported),
            Error::<Test>::UnsupportedKeyAlgorithm
        );

        assert_ok!(PqKeys::commit_p384_rotation(&mapped, next_ml));
        assert_eq!(PqCommitmentOf::<Test>::get(&mapped), Some(next_ml));
        assert_eq!(PqCommitmentOfH160::<Test>::get(h160), Some(next_ml));

        // Now reveal the transitioned ML-DSA-65 key.
        assert_ok!(PqKeys::reveal_committed_ml_dsa(
            &mapped,
            ml_public.to_vec().try_into().unwrap()
        ));
        assert_eq!(
            PqKeyOf::<Test>::get(&mapped).unwrap().public.as_slice(),
            ml_public
        );
        assert_eq!(
            PqKeyOfH160::<Test>::get(h160).unwrap().public.as_slice(),
            ml_public
        );
        assert_eq!(PqCommitmentH160OfAccount::<Test>::get(&mapped), None);
        assert_eq!(PqCommitmentAccountOfH160::<Test>::get(h160), None);
        System::assert_has_event(RuntimeEvent::PqKeys(Event::PqKeyRevealed {
            account: mapped.clone(),
            scheme: PqScheme::MlDsa65,
        }));
        System::assert_last_event(RuntimeEvent::PqKeys(Event::PqH160KeyRevealed {
            address: h160,
            account: mapped,
            scheme: PqScheme::MlDsa65,
        }));
    });
}

#[test]
fn frozen_commitment_accounts_still_verify_pq() {
    new_test_ext().execute_with(|| {
        let owner = AccountId32::new([11; 32]);
        let (_, public, commitment) = rolling(&[12; 32], 0);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(owner.clone()),
            commitment
        ));
        EcFrozen::<Test>::put(true);
        let (_, signature, next) = signed(&[12; 32], 0, b"frozen");
        assert!(PqKeys::verify_p384_signature(
            &owner, &public, &signature, b"frozen", next
        ));
        assert!(!PqKeys::is_ec_allowed(&owner));
        assert_noop!(
            PqKeys::bind_with_commitment(RuntimeOrigin::signed(account(2)), commitment),
            Error::<Test>::EcFrozen
        );
    });
}

#[cfg(feature = "risc0-verifier")]
#[test]
fn risc0_verifies_real_p384_commitment_receipt_and_rejects_tampering() {
    let receipt = include_bytes!("fixtures/r0-p384-rolling-succinct.borsh");
    let public = include_bytes!("fixtures/r0-p384-rolling-pq-public.bin");
    let journal = include_bytes!("fixtures/r0-p384-rolling-journal.bin");
    assert_eq!(public.len(), 49);
    let expected = MigrationProofJournal::for_commitment(
        journal[..32].try_into().unwrap(),
        key_commitment(KeyAlg::P384Rolling, public),
        journal[66..].try_into().unwrap(),
    );
    assert_eq!(expected.to_bytes(), *journal);
    assert!(Risc0Verifier::verify(journal, receipt));
    let mut tampered = *journal;
    tampered[66] ^= 1;
    assert!(!Risc0Verifier::verify(&tampered, receipt));
}
