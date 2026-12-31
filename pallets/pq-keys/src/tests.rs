#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use super::mock::*;
use crate::*;
use codec::Encode;
use frame_support::{assert_noop, assert_ok, dispatch::DispatchInfo};
#[cfg(not(feature = "runtime-benchmarks"))]
use frame_support::{pallet_prelude::ValidateUnsigned, traits::OnInitialize};
#[cfg(not(feature = "runtime-benchmarks"))]
use sp_runtime::traits::Dispatchable;
use sp_runtime::{
    AccountId32,
    traits::{TransactionExtension, TxBaseImplication},
    transaction_validity::{InvalidTransaction, TransactionSource},
};
use subtensor_pq_consensus::PqConsensusScheme as _;

fn key(seed: u8) -> (Vec<u8>, [u8; 32]) {
    let seed = [seed; 32];
    (ml_dsa_65_public_from_seed(&seed).to_vec(), seed)
}

fn descriptor(seed: u8, scheme: subtensor_hashed::Scheme) -> subtensor_hashed::Descriptor {
    subtensor_hashed::Descriptor {
        version: subtensor_hashed::VERSION,
        scheme,
        initial_commitment: [seed; 32],
    }
}

#[cfg(not(feature = "runtime-benchmarks"))]
fn migration(
    account: AccountId32,
    descriptor: subtensor_hashed::Descriptor,
    proof: &[u8],
) -> RuntimeCall {
    RuntimeCall::PqKeys(Call::migrate_with_proof {
        address: account,
        descriptor,
        proof: proof.to_vec().try_into().expect("bounded proof"),
    })
}

fn extension_validate(
    who: Option<AccountId32>,
) -> Result<(), sp_runtime::transaction_validity::TransactionValidityError> {
    let origin = who.map_or(RuntimeOrigin::none(), RuntimeOrigin::signed);
    CheckPqBinding::<Test>::new()
        .validate(
            origin,
            &RuntimeCall::System(frame_system::Call::remark { remark: vec![] }),
            &DispatchInfo::default(),
            0,
            (),
            &TxBaseImplication(()),
            TransactionSource::External,
        )
        .map(|_| ())
}

#[cfg(not(feature = "runtime-benchmarks"))]
#[test]
fn proof_migrates_in_place_and_emits_event() {
    new_test_ext().execute_with(|| {
        let who = account(1);
        let desc = descriptor(1, subtensor_hashed::Scheme::Sr25519);
        assert_noop!(
            PqKeys::migrate_with_proof(
                RuntimeOrigin::none(),
                who.clone(),
                desc,
                b"valid mock migration proof".to_vec().try_into().unwrap()
            ),
            Error::<Test>::MigrationNotActive
        );
        EcFrozen::<Test>::put(true);
        assert_ok!(PqKeys::migrate_with_proof(
            RuntimeOrigin::none(),
            who.clone(),
            desc,
            b"valid mock migration proof".to_vec().try_into().unwrap()
        ));
        assert!(MigratedAccounts::<Test>::contains_key(&who));
        System::assert_last_event(RuntimeEvent::PqKeys(Event::AccountMigrated {
            account: who,
            scheme: desc.scheme,
            initial_commitment: desc.initial_commitment,
        }));
    });
}

#[test]
fn invalid_descriptor_and_bad_proof_are_rejected() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        let who = account(1);
        let desc = descriptor(1, subtensor_hashed::Scheme::Sr25519);
        assert_noop!(
            PqKeys::migrate_with_proof(
                RuntimeOrigin::none(),
                who.clone(),
                desc,
                b"bad".to_vec().try_into().unwrap()
            ),
            Error::<Test>::InvalidMigrationProof
        );
        let bad_version = subtensor_hashed::Descriptor {
            version: 2,
            scheme: subtensor_hashed::Scheme::Sr25519,
            initial_commitment: [1; 32],
        };
        assert_noop!(
            PqKeys::migrate_with_proof(
                RuntimeOrigin::none(),
                who.clone(),
                bad_version,
                b"valid mock migration proof".to_vec().try_into().unwrap()
            ),
            Error::<Test>::InvalidRotatingDescriptor
        );
        // Every 1,952-byte string is a syntactically valid packed ML-DSA-65 public key:
        // the 1,920-byte t1 vector has no unused bits. Only the length can be malformed.
        assert!(valid_public_key(
            PqScheme::MlDsa65,
            &[u8::MAX; ML_DSA_65_PUBLIC_KEY_LEN]
        ));
        assert!(!valid_public_key(
            PqScheme::MlDsa65,
            &[u8::MAX; ML_DSA_65_PUBLIC_KEY_LEN - 1]
        ));
        assert!(valid_public_key(
            PqScheme::MlDsa44,
            &[u8::MAX; ML_DSA_44_PUBLIC_KEY_LEN]
        ));
        assert!(!valid_public_key(
            PqScheme::MlDsa44,
            &[u8::MAX; ML_DSA_44_PUBLIC_KEY_LEN - 1]
        ));
    });
}

#[cfg(not(feature = "runtime-benchmarks"))]
#[test]
fn migration_replay_is_rejected_at_dispatch_and_validation() {
    new_test_ext().execute_with(|| {
        let who = account(1);
        let desc = descriptor(1, subtensor_hashed::Scheme::Sr25519);
        let call = migration(who.clone(), desc, b"valid mock migration proof");
        assert_eq!(
            PqKeys::validate_unsigned(
                TransactionSource::External,
                match &call {
                    RuntimeCall::PqKeys(call) => call,
                    _ => unreachable!(),
                }
            ),
            Err(InvalidTransaction::Call.into())
        );
        EcFrozen::<Test>::put(true);
        assert_ok!(PqKeys::validate_unsigned(
            TransactionSource::External,
            match &call {
                RuntimeCall::PqKeys(call) => call,
                _ => unreachable!(),
            }
        ));
        assert_ok!(call.clone().dispatch(RuntimeOrigin::none()));
        assert_noop!(
            call.clone().dispatch(RuntimeOrigin::none()),
            Error::<Test>::AlreadyBound
        );
        let validity = PqKeys::validate_unsigned(
            TransactionSource::External,
            match &call {
                RuntimeCall::PqKeys(call) => call,
                _ => unreachable!(),
            },
        );
        assert_eq!(validity.unwrap_err(), InvalidTransaction::Stale.into());
    });
}

