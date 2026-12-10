#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use super::mock::*;
use crate::*;
use frame_support::{BoundedVec, assert_noop, assert_ok};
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
            Error::<Test>::UnsupportedKeyAlgorithm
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

fn send_from_recovered_h160(source: sp_core::H160) {
    let mapped = <Test as Config>::EvmAddressMapping::into_account_id(source);
    let target = sp_core::H160::repeat_byte(99);
    let destination = <Test as Config>::EvmAddressMapping::into_account_id(target);
    assert_ok!(Balances::force_set_balance(
        RuntimeOrigin::root(),
        mapped.clone(),
        1_000_000_000_000
    ));
    let before = Balances::free_balance(&destination);
    assert_ok!(PqKeys::evm_call(
        RuntimeOrigin::signed(mapped),
        source,
        target,
        vec![],
        1_000_000_000u64.into(),
        21_000,
        1_000_000_000u64.into(),
        None,
        vec![]
    ));
    assert_eq!(
        Balances::free_balance(&destination),
        before.saturating_add(1)
    );
}

// PROTECTED_REGRESSION: a missing H160 mirror link cannot strand EVM funds by consuming the native commitment alone; changes require explicit human approval.
#[test]
fn legacy_incomplete_h160_indexes_repair_before_reveal_and_rotation() {
    use frame_support::traits::{Hooks, StorageVersion};
    new_test_ext().execute_with(|| {
        let h160 = sp_core::H160::repeat_byte(17);
        let account = <Test as Config>::EvmAddressMapping::into_account_id(h160);
        let (_, _, initial) = rolling(&[17; 32], 0);
        let public = ml_dsa_65_public_from_seed(&[18; 32]);
        let final_commitment = key_commitment(KeyAlg::MlDsa65, &public);
        assert_ok!(PqKeys::do_bind_h160_commitment(h160, initial));
        PqCommitmentH160OfAccount::<Test>::remove(&account);
        StorageVersion::new(0).put::<PqKeys>();
        PqKeys::on_runtime_upgrade();
        assert_noop!(
            PqKeys::commit_p384_rotation(&account, final_commitment),
            Error::<Test>::UnboundH160
        );
        assert_eq!(PqCommitmentOf::<Test>::get(&account), Some(initial));
        assert_eq!(PqCommitmentOfH160::<Test>::get(h160), Some(initial));
        PqKeys::on_initialize(1);
        assert_eq!(StorageVersion::get::<PqKeys>(), StorageVersion::new(1));
        assert_eq!(PqCommitmentH160OfAccount::<Test>::get(&account), Some(h160));
        assert_ok!(PqKeys::commit_p384_rotation(&account, final_commitment));
        PqCommitmentAccountOfH160::<Test>::remove(h160);
        assert_noop!(
            PqKeys::reveal_committed_ml_dsa(&account, public.to_vec().try_into().unwrap()),
            Error::<Test>::UnboundH160
        );
        assert_eq!(
            PqCommitmentOf::<Test>::get(&account),
            Some(final_commitment)
        );
        assert_eq!(
            PqCommitmentOfH160::<Test>::get(h160),
            Some(final_commitment)
        );
        assert_ok!(PqKeys::do_bind_h160_commitment(h160, final_commitment));
        assert_ok!(PqKeys::reveal_committed_ml_dsa(
            &account,
            public.to_vec().try_into().unwrap()
        ));
        assert_eq!(
            PqKeyOfH160::<Test>::get(h160).unwrap().public.as_slice(),
            public
        );
        assert_eq!(
            PqKeyOf::<Test>::get(&account).unwrap().public.as_slice(),
            public
        );
        send_from_recovered_h160(h160);
    });
}