#[cfg(not(feature = "runtime-benchmarks"))]
#[test]
fn migration_cap_rejects_fifth_and_resets_next_block() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        for n in 1..=4 {
            let desc = descriptor(n, subtensor_hashed::Scheme::Sr25519);
            assert_ok!(PqKeys::migrate_with_proof(
                RuntimeOrigin::none(),
                account(n),
                desc,
                b"valid mock migration proof".to_vec().try_into().unwrap()
            ));
        }
        assert_eq!(MigrationsThisBlock::<Test>::get(), 4);
        let desc5 = descriptor(5, subtensor_hashed::Scheme::Sr25519);
        let fifth = migration(account(5), desc5, b"valid mock migration proof");
        let RuntimeCall::PqKeys(fifth_call) = &fifth else {
            unreachable!()
        };
        assert_eq!(
            PqKeys::validate_unsigned(TransactionSource::External, fifth_call),
            Err(InvalidTransaction::ExhaustsResources.into())
        );
        assert_noop!(
            fifth.clone().dispatch(RuntimeOrigin::none()),
            Error::<Test>::MigrationLimitReached
        );
        assert!(!MigratedAccounts::<Test>::contains_key(account(5)));

        System::set_block_number(2);
        PqKeys::on_initialize(2);
        assert_eq!(MigrationsThisBlock::<Test>::get(), 0);
        assert_ok!(PqKeys::validate_unsigned(
            TransactionSource::External,
            fifth_call
        ));
        assert_ok!(PqKeys::migrate_with_proof(
            RuntimeOrigin::none(),
            account(5),
            desc5,
            b"valid mock migration proof".to_vec().try_into().unwrap()
        ));
        assert_eq!(MigrationsThisBlock::<Test>::get(), 1);
    });
}

#[test]
fn binding_and_freeze_reject_classical_origins() {
    new_test_ext().execute_with(|| {
        let who = account(1);
        let (public, _) = key(1);
        assert_ok!(extension_validate(Some(who.clone())));
        PqKeyOf::<Test>::insert(
            &who,
            BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: public.try_into().unwrap(),
            },
        );
        assert_noop!(
            extension_validate(Some(who.clone())),
            InvalidTransaction::BadSigner
        );
        assert_ok!(extension_validate(Some(account(2))));
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert_noop!(
            extension_validate(Some(account(2))),
            InvalidTransaction::Call
        );
        assert_ok!(extension_validate(None));
        assert_ok!(with_pq_authorization(PqAuthorization::PqKeys, || {
            extension_validate(Some(account(2)))
        }));
    });
}

#[test]
fn unfreeze_restores_unbound_ec_transactions_but_not_bound_ones() {
    new_test_ext().execute_with(|| {
        let unbound = account(1);
        let bound = account(2);
        let (public, _) = key(2);
        PqKeyOf::<Test>::insert(
            &bound,
            BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: public.try_into().unwrap(),
            },
        );
        assert_ok!(extension_validate(Some(unbound.clone())));
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        System::assert_last_event(RuntimeEvent::PqKeys(Event::EcFreezeChanged {
            frozen: true,
        }));
        assert_noop!(
            extension_validate(Some(unbound.clone())),
            InvalidTransaction::Call
        );
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), false));
        System::assert_last_event(RuntimeEvent::PqKeys(Event::EcFreezeChanged {
            frozen: false,
        }));
        assert!(!EcFrozen::<Test>::get());
        assert_ok!(extension_validate(Some(unbound)));
        assert_noop!(
            extension_validate(Some(bound)),
            InvalidTransaction::BadSigner
        );
    });
}

#[test]
fn unsigned_migration_and_other_inherents_survive_freeze() {
    new_test_ext().execute_with(|| {
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert_ok!(extension_validate(None));
        let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
        assert_ok!(CheckPqBinding::<Test>::new().validate(
            RuntimeOrigin::none(),
            &call,
            &DispatchInfo::default(),
            0,
            (),
            &TxBaseImplication(()),
            TransactionSource::InBlock,
        ));
    });
}

#[test]
fn real_pq_signature_verifies_only_bound_key() {
    new_test_ext().execute_with(|| {
        let who = account(1);
        let (public, seed) = key(1);
        let (other_public, other_seed) = key(2);
        let signature =
            sign_ml_dsa_65(&seed, b"payload", PQ_TRANSACTION_CONTEXT, &[1; 32]).unwrap();
        let wrong_signature =
            sign_ml_dsa_65(&other_seed, b"payload", PQ_TRANSACTION_CONTEXT, &[1; 32]).unwrap();
        PqKeyOf::<Test>::insert(
            &who,
            BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: public.try_into().unwrap(),
            },
        );
        assert!(PqKeys::verify_account_signature(
            &who,
            PqScheme::MlDsa65,
            &signature,
            b"payload"
        ));
        assert!(!PqKeys::verify_account_signature(
            &who,
            PqScheme::MlDsa65,
            &signature,
            b"wrong"
        ));
        assert!(!PqKeys::verify_account_signature(
            &account(2),
            PqScheme::MlDsa65,
            &signature,
            b"payload"
        ));
        assert!(!PqKeys::verify_account_signature(
            &who,
            PqScheme::MlDsa65,
            &wrong_signature,
            b"payload"
        ));
        PqKeyOf::<Test>::insert(
            &who,
            BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: other_public.try_into().unwrap(),
            },
        );
        assert!(!PqKeys::verify_account_signature(
            &who,
            PqScheme::MlDsa65,
            &signature,
            b"payload"
        ));
        assert!(PqKeys::verify_account_signature(
            &who,
            PqScheme::MlDsa65,
            &wrong_signature,
            b"payload"
        ));
    });
}

#[test]
fn real_slh_signature_verifies_only_bound_slh_key() {
    new_test_ext().execute_with(|| {
        let who = account(1);
        let seed = derive_slh_dsa_shake_128s_seed(&[7; 32]);
        let public = subtensor_pq_consensus::SlhDsaShake128s::public_from_seed(&seed).unwrap();
        let signature = sign_slh_dsa_shake_128s(&seed, b"payload", PQ_TRANSACTION_CONTEXT).unwrap();
        PqKeyOf::<Test>::insert(
            &who,
            BoundPqKey {
                scheme: PqScheme::SlhDsaShake128s,
                public: public.clone().try_into().unwrap(),
            },
        );
        assert!(PqKeys::verify_account_signature(
            &who,
            PqScheme::SlhDsaShake128s,
            &signature,
            b"payload"
        ));
        for (scheme, candidate_public, signature, payload) in [
            (
                PqScheme::SlhDsaShake128s,
                public.clone(),
                signature.to_vec(),
                b"wrong".to_vec(),
            ),
            (
                PqScheme::SlhDsaShake128s,
                public.clone(),
                signature[..7855].to_vec(),
                b"payload".to_vec(),
            ),
            (
                PqScheme::SlhDsaShake128s,
                public[..31].to_vec(),
                signature.to_vec(),
                b"payload".to_vec(),
            ),
            (
                PqScheme::MlDsa65,
                public.clone(),
                signature.to_vec(),
                b"payload".to_vec(),
            ),
        ] {
            PqKeyOf::<Test>::insert(
                &who,
                BoundPqKey {
                    scheme: PqScheme::SlhDsaShake128s,
                    public: candidate_public.try_into().unwrap(),
                },
            );
            assert!(!PqKeys::verify_account_signature(
                &who, scheme, &signature, &payload
            ));
        }
        assert!(!PqKeys::verify_account_signature(
            &account(2),
            PqScheme::SlhDsaShake128s,
            &signature,
            b"payload"
        ));
        assert!(!valid_public_key(PqScheme::SlhDsaShake128s, &[0; 31]));
        assert!(valid_public_key(PqScheme::SlhDsaShake128s, &public));
    });
}

#[test]
fn slh_binding_uses_a_separate_domain_from_ml_dsa() {
    new_test_ext().execute_with(|| {
        let who = account(1);
        let seed = derive_slh_dsa_shake_128s_seed(&[8; 32]);
        let public = subtensor_pq_consensus::SlhDsaShake128s::public_from_seed(&seed).unwrap();
        let payload = (System::block_hash(0), &who, SLH_BINDING_DOMAIN).encode();
        let signature = sign_slh_dsa_shake_128s(&seed, &payload, PQ_TRANSACTION_CONTEXT).unwrap();
        assert_ok!(PqKeys::bind_with_ec_signature(
            RuntimeOrigin::signed(who.clone()),
            PqScheme::SlhDsaShake128s,
            public.try_into().unwrap(),
            signature.to_vec().try_into().unwrap(),
        ));
        assert_eq!(
            PqKeyOf::<Test>::get(who).unwrap().scheme,
            PqScheme::SlhDsaShake128s
        );
        let legacy_payload = (System::block_hash(0), account(2), b"bittensor/pq-bind").encode();
        assert_ne!(payload, legacy_payload);
    });
}

#[test]
fn fallback_binds_when_unfrozen_and_refuses_frozen() {
    new_test_ext().execute_with(|| {
        let who = account(1);
        let (public, seed) = key(1);
        let genesis = System::block_hash(0);
        let payload = (genesis, &who, b"bittensor/pq-bind").encode();
        let signature = sign_ml_dsa_65(&seed, &payload, PQ_TRANSACTION_CONTEXT, &[2; 32]).unwrap();
        let bad_signature =
            sign_ml_dsa_65(&seed, b"wrong payload", PQ_TRANSACTION_CONTEXT, &[2; 32]).unwrap();
        assert_noop!(
            PqKeys::bind_with_ec_signature(
                RuntimeOrigin::signed(who.clone()),
                PqScheme::MlDsa65,
                public.clone().try_into().unwrap(),
                bad_signature.to_vec().try_into().unwrap()
            ),
            Error::<Test>::InvalidPqSignature
        );
        assert_ok!(PqKeys::bind_with_ec_signature(
            RuntimeOrigin::signed(who.clone()),
            PqScheme::MlDsa65,
            public.clone().try_into().unwrap(),
            signature.to_vec().try_into().unwrap()
        ));
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert_noop!(
            PqKeys::bind_with_ec_signature(
                RuntimeOrigin::signed(account(2)),
                PqScheme::MlDsa65,
                public.clone().try_into().unwrap(),
                signature.to_vec().try_into().unwrap()
            ),
            Error::<Test>::EcFrozen
        );
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), false));
        System::assert_last_event(RuntimeEvent::PqKeys(Event::EcFreezeChanged {
            frozen: false,
        }));
        let other = account(2);
        let payload = (System::block_hash(0), &other, b"bittensor/pq-bind").encode();
        let signature = sign_ml_dsa_65(&seed, &payload, PQ_TRANSACTION_CONTEXT, &[2; 32]).unwrap();
        assert_ok!(PqKeys::bind_with_ec_signature(
            RuntimeOrigin::signed(account(2)),
            PqScheme::MlDsa65,
            public.try_into().unwrap(),
            signature.to_vec().try_into().unwrap()
        ));
    });
}

#[test]
fn freeze_is_root_only_and_reversible() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            PqKeys::set_ec_frozen(RuntimeOrigin::signed(account(1)), true),
            sp_runtime::DispatchError::BadOrigin
        );
        assert_noop!(
            PqKeys::set_ec_frozen(RuntimeOrigin::signed(account(1)), false),
            sp_runtime::DispatchError::BadOrigin
        );
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        System::assert_last_event(RuntimeEvent::PqKeys(Event::EcFreezeChanged {
            frozen: true,
        }));
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), false));
        System::assert_last_event(RuntimeEvent::PqKeys(Event::EcFreezeChanged {
            frozen: false,
        }));
    });
}

#[test]
fn disabled_verifier_fails_closed() {
    let journal =
        MigrationProofJournal::new([1; 32], PqScheme::MlDsa65, &[2; 1952], [3; 32]).to_bytes();
    assert!(!DisabledVerifier::valid_proof_shape(
        b"\x01valid mock migration proof"
    ));
    assert!(!DisabledVerifier::verify(
        &journal,
        b"valid mock migration proof"
    ));
    assert!(!DisabledVerifier::verify_commitment_statement(
        MigrationProofStatement::MiniSecret,
        &journal,
        b"valid mock migration proof"
    ));
    assert!(!DisabledVerifier::verify_rotating_statement(
        MigrationProofStatement::MiniSecret,
        &journal,
        b"valid mock migration proof"
    ));
}