// PROTECTED_REGRESSION: a historic native-only ML-DSA reveal must restore the matching H160 signing key; changes require explicit human approval.
#[test]
fn migration_finishes_historic_one_sided_h160_reveal() {
    use frame_support::traits::{Hooks, StorageVersion};
    new_test_ext().execute_with(|| {
        let address = sp_core::H160::repeat_byte(23);
        let account = <Test as Config>::EvmAddressMapping::into_account_id(address);
        let public = ml_dsa_65_public_from_seed(&[93; 32]);
        let commitment = key_commitment(KeyAlg::MlDsa65, &public);
        assert_ok!(PqKeys::do_bind_h160_commitment(address, commitment));
        PqCommitmentH160OfAccount::<Test>::remove(&account);
        PqCommitmentOf::<Test>::remove(&account);
        let bound = PqPublicKey::<Test> {
            scheme: PqScheme::MlDsa65,
            public: public.to_vec().try_into().unwrap(),
        };
        PqKeyOf::<Test>::insert(&account, &bound);
        StorageVersion::new(0).put::<PqKeys>();
        PqKeys::on_runtime_upgrade();
        PqKeys::on_initialize(1);
        assert_eq!(
            PqKeyOfH160::<Test>::get(address).unwrap().public.as_slice(),
            public
        );
        assert!(!PqCommitmentOfH160::<Test>::contains_key(address));
        assert!(!PqCommitmentAccountOfH160::<Test>::contains_key(address));
        assert!(!PqCommitmentH160OfAccount::<Test>::contains_key(&account));
        send_from_recovered_h160(address);
    });
}