#[test]
fn deterministic_wallet_derivation_vectors() {
    // Independently decoded from the BIP-39 English wordlist and calculated using
    // Python hashlib.pbkdf2_hmac and hashlib.blake2b.
    let mnemonic = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";
    let mini_secret =
        hex_literal::hex!("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e");
    let expected =
        hex_literal::hex!("4e479e6b37baf3ef10b1aa20a92969d1bbbd7a9f6de022fbbbc1af1a3ae2bdb4");
    assert_eq!(derive_pq_seed(&mini_secret), expected);
    assert_eq!(
        derive_pq_seed_from_mnemonic(mnemonic, "").unwrap(),
        expected
    );

    // A raw seed is already the mini secret; no PBKDF2 or other preprocessing is applied.
    assert_eq!(
        derive_pq_seed(&[1; 32]),
        hex_literal::hex!("72a36dd3269a2d5ffe33788402856b70f747a7ee15ec22f718d460221e2f9c6b")
    );
}

#[test]
fn proof_journal_has_the_committed_98_byte_layout() {
    let journal = MigrationProofJournal::new([1; 32], PqScheme::MlDsa65, &[2; 32], [3; 32]);
    let bytes = journal.to_bytes();
    assert_eq!(bytes.len(), MIGRATION_PROOF_JOURNAL_LEN);
    assert_eq!(&bytes[..32], &[1; 32]);
    assert_eq!(bytes[32], CLASSICAL_SR25519);
    assert_eq!(bytes[33], PQ_SCHEME_ML_DSA_65);
    assert_eq!(&bytes[34..66], &sp_core::hashing::blake2_256(&[2; 32]));
    assert_eq!(&bytes[66..], &[3; 32]);
}

#[cfg(feature = "risc0-verifier")]
#[test]
fn risc0_verifies_real_receipt_and_rejects_tampered_journal() {
    let receipt = include_bytes!("fixtures/r0-mini-secret-commitment-succinct.borsh");
    let pq_public = include_bytes!("fixtures/r0-mini-secret-pq-public.bin");
    let journal = include_bytes!("fixtures/r0-mini-secret-commitment-journal.bin");
    let address: [u8; 32] = journal[..32].try_into().unwrap();
    let genesis: [u8; 32] = journal[66..].try_into().unwrap();
    let expected = MigrationProofJournal::for_commitment(
        address,
        KeyCommitment {
            alg: KeyAlg::MlDsa65,
            hash: key_commitment(KeyAlg::MlDsa65, pq_public).hash,
        },
        genesis,
    );
    assert_eq!(expected.to_bytes(), *journal);
    assert!(Risc0Verifier::verify(journal, receipt));
    let mut tampered = *journal;
    tampered[66] ^= 1;
    assert!(!Risc0Verifier::verify(&tampered, receipt));
    assert!(!Risc0Verifier::verify(
        journal,
        &receipt[..receipt.len() - 1]
    ));
    assert!(!Risc0Verifier::verify(
        journal,
        &vec![0; MAX_RISC0_RECEIPT_LEN + 1]
    ));
}

#[cfg(feature = "risc0-verifier")]
#[test]
fn risc0_verifies_real_ed25519_commitment_receipt_and_rejects_tampering() {
    let receipt = include_bytes!("fixtures/r0-ed25519-commitment-succinct.borsh");
    let pq_public = include_bytes!("fixtures/r0-mini-secret-pq-public.bin");
    let journal = include_bytes!("fixtures/r0-ed25519-commitment-journal.bin");
    let address: [u8; 32] = journal[..32].try_into().unwrap();
    let genesis: [u8; 32] = journal[66..].try_into().unwrap();
    assert_eq!(journal[32], CLASSICAL_ED25519);
    let expected = MigrationProofJournal::for_ed25519_commitment(
        address,
        KeyCommitment {
            alg: KeyAlg::MlDsa65,
            hash: key_commitment(KeyAlg::MlDsa65, pq_public).hash,
        },
        genesis,
    );
    assert_eq!(expected.to_bytes(), *journal);
    assert!(Risc0Verifier::verify_commitment_statement(
        MigrationProofStatement::MiniSecret,
        journal,
        receipt
    ));
    let mut tampered = *journal;
    tampered[32] = CLASSICAL_SR25519;
    assert!(!Risc0Verifier::verify_commitment_statement(
        MigrationProofStatement::MiniSecret,
        &tampered,
        receipt
    ));
}

#[cfg(feature = "risc0-verifier")]
#[test]
fn risc0_rejects_the_legacy_raw_public_key_receipt() {
    let receipt = include_bytes!("fixtures/r0-mini-secret-succinct.borsh");
    let pq_public = include_bytes!("fixtures/r0-mini-secret-pq-public.bin");
    let journal = include_bytes!("fixtures/r0-mini-secret-journal.bin");
    let address: [u8; 32] = journal[..32].try_into().unwrap();
    let genesis: [u8; 32] = journal[66..].try_into().unwrap();
    let expected = MigrationProofJournal::new(address, PqScheme::MlDsa65, pq_public, genesis);
    assert_eq!(expected.to_bytes(), *journal);
    // The historical receipt was generated with the unsound 3.1 circuits.
    assert!(!Risc0Verifier::verify_legacy_statement(
        MigrationProofStatement::MiniSecret,
        journal,
        receipt
    ));
    // Legacy raw-key receipts must NOT pass current commitment verification (#35).
    assert!(!Risc0Verifier::verify(journal, receipt));
    let mut tampered = *journal;
    tampered[66] ^= 1;
    assert!(!Risc0Verifier::verify_legacy_statement(
        MigrationProofStatement::MiniSecret,
        &tampered,
        receipt
    ));
}

#[cfg(all(feature = "risc0-verifier", feature = "std"))]
#[test]
#[ignore = "requires an explicitly generated fresh receipt and journal"]
fn risc0_verifies_fresh_core_receipt_and_rejects_wrong_genesis() {
    let receipt_path = std::env::var("PQ_RECEIPT_PATH").expect("fresh receipt path");
    let journal_path = std::env::var("PQ_JOURNAL_PATH").expect("fresh journal path");
    let receipt = std::fs::read(receipt_path).expect("fresh host receipt");
    eprintln!("fresh_receipt_bytes={}", receipt.len());
    let journal: [u8; MIGRATION_PROOF_JOURNAL_LEN] = std::fs::read(journal_path)
        .expect("fresh host journal")
        .try_into()
        .expect("98-byte journal");
    assert!(Risc0Verifier::verify(&journal, &receipt));
    let mut tampered = journal;
    tampered[0] ^= 1;
    assert!(!Risc0Verifier::verify(&tampered, &receipt));
    let mut wrong_genesis = journal;
    wrong_genesis[66] ^= 1;
    assert!(!Risc0Verifier::verify(&wrong_genesis, &receipt));
}

#[test]
fn legacy_signature_indices_stay_unchanged() {
    assert_eq!(
        subtensor_runtime_common::SubtensorSignature::Ed25519(Default::default()).encode()[0],
        0
    );
    assert_eq!(
        subtensor_runtime_common::SubtensorSignature::Sr25519(Default::default()).encode()[0],
        1
    );
    assert_eq!(
        subtensor_runtime_common::SubtensorSignature::Ecdsa(Default::default()).encode()[0],
        2
    );
    assert_eq!(
        subtensor_runtime_common::SubtensorSignature::P384RollingTransition {
            pubkey: [0; 49],
            sig: [0; 96],
            next_alg: 1,
            next_hash: Default::default(),
        }
        .encode()[0],
        7
    );
}

#[test]
fn initial_binding_increments_sufficients_once_and_blocks_hashed_pq_authorization() {
    new_test_ext().execute_with(|| {
        let who = account(60);
        let (public, seed) = key(60);
        let payload = (System::block_hash(0), &who, b"bittensor/pq-bind").encode();
        let signature = sign_ml_dsa_65(&seed, &payload, PQ_TRANSACTION_CONTEXT, &[6; 32]).unwrap();
        assert_eq!(System::sufficients(&who), 0);
        assert_ok!(PqKeys::bind_with_ec_signature(
            RuntimeOrigin::signed(who.clone()),
            PqScheme::MlDsa65,
            public.clone().try_into().unwrap(),
            signature.to_vec().try_into().unwrap(),
        ));
        assert_eq!(System::sufficients(&who), 1);
        // Idempotent retry must not increment sufficients again (#34).
        assert_ok!(PqKeys::bind_with_ec_signature(
            RuntimeOrigin::signed(who.clone()),
            PqScheme::MlDsa65,
            public.try_into().unwrap(),
            signature.to_vec().try_into().unwrap(),
        ));
        assert_eq!(System::sufficients(&who), 1);
        // Direct PQ binding must reject HashedPq authorization (#49).
        assert_noop!(
            with_pq_authorization(PqAuthorization::HashedPq, || {
                extension_validate(Some(who.clone()))
            }),
            InvalidTransaction::BadSigner
        );
        // Unbound account still passes HashedPq authorization.
        assert_ok!(with_pq_authorization(PqAuthorization::HashedPq, || {
            extension_validate(Some(account(61)))
        }));
        // Direct binding is rejected when invoked from EVM precompile context (#37).
        let other = account(62);
        let commitment = key_commitment(KeyAlg::P384Rolling, &[7; 49]);
        assert_noop!(
            subtensor_runtime_common::with_evm_context(|| {
                PqKeys::bind_with_commitment(RuntimeOrigin::signed(other), commitment)
            }),
            Error::<Test>::BindingNotAllowed
        );
    });
}

#[test]
fn proof_migrations_support_rotating_descriptors_and_ed25519_journal() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        let sr_desc = descriptor(70, subtensor_hashed::Scheme::Sr25519);
        let ed_desc = descriptor(71, subtensor_hashed::Scheme::Ed25519);
        let evm_desc = descriptor(72, subtensor_hashed::Scheme::Sr25519);
        let proof: frame_support::BoundedVec<u8, MaxProofLen> =
            b"valid mock migration proof".to_vec().try_into().unwrap();
        assert_ok!(PqKeys::migrate_with_proof(
            RuntimeOrigin::none(),
            account(70),
            sr_desc,
            proof.clone(),
        ));
        assert!(MigratedAccounts::<Test>::contains_key(account(70)));
        assert_ok!(PqKeys::migrate_with_seed_proof(
            RuntimeOrigin::none(),
            account(71),
            SeedStatement::LedgerEd25519Bip32,
            ed_desc,
            proof.clone(),
        ));
        assert!(MigratedAccounts::<Test>::contains_key(account(71)));
        let h160 = sp_core::H160::repeat_byte(72);
        assert_ok!(PqKeys::migrate_h160_with_proof(
            RuntimeOrigin::none(),
            h160,
            evm_desc,
            proof,
        ));
        let mapped = <Test as Config>::h160_binding_account(h160).unwrap();
        assert_eq!(MigratedH160::<Test>::get(h160), Some(mapped.clone()));
        assert!(MigratedAccounts::<Test>::contains_key(mapped));
    });
    let ed_journal = MigrationProofJournal::for_ed25519_commitment(
        [1; 32],
        KeyCommitment {
            alg: KeyAlg::P384Rolling,
            hash: sp_core::H256::repeat_byte(2),
        },
        [3; 32],
    )
    .to_bytes();
    assert_eq!(ed_journal[32], CLASSICAL_ED25519);
    assert_eq!(ed_journal[33], KeyAlg::P384Rolling as u8);

    let rotating_ed_journal = MigrationProofJournal::for_ed25519_hashed_v1(
        [1; 32],
        &descriptor(2, subtensor_hashed::Scheme::Ed25519),
        [3; 32],
    )
    .to_bytes();
    assert_eq!(rotating_ed_journal[32], CLASSICAL_ED25519);
    assert_eq!(rotating_ed_journal[33], PQ_SCHEME_HASHED_V1_ED25519);
}