#[test]
fn legacy_commitment_indexes_resume_on_the_next_block() {
    use frame_support::traits::{Hooks, StorageVersion};
    new_test_ext().execute_with(|| {
        let (_, _, initial) = rolling(&[9; 32], 0);
        for n in 1..=18 {
            let h160 = sp_core::H160::repeat_byte(n);
            let account = <Test as Config>::EvmAddressMapping::into_account_id(h160);
            assert_ok!(PqKeys::do_bind_h160_commitment(h160, initial));
            PqCommitmentH160OfAccount::<Test>::remove(&account);
        }
        StorageVersion::new(0).put::<PqKeys>();
        PqKeys::on_runtime_upgrade();
        PqKeys::on_initialize(1);
        assert_eq!(StorageVersion::get::<PqKeys>(), StorageVersion::new(1));
        assert!(CommitmentIndexRepair::<Test>::exists());
        assert_eq!(PqCommitmentH160OfAccount::<Test>::iter_keys().count(), 16);
        PqKeys::on_runtime_upgrade();
        PqKeys::on_initialize(2);
        assert_eq!(StorageVersion::get::<PqKeys>(), StorageVersion::new(1));
        assert_eq!(PqCommitmentH160OfAccount::<Test>::iter_keys().count(), 18);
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

// Freezing ECC stops P-384 rolling (v4 and v7) signing while allowing P-384 accounts to escape
// to ML-DSA-65 or SLH-DSA-SHAKE-128s via ZK seed/mini-secret proof migration.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn frozen_commitment_accounts_block_p384_and_allow_zk_escape_to_pq() {
    new_test_ext().execute_with(|| {
        let owner = AccountId32::new([11; 32]);
        let (secret, public, commitment) = rolling(&[12; 32], 0);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(owner.clone()),
            commitment
        ));
        EcFrozen::<Test>::put(true);
        let (_, signature, next) = signed(&[12; 32], 0, b"frozen");
        assert!(!PqKeys::verify_p384_signature(
            &owner, &public, &signature, b"frozen", next
        ));
        let ml_pub = ml_dsa_65_public_from_seed(&[14; 32]);
        let ml_commitment = key_commitment(KeyAlg::MlDsa65, &ml_pub);
        let transition_sig = sign_p384_rolling_transition(
            &secret,
            b"frozen",
            ml_commitment.alg as u8,
            &ml_commitment.hash,
        )
        .expect("transition signature");
        assert!(!PqKeys::verify_p384_transition_signature(
            &owner,
            &public,
            &transition_sig,
            b"frozen",
            ml_commitment
        ));
        assert_noop!(
            PqKeys::commit_p384_rotation(&owner, ml_commitment),
            Error::<Test>::EcFrozen
        );
        assert!(!PqKeys::is_ec_allowed(&owner));
        assert_noop!(
            PqKeys::bind_with_commitment(RuntimeOrigin::signed(account(2)), commitment),
            Error::<Test>::EcFrozen
        );
        // New P-384 migrations are also rejected while frozen.
        let fresh = AccountId32::new([19; 32]);
        let valid_proof = BoundedVec::try_from(b"valid mock migration proof".to_vec()).unwrap();
        assert_noop!(
            PqKeys::migrate_with_commitment(
                RuntimeOrigin::none(),
                fresh,
                commitment,
                valid_proof.clone()
            ),
            Error::<Test>::EcFrozen
        );

        // Escape hatch: frozen P384Rolling account re-binds to an ML-DSA-65 commitment via migrate_with_seed_commitment.
        let before_sufficients = frame_system::Account::<Test>::get(&owner).sufficients;
        assert_ok!(PqKeys::migrate_with_seed_commitment(
            RuntimeOrigin::none(),
            owner.clone(),
            SeedStatement::LedgerEd25519Bip32,
            ml_commitment,
            valid_proof.clone(),
        ));
        assert_eq!(PqCommitmentOf::<Test>::get(&owner), Some(ml_commitment));
        assert_eq!(
            frame_system::Account::<Test>::get(&owner).sufficients,
            before_sufficients
        );

        // Escape hatch: another frozen P384Rolling account migrates in place to a HashedAccounts V1 rotating wallet via migrate_with_seed_proof.
        let rotating_owner = AccountId32::new([21; 32]);
        EcFrozen::<Test>::put(false);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(rotating_owner.clone()),
            commitment
        ));
        EcFrozen::<Test>::put(true);
        let rotating_desc = subtensor_hashed::Descriptor {
            version: subtensor_hashed::VERSION,
            scheme: subtensor_hashed::Scheme::Sr25519,
            initial_commitment: [22u8; 32],
        };
        assert_ok!(PqKeys::migrate_with_seed_proof(
            RuntimeOrigin::none(),
            rotating_owner.clone(),
            SeedStatement::LedgerEd25519Bip32,
            rotating_desc,
            valid_proof,
        ));
        assert!(PqCommitmentOf::<Test>::get(&rotating_owner).is_none());
        assert!(MigratedAccounts::<Test>::contains_key(&rotating_owner));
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

// PROTECTED_REGRESSION: an unsupported ML-DSA-44 commitment cannot lock out the owner's valid migration; changes require explicit human approval.
#[test]
fn unsupported_commitment_leaves_the_owner_free_to_migrate_and_reveal() {
    new_test_ext().execute_with(|| {
        let owner = account(4);
        let unsupported = key_commitment(KeyAlg::MlDsa44, &ml_dsa_44_public_from_seed(&[41; 32]));
        let proof: BoundedVec<_, _> = b"valid mock migration proof".to_vec().try_into().unwrap();
        assert_noop!(
            PqKeys::migrate_with_commitment(
                RuntimeOrigin::none(),
                owner.clone(),
                unsupported,
                proof.clone()
            ),
            Error::<Test>::UnsupportedKeyAlgorithm
        );
        assert!(!PqKeys::is_bound(&owner));
        let descriptor = subtensor_hashed::Descriptor {
            version: 1,
            scheme: subtensor_hashed::Scheme::Sr25519,
            initial_commitment: [8; 32],
        };
        let journal =
            MigrationProofJournal::for_commitment(owner.clone().into(), unsupported, [0; 32])
                .to_bytes();
        let rotating =
            MigrationProofJournal::for_hashed_v1(owner.clone().into(), &descriptor, [0; 32])
                .to_bytes();
        assert_eq!(journal[33], PQ_SCHEME_ML_DSA_44);
        assert_ne!(journal[33], rotating[33]);
        let public = ml_dsa_65_public_from_seed(&[42; 32]);
        assert_ok!(PqKeys::migrate_with_commitment(
            RuntimeOrigin::none(),
            owner.clone(),
            key_commitment(KeyAlg::MlDsa65, &public),
            proof
        ));
        assert_ok!(PqKeys::reveal_committed_ml_dsa(
            &owner,
            public.to_vec().try_into().unwrap()
        ));
        assert_eq!(
            PqKeyOf::<Test>::get(&owner).unwrap().public.as_slice(),
            public
        );
    });
}

#[test]
fn zero_commitments_are_rejected_and_mldsa44_uses_non_colliding_protocol_tag() {
    use crate::{KEY_ALG_HASHED_V1_SR25519, PQ_SCHEME_ML_DSA_44};

    // #30: KeyAlg::MlDsa44 maps to PQ_SCHEME_ML_DSA_44 (5), never colliding with HashedV1 Sr25519 (3).
    assert_eq!(KeyAlg::P384Rolling.protocol_byte(), 0);
    assert_eq!(KeyAlg::MlDsa65.protocol_byte(), 1);
    assert_eq!(KeyAlg::SlhDsaShake128s.protocol_byte(), 2);
    assert_eq!(KeyAlg::MlDsa44.protocol_byte(), PQ_SCHEME_ML_DSA_44);
    assert_ne!(KeyAlg::MlDsa44.protocol_byte(), KEY_ALG_HASHED_V1_SR25519);
    assert_eq!(KeyAlg::from_byte(KEY_ALG_HASHED_V1_SR25519), None);
    assert_eq!(
        KeyAlg::from_byte(PQ_SCHEME_ML_DSA_44),
        Some(KeyAlg::MlDsa44)
    );

    let sample = [0x44u8; 32];
    let mut expected_preimage = Vec::new();
    expected_preimage.extend_from_slice(crate::KEY_COMMITMENT_DOMAIN);
    expected_preimage.push(PQ_SCHEME_ML_DSA_44);
    expected_preimage.extend_from_slice(&sample);
    assert_eq!(
        key_commitment(KeyAlg::MlDsa44, &sample).hash,
        sp_core::H256(sp_io::hashing::blake2_256(&expected_preimage))
    );

    // #13: Zero commitments are rejected across binding, rolling, transition, and readiness checks.
    new_test_ext().execute_with(|| {
        let owner = account(88);
        let zero_ml = KeyCommitment {
            alg: KeyAlg::MlDsa65,
            hash: sp_core::H256::zero(),
        };
        let zero_p384 = KeyCommitment {
            alg: KeyAlg::P384Rolling,
            hash: sp_core::H256::zero(),
        };
        assert!(!supported_commitment(&zero_ml));
        assert!(!supported_commitment(&zero_p384));
        assert_noop!(
            PqKeys::bind_with_commitment(RuntimeOrigin::signed(owner.clone()), zero_ml),
            Error::<Test>::UnsupportedKeyAlgorithm
        );
        assert_noop!(
            PqKeys::bind_with_commitment(RuntimeOrigin::signed(owner.clone()), zero_p384),
            Error::<Test>::UnsupportedKeyAlgorithm
        );

        // Even if corrupted storage held a zero MlDsa65 commitment, it does not satisfy freeze readiness.
        PqCommitmentOf::<Test>::insert(&owner, zero_ml);
        assert!(!PqKeys::is_non_ecc_pq_bound(&owner));
        PqCommitmentOf::<Test>::remove(&owner);

        // P-384 rotation and transition reject a zero successor commitment.
        let secret = derive_p384_scalar(&[77; 32], 0).unwrap();
        let pub0 = p384_public_from_scalar(&secret);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(owner.clone()),
            key_commitment(KeyAlg::P384Rolling, &pub0),
        ));
        let sig_zero = sign_p384_rolling(&secret, b"payload", &sp_core::H256::zero()).unwrap();
        assert!(!PqKeys::verify_p384_signature(
            &owner,
            &pub0,
            &sig_zero,
            b"payload",
            sp_core::H256::zero(),
        ));
        let sig_trans_zero = sign_p384_rolling_transition(
            &secret,
            b"payload",
            KeyAlg::MlDsa65.protocol_byte(),
            &sp_core::H256::zero(),
        )
        .unwrap();
        assert!(!PqKeys::verify_p384_transition_signature(
            &owner,
            &pub0,
            &sig_trans_zero,
            b"payload",
            zero_ml,
        ));
    });
}