#[test]
fn governance_recover_requires_root_and_valid_target_and_key() {
    use frame_support::pallet_prelude::ValidateUnsigned;
    new_test_ext().execute_with(|| {
        let who = account(80);
        let h160 = sp_core::H160::repeat_byte(0x80);
        let (ml_pub, _) = key(80);
        let bounded: frame_support::BoundedVec<u8, MaxPublicKeyLen> = ml_pub.try_into().unwrap();

        // Non-root origins (signed and unsigned) must fail with BadOrigin.
        assert_noop!(
            PqKeys::governance_recover(
                RuntimeOrigin::signed(who.clone()),
                RecoveryTarget::Native(who.clone()),
                PqScheme::MlDsa65,
                bounded.clone(),
            ),
            sp_runtime::DispatchError::BadOrigin
        );
        assert_noop!(
            PqKeys::governance_recover(
                RuntimeOrigin::none(),
                RecoveryTarget::H160(h160),
                PqScheme::MlDsa65,
                bounded.clone(),
            ),
            sp_runtime::DispatchError::BadOrigin
        );
        // ValidateUnsigned must never admit governance_recover.
        assert_eq!(
            PqKeys::validate_unsigned(
                TransactionSource::External,
                &Call::governance_recover {
                    target: RecoveryTarget::Native(who.clone()),
                    scheme: PqScheme::MlDsa65,
                    pq_public: bounded.clone(),
                },
            ),
            InvalidTransaction::Call.into()
        );

        // Zero targets must be rejected.
        assert_noop!(
            PqKeys::governance_recover(
                RuntimeOrigin::root(),
                RecoveryTarget::Native(AccountId32::new([0u8; 32])),
                PqScheme::MlDsa65,
                bounded.clone(),
            ),
            Error::<Test>::BindingNotAllowed
        );
        assert_noop!(
            PqKeys::governance_recover(
                RuntimeOrigin::root(),
                RecoveryTarget::H160(sp_core::H160::zero()),
                PqScheme::MlDsa65,
                bounded,
            ),
            Error::<Test>::IncompatibleEvmMapping
        );

        // Malformed public keys for both schemes must be rejected.
        assert_noop!(
            PqKeys::governance_recover(
                RuntimeOrigin::root(),
                RecoveryTarget::Native(who.clone()),
                PqScheme::MlDsa65,
                vec![1u8; ML_DSA_65_PUBLIC_KEY_LEN - 1].try_into().unwrap(),
            ),
            Error::<Test>::InvalidPublicKey
        );
        assert_noop!(
            PqKeys::governance_recover(
                RuntimeOrigin::root(),
                RecoveryTarget::Native(who),
                PqScheme::SlhDsaShake128s,
                vec![1u8; SLH_DSA_SHAKE_128S_PUBLIC_KEY_LEN - 1]
                    .try_into()
                    .unwrap(),
            ),
            Error::<Test>::InvalidPublicKey
        );
    });
}

#[test]
fn governance_recover_native_binds_replaces_and_cleans_commitments_without_double_sufficients() {
    use pallet_evm::AddressMapping;
    new_test_ext().execute_with(|| {
        let who = account(81);
        let (ml_pub1, _) = key(81);
        let ml_bounded1: frame_support::BoundedVec<u8, MaxPublicKeyLen> =
            ml_pub1.clone().try_into().unwrap();
        let slh_seed = derive_slh_dsa_shake_128s_seed(&[82; 32]);
        let slh_pub: frame_support::BoundedVec<u8, MaxPublicKeyLen> =
            subtensor_pq_consensus::SlhDsaShake128s::public_from_seed(&slh_seed)
                .unwrap()
                .try_into()
                .unwrap();

        // Works during EcFrozen = true and without prior account state.
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert_eq!(frame_system::Account::<Test>::get(&who).sufficients, 0);
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::Native(who.clone()),
            PqScheme::MlDsa65,
            ml_bounded1.clone(),
        ));
        assert_eq!(frame_system::Account::<Test>::get(&who).sufficients, 1);
        assert_eq!(
            PqKeyOf::<Test>::get(&who).map(|k| (k.scheme, k.public)),
            Some((PqScheme::MlDsa65, ml_bounded1))
        );
        System::assert_last_event(RuntimeEvent::PqKeys(Event::PqKeyRecovered {
            account: who.clone(),
            scheme: PqScheme::MlDsa65,
        }));

        // Replacing an existing PQ key does NOT double-increment sufficients.
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::Native(who.clone()),
            PqScheme::SlhDsaShake128s,
            slh_pub.clone(),
        ));
        assert_eq!(frame_system::Account::<Test>::get(&who).sufficients, 1);
        assert_eq!(
            PqKeyOf::<Test>::get(&who).map(|k| (k.scheme, k.public)),
            Some((PqScheme::SlhDsaShake128s, slh_pub.clone()))
        );
        System::assert_last_event(RuntimeEvent::PqKeys(Event::PqKeyRecovered {
            account: who,
            scheme: PqScheme::SlhDsaShake128s,
        }));

        // Recovering a native account that had a mirrored H160 commitment clears
        // all commitment maps and mirrors the new PQ key onto the linked H160.
        let h160 = sp_core::H160::repeat_byte(0x83);
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id(h160);
        let p384 = KeyCommitment {
            alg: KeyAlg::P384Rolling,
            hash: sp_core::H256::repeat_byte(0x44),
        };
        assert_ok!(PqKeys::do_bind_h160_commitment(h160, p384));
        assert_eq!(frame_system::Account::<Test>::get(&mapped).sufficients, 1);
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::Native(mapped.clone()),
            PqScheme::SlhDsaShake128s,
            slh_pub.clone(),
        ));
        assert_eq!(frame_system::Account::<Test>::get(&mapped).sufficients, 1);
        assert!(!PqCommitmentOf::<Test>::contains_key(&mapped));
        assert!(!PqCommitmentOfH160::<Test>::contains_key(h160));
        assert!(!PqCommitmentAccountOfH160::<Test>::contains_key(h160));
        assert!(!PqCommitmentH160OfAccount::<Test>::contains_key(&mapped));
        assert_eq!(
            PqKeyOf::<Test>::get(&mapped).map(|k| (k.scheme, k.public)),
            Some((PqScheme::SlhDsaShake128s, slh_pub.clone()))
        );
        assert_eq!(
            PqKeyOfH160::<Test>::get(h160).map(|k| (k.scheme, k.public)),
            Some((PqScheme::SlhDsaShake128s, slh_pub))
        );
    });
}

#[test]
fn governance_recover_h160_preserves_contract_code_and_clears_eip7702_delegation() {
    new_test_ext().execute_with(|| {
        use pallet_evm::AddressMapping;
        let (ml_pub, _) = key(84);
        let bounded: frame_support::BoundedVec<u8, MaxPublicKeyLen> = ml_pub.try_into().unwrap();

        // 1. Safe / smart contract: bytecode and metadata must stay intact.
        let safe = sp_core::H160::repeat_byte(0x84);
        let safe_code = vec![0x60, 0x00, 0x60, 0x00, 0xf3];
        let safe_meta = pallet_evm::CodeMetadata::from_code(&safe_code);
        pallet_evm::AccountCodes::<Test>::insert(safe, safe_code.clone());
        pallet_evm::AccountCodesMetadata::<Test>::insert(safe, safe_meta);
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::H160(safe),
            PqScheme::MlDsa65,
            bounded.clone(),
        ));
        assert_eq!(pallet_evm::AccountCodes::<Test>::get(safe), safe_code);
        assert_eq!(
            pallet_evm::AccountCodesMetadata::<Test>::get(safe),
            Some(safe_meta)
        );
        let safe_mapped = <Test as Config>::EvmAddressMapping::into_account_id(safe);
        assert_eq!(
            PqKeyOfH160::<Test>::get(safe).map(|k| (k.scheme, k.public)),
            Some((PqScheme::MlDsa65, bounded.clone()))
        );
        assert_eq!(
            PqKeyOf::<Test>::get(&safe_mapped).map(|k| (k.scheme, k.public)),
            Some((PqScheme::MlDsa65, bounded.clone()))
        );
        System::assert_last_event(RuntimeEvent::PqKeys(Event::PqH160Recovered {
            address: safe,
            account: safe_mapped,
            scheme: PqScheme::MlDsa65,
        }));

        // 2. Lost-seed EOA with an EIP-7702 delegation: delegation must be cleared.
        let eoa = sp_core::H160::repeat_byte(0x85);
        let mut delegation = vec![0xef, 0x01, 0x00];
        delegation.extend_from_slice(&[0xaa; 20]);
        pallet_evm::AccountCodes::<Test>::insert(eoa, delegation.clone());
        pallet_evm::AccountCodesMetadata::<Test>::insert(
            eoa,
            pallet_evm::CodeMetadata::from_code(&delegation),
        );
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::H160(eoa),
            PqScheme::MlDsa65,
            bounded.clone(),
        ));
        assert!(!pallet_evm::AccountCodes::<Test>::contains_key(eoa));
        assert!(!pallet_evm::AccountCodesMetadata::<Test>::contains_key(eoa));
        assert!(PqKeyOfH160::<Test>::contains_key(eoa));
    });
}

#[test]
fn ml_dsa_44_ec_binding_and_sudo_root_guards_work() {
    new_test_ext().execute_with(|| {
        let who = account(90);
        let seed = [90u8; 32];
        let public = ml_dsa_44_public_from_seed(&seed);
        let bounded: frame_support::BoundedVec<u8, MaxPublicKeyLen> =
            public.to_vec().try_into().unwrap();
        let genesis = frame_system::BlockHash::<Test>::get(0);
        let payload = (genesis, &who, ML_DSA_44_BINDING_DOMAIN).encode();
        let signature = sign_ml_dsa_44(&seed, &payload, PQ_TRANSACTION_CONTEXT, &[91u8; 32])
            .expect("ML-DSA-44 sign");
        assert_ok!(PqKeys::bind_with_ec_signature(
            RuntimeOrigin::signed(who.clone()),
            PqScheme::MlDsa44,
            bounded.clone(),
            signature.to_vec().try_into().unwrap(),
        ));
        assert!(PqKeys::is_non_ecc_pq_bound(&who));
        assert!(PqKeys::verify_account_signature(
            &who,
            PqScheme::MlDsa44,
            &signature,
            &payload
        ));
        assert!(!PqKeys::verify_account_signature(
            &who,
            PqScheme::MlDsa65,
            &signature,
            &payload
        ));
        // bind_sudo_pq_key requires root and an active sudo key.
        assert_noop!(
            PqKeys::bind_sudo_pq_key(
                RuntimeOrigin::signed(who),
                PqScheme::MlDsa44,
                bounded.clone(),
                signature.to_vec().try_into().unwrap(),
            ),
            sp_runtime::DispatchError::BadOrigin
        );
        assert_noop!(
            PqKeys::bind_sudo_pq_key(
                RuntimeOrigin::root(),
                PqScheme::MlDsa44,
                bounded,
                signature.to_vec().try_into().unwrap(),
            ),
            Error::<Test>::SudoKeyUnset
        );
    });
}

// PROTECTED_REGRESSION: native recovery must restore PQ EVM transactions after reveal or rotating migration; changes require explicit human approval.
#[test]
fn native_recovery_restores_h160_authorization_after_index_upgrade() {
    use frame_support::traits::{OnInitialize, OnRuntimeUpgrade, StorageVersion};
    use pallet_evm::AddressMapping;
    new_test_ext().execute_with(|| {
        let replacement: frame_support::BoundedVec<_, MaxPublicKeyLen> =
            key(7).0.try_into().unwrap();
        let revealed = sp_core::H160::repeat_byte(0x12);
        let rotating = sp_core::H160::repeat_byte(0x34);
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id;
        let old = BoundPqKey {
            scheme: PqScheme::MlDsa65,
            public: key(1).0.try_into().unwrap(),
        };
        PqKeyOf::<Test>::insert(mapped(revealed), &old);
        PqKeyOfH160::<Test>::insert(revealed, old);
        MigratedH160::<Test>::insert(rotating, mapped(rotating));
        MigratedAccounts::<Test>::insert(mapped(rotating), ());
        StorageVersion::new(1).put::<PqKeys>();
        <PqKeys as OnRuntimeUpgrade>::on_runtime_upgrade();
        for block in 1..=3 {
            <PqKeys as OnInitialize<_>>::on_initialize(block);
        }
        assert_eq!(StorageVersion::get::<PqKeys>(), StorageVersion::new(1));
        assert_eq!(
            BindingIndexProgress::<Test>::get(),
            Some(H160IndexProgress::Complete)
        );
        <PqKeys as OnRuntimeUpgrade>::on_runtime_upgrade();
        assert_eq!(
            BindingIndexProgress::<Test>::get(),
            Some(H160IndexProgress::Complete)
        );
        for address in [revealed, rotating] {
            let owner = mapped(address);
            assert_ok!(PqKeys::governance_recover(
                RuntimeOrigin::root(),
                RecoveryTarget::Native(owner.clone()),
                PqScheme::MlDsa65,
                replacement.clone()
            ));
            assert_eq!(
                PqKeyOfH160::<Test>::get(address).unwrap().public,
                replacement
            );
            assert_eq!(
                PqKeys::ensure_bound_h160_origin(RuntimeOrigin::signed(owner.clone()), address),
                Ok(owner)
            );
        }
    });
}

#[test]
fn commitment_receipt_repairs_only_matching_revealed_h160_keys() {
    use pallet_evm::AddressMapping;
    new_test_ext().execute_with(|| {
        let address = sp_core::H160::repeat_byte(0xab);
        let owner = <Test as Config>::EvmAddressMapping::into_account_id(address);
        let public = key(17).0;
        let expected = key_commitment(KeyAlg::MlDsa65, &public);
        let bound = BoundPqKey {
            scheme: PqScheme::MlDsa65,
            public: public.try_into().unwrap(),
        };
        PqKeyOfH160::<Test>::insert(address, bound);
        let repair = |commitment, proof: &[u8]| {
            PqKeys::migrate_h160_with_commitment(
                RuntimeOrigin::none(),
                address,
                commitment,
                proof.to_vec().try_into().unwrap(),
            )
        };
        assert_noop!(
            repair(
                key_commitment(KeyAlg::MlDsa65, &key(18).0),
                b"valid mock migration proof"
            ),
            Error::<Test>::AlreadyBound
        );
        assert_noop!(
            repair(expected, b"wrong"),
            Error::<Test>::InvalidMigrationProof
        );
        assert_ok!(repair(expected, b"valid mock migration proof"));
        assert_eq!(
            PqKeys::ensure_bound_h160_origin(RuntimeOrigin::signed(owner.clone()), address),
            Ok(owner)
        );
    });
}

#[test]
fn binding_index_resumes_a_partial_page_scan_across_runtime_upgrades() {
    use frame_support::traits::{OnInitialize, OnRuntimeUpgrade, StorageVersion};
    use pallet_evm::AddressMapping;
    new_test_ext().execute_with(|| {
        let key: PqPublicKey<Test> = BoundPqKey {
            scheme: PqScheme::MlDsa65,
            public: key(3).0.try_into().unwrap(),
        };
        for byte in 1..=17 {
            PqKeyOfH160::<Test>::insert(sp_core::H160::repeat_byte(byte), &key);
        }
        StorageVersion::new(1).put::<PqKeys>();
        <PqKeys as OnRuntimeUpgrade>::on_runtime_upgrade();
        <PqKeys as OnInitialize<_>>::on_initialize(1);
        let cursor = BindingIndexProgress::<Test>::get();
        assert!(matches!(cursor, Some(H160IndexProgress::Revealed(Some(_)))));
        assert_eq!(BindingH160OfAccount::<Test>::iter_keys().count(), 16);
        <PqKeys as OnRuntimeUpgrade>::on_runtime_upgrade();
        assert_eq!(BindingIndexProgress::<Test>::get(), cursor);
        <PqKeys as OnInitialize<_>>::on_initialize(2);
        <PqKeys as OnInitialize<_>>::on_initialize(3);
        assert_eq!(
            BindingIndexProgress::<Test>::get(),
            Some(H160IndexProgress::Complete)
        );
        for byte in 1..=17 {
            let address = sp_core::H160::repeat_byte(byte);
            assert_eq!(
                BindingH160OfAccount::<Test>::get(
                    <Test as Config>::EvmAddressMapping::into_account_id(address)
                ),
                Some(address)
            );
        }
        assert_eq!(StorageVersion::get::<PqKeys>(), StorageVersion::new(1));
    });
}

#[test]
fn governance_recover_clears_migrated_v1_flags_for_native_and_h160() {
    use pallet_evm::AddressMapping;

    new_test_ext().execute_with(|| {
        let replacement: frame_support::BoundedVec<_, MaxPublicKeyLen> =
            key(21).0.try_into().unwrap();
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id;

        // 1. Native V1 migrated account -> Native governance recovery clears MigratedAccounts.
        let native = account(81);
        MigratedAccounts::<Test>::insert(&native, ());
        assert!(PqKeys::is_migrated(&native));
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::Native(native.clone()),
            PqScheme::MlDsa65,
            replacement.clone(),
        ));
        assert!(!MigratedAccounts::<Test>::contains_key(&native));
        assert!(!PqKeys::is_migrated(&native));
        assert_eq!(PqKeyOf::<Test>::get(&native).unwrap().public, replacement);

        // 2. H160 V1 migrated account -> Native recovery clears both MigratedAccounts and MigratedH160.
        let h160_native = sp_core::H160::repeat_byte(0x41);
        let mapped_native = mapped(h160_native);
        MigratedAccounts::<Test>::insert(&mapped_native, ());
        MigratedH160::<Test>::insert(h160_native, &mapped_native);
        BindingH160OfAccount::<Test>::insert(&mapped_native, h160_native);
        assert!(PqKeys::is_migrated(&mapped_native));
        assert!(PqKeys::is_h160_migrated(&h160_native));
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::Native(mapped_native.clone()),
            PqScheme::MlDsa65,
            replacement.clone(),
        ));
        assert!(!MigratedAccounts::<Test>::contains_key(&mapped_native));
        assert!(!MigratedH160::<Test>::contains_key(h160_native));
        assert!(!PqKeys::is_migrated(&mapped_native));
        assert!(!PqKeys::is_h160_migrated(&h160_native));
        assert_eq!(
            PqKeyOfH160::<Test>::get(h160_native).unwrap().public,
            replacement
        );

        // 3. H160 V1 migrated account -> H160 recovery clears both MigratedAccounts and MigratedH160.
        let h160_target = sp_core::H160::repeat_byte(0x42);
        let mapped_target = mapped(h160_target);
        MigratedAccounts::<Test>::insert(&mapped_target, ());
        MigratedH160::<Test>::insert(h160_target, &mapped_target);
        BindingH160OfAccount::<Test>::insert(&mapped_target, h160_target);
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::H160(h160_target),
            PqScheme::MlDsa65,
            replacement.clone(),
        ));
        assert!(!MigratedAccounts::<Test>::contains_key(&mapped_target));
        assert!(!MigratedH160::<Test>::contains_key(h160_target));
        assert!(!PqKeys::is_migrated(&mapped_target));
        assert!(!PqKeys::is_h160_migrated(&h160_target));
        assert_eq!(
            PqKeyOfH160::<Test>::get(h160_target).unwrap().public,
            replacement
        );

        // 4. Defense-in-depth: is_migrated / is_h160_migrated return false if a PQ key exists.
        MigratedAccounts::<Test>::insert(&mapped_target, ());
        MigratedH160::<Test>::insert(h160_target, &mapped_target);
        assert!(!PqKeys::is_migrated(&mapped_target));
        assert!(!PqKeys::is_h160_migrated(&h160_target));
    });
}
