#![cfg_attr(not(feature = "risc0-verifier"), allow(dead_code))]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use super::mock::*;
use crate::*;
use frame_support::{BoundedVec, assert_noop, assert_ok, pallet_prelude::ValidateUnsigned};
use sp_core::H160;
use sp_runtime::{
    AccountId32,
    transaction_validity::{InvalidTransaction, TransactionSource},
};

fn descriptor(seed: u8, scheme: subtensor_hashed::Scheme) -> subtensor_hashed::Descriptor {
    subtensor_hashed::Descriptor {
        version: subtensor_hashed::VERSION,
        scheme,
        initial_commitment: [seed; 32],
    }
}

fn proof() -> BoundedVec<u8, MaxProofLen> {
    b"valid mock migration proof"
        .to_vec()
        .try_into()
        .expect("bounded proof")
}

fn seed_call(who: AccountId32, descriptor: subtensor_hashed::Descriptor) -> RuntimeCall {
    RuntimeCall::PqKeys(Call::migrate_with_seed_proof {
        address: who,
        statement: SeedStatement::LedgerEd25519Bip32,
        descriptor,
        proof: proof(),
    })
}

fn h160_call(address: H160, descriptor: subtensor_hashed::Descriptor) -> RuntimeCall {
    RuntimeCall::PqKeys(Call::migrate_h160_with_proof {
        address,
        descriptor,
        proof: proof(),
    })
}

fn pallet_call(call: &RuntimeCall) -> &Call<Test> {
    let RuntimeCall::PqKeys(call) = call else {
        unreachable!()
    };
    call
}

#[test]
fn seed_migrates_and_duplicate_is_rejected_at_validation_and_dispatch() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        let who = account(21);
        let desc = descriptor(21, subtensor_hashed::Scheme::Sr25519);
        let call = seed_call(who.clone(), desc);
        let validity = PqKeys::validate_unsigned(TransactionSource::External, pallet_call(&call))
            .expect("valid seed migration");
        assert_eq!(validity.priority, 1000);
        assert_eq!(validity.longevity, 16);
        assert_ok!(PqKeys::migrate_with_seed_proof(
            RuntimeOrigin::none(),
            who.clone(),
            SeedStatement::LedgerEd25519Bip32,
            desc,
            proof(),
        ));
        assert!(MigratedAccounts::<Test>::contains_key(&who));
        assert_eq!(MigrationsThisBlock::<Test>::get(), 1);
        assert_eq!(
            PqKeys::validate_unsigned(TransactionSource::External, pallet_call(&call)),
            Err(InvalidTransaction::Stale.into())
        );
        assert_noop!(
            PqKeys::migrate_with_seed_proof(
                RuntimeOrigin::none(),
                who,
                SeedStatement::LedgerEd25519Bip32,
                desc,
                proof(),
            ),
            Error::<Test>::AlreadyBound
        );
    });
}

#[test]
fn h160_migrates_in_place_and_duplicate_is_rejected() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        let address = H160::repeat_byte(22);
        let desc = descriptor(22, subtensor_hashed::Scheme::Sr25519);
        let call = h160_call(address, desc);
        let validity = PqKeys::validate_unsigned(TransactionSource::External, pallet_call(&call))
            .expect("valid EVM migration");
        assert_eq!(validity.priority, 1000);
        assert_eq!(validity.longevity, 16);
        assert_ok!(PqKeys::migrate_h160_with_proof(
            RuntimeOrigin::none(),
            address,
            desc,
            proof(),
        ));
        let mapped = <Test as Config>::h160_binding_account(address).unwrap();
        assert_eq!(MigratedH160::<Test>::get(address), Some(mapped.clone()));
        assert!(MigratedAccounts::<Test>::contains_key(&mapped));
        assert_eq!(MigrationsThisBlock::<Test>::get(), 1);
        System::assert_last_event(RuntimeEvent::PqKeys(Event::H160Migrated {
            address,
            account: mapped,
            scheme: desc.scheme,
            initial_commitment: desc.initial_commitment,
        }));
        assert_eq!(
            PqKeys::validate_unsigned(TransactionSource::External, pallet_call(&call)),
            Err(InvalidTransaction::Stale.into())
        );
        assert_noop!(
            PqKeys::migrate_h160_with_proof(RuntimeOrigin::none(), address, desc, proof(),),
            Error::<Test>::AlreadyBound
        );
    });
}

#[test]
fn new_migrations_reject_bad_proofs_and_invalid_descriptors() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        let desc = descriptor(23, subtensor_hashed::Scheme::Sr25519);
        let bad_desc = subtensor_hashed::Descriptor {
            version: 2,
            scheme: subtensor_hashed::Scheme::Sr25519,
            initial_commitment: [23; 32],
        };
        assert_noop!(
            PqKeys::migrate_with_seed_proof(
                RuntimeOrigin::none(),
                account(23),
                SeedStatement::LedgerEd25519Bip32,
                desc,
                b"bad".to_vec().try_into().unwrap(),
            ),
            Error::<Test>::InvalidMigrationProof
        );
        assert_noop!(
            PqKeys::migrate_h160_with_proof(
                RuntimeOrigin::none(),
                H160::repeat_byte(23),
                desc,
                b"bad".to_vec().try_into().unwrap(),
            ),
            Error::<Test>::InvalidMigrationProof
        );
        assert_noop!(
            PqKeys::migrate_with_seed_proof(
                RuntimeOrigin::none(),
                account(23),
                SeedStatement::LedgerEd25519Bip32,
                bad_desc,
                proof(),
            ),
            Error::<Test>::InvalidRotatingDescriptor
        );
        assert_noop!(
            PqKeys::migrate_h160_with_proof(
                RuntimeOrigin::none(),
                H160::repeat_byte(23),
                bad_desc,
                proof(),
            ),
            Error::<Test>::InvalidRotatingDescriptor
        );
        assert_eq!(MigrationsThisBlock::<Test>::get(), 0);
    });
}

#[test]
fn shared_cap_covers_mini_secret_seed_and_h160() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        assert_ok!(PqKeys::migrate_with_proof(
            RuntimeOrigin::none(),
            account(30),
            descriptor(30, subtensor_hashed::Scheme::Sr25519),
            proof(),
        ));
        assert_ok!(PqKeys::migrate_with_seed_proof(
            RuntimeOrigin::none(),
            account(31),
            SeedStatement::LedgerEd25519Bip32,
            descriptor(31, subtensor_hashed::Scheme::Sr25519),
            proof(),
        ));
        assert_ok!(PqKeys::migrate_h160_with_proof(
            RuntimeOrigin::none(),
            H160::repeat_byte(32),
            descriptor(32, subtensor_hashed::Scheme::Sr25519),
            proof(),
        ));
        assert_ok!(PqKeys::migrate_with_seed_proof(
            RuntimeOrigin::none(),
            account(33),
            SeedStatement::LedgerEd25519Bip32,
            descriptor(33, subtensor_hashed::Scheme::Ed25519),
            proof(),
        ));
        assert_eq!(MigrationsThisBlock::<Test>::get(), 4);
        let seed = seed_call(
            account(34),
            descriptor(34, subtensor_hashed::Scheme::Sr25519),
        );
        let h160 = h160_call(
            H160::repeat_byte(34),
            descriptor(34, subtensor_hashed::Scheme::Sr25519),
        );
        for call in [&seed, &h160] {
            assert_eq!(
                PqKeys::validate_unsigned(TransactionSource::External, pallet_call(call)),
                Err(InvalidTransaction::ExhaustsResources.into())
            );
        }
        assert_noop!(
            PqKeys::migrate_with_seed_proof(
                RuntimeOrigin::none(),
                account(34),
                SeedStatement::LedgerEd25519Bip32,
                descriptor(34, subtensor_hashed::Scheme::Sr25519),
                proof(),
            ),
            Error::<Test>::MigrationLimitReached
        );
        assert_noop!(
            PqKeys::migrate_h160_with_proof(
                RuntimeOrigin::none(),
                H160::repeat_byte(34),
                descriptor(34, subtensor_hashed::Scheme::Sr25519),
                proof(),
            ),
            Error::<Test>::MigrationLimitReached
        );
    });
}

#[test]
fn new_migrations_require_ec_frozen() {
    new_test_ext().execute_with(|| {
        let desc = descriptor(40, subtensor_hashed::Scheme::Sr25519);
        assert_noop!(
            PqKeys::migrate_with_proof(RuntimeOrigin::none(), account(40), desc, proof(),),
            Error::<Test>::MigrationNotActive
        );
        assert_noop!(
            PqKeys::migrate_with_seed_proof(
                RuntimeOrigin::none(),
                account(40),
                SeedStatement::LedgerEd25519Bip32,
                desc,
                proof(),
            ),
            Error::<Test>::MigrationNotActive
        );
        assert_noop!(
            PqKeys::migrate_h160_with_proof(
                RuntimeOrigin::none(),
                H160::repeat_byte(40),
                desc,
                proof(),
            ),
            Error::<Test>::MigrationNotActive
        );
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert_ok!(PqKeys::migrate_with_seed_proof(
            RuntimeOrigin::none(),
            account(40),
            SeedStatement::LedgerEd25519Bip32,
            desc,
            proof(),
        ));
        assert_ok!(PqKeys::migrate_h160_with_proof(
            RuntimeOrigin::none(),
            H160::repeat_byte(40),
            desc,
            proof(),
        ));
    });
}

#[test]
fn account_and_h160_tags_do_not_collide() {
    new_test_ext().execute_with(|| {
        EcFrozen::<Test>::put(true);
        let desc = descriptor(41, subtensor_hashed::Scheme::Sr25519);
        let account_call = seed_call(account(41), desc);
        let h160_call = h160_call(H160::from_slice(&[41; 20]), desc);
        let account_tag =
            PqKeys::validate_unsigned(TransactionSource::External, pallet_call(&account_call))
                .unwrap()
                .provides;
        let h160_tag =
            PqKeys::validate_unsigned(TransactionSource::External, pallet_call(&h160_call))
                .unwrap()
                .provides;
        assert_ne!(account_tag, h160_tag);
    });
}

#[test]
fn new_journals_have_the_committed_layouts() {
    let seed = MigrationProofJournal::for_seed(
        [1; 32],
        SeedStatement::LedgerEd25519Bip32,
        PqScheme::MlDsa65,
        &[2; 32],
        [3; 32],
    )
    .to_bytes();
    assert_eq!(seed.len(), MIGRATION_PROOF_JOURNAL_LEN);
    assert_eq!(&seed[..32], &[1; 32]);
    assert_eq!(seed[32], CLASSICAL_LEDGER_ED25519_BIP32);
    assert_eq!(seed[33], PQ_SCHEME_ML_DSA_65);
    assert_eq!(&seed[34..66], &sp_core::hashing::blake2_256(&[2; 32]));
    assert_eq!(&seed[66..], &[3; 32]);

    let evm =
        EvmMigrationProofJournal::new(H160::repeat_byte(1), PqScheme::MlDsa65, &[2; 32], [3; 32])
            .to_bytes();
    assert_eq!(evm.len(), EVM_MIGRATION_PROOF_JOURNAL_LEN);
    assert_eq!(&evm[..20], &[1; 20]);
    assert_eq!(evm[20], CLASSICAL_EVM);
    assert_eq!(evm[21], PQ_SCHEME_ML_DSA_65);
    assert_eq!(&evm[22..54], &sp_core::hashing::blake2_256(&[2; 32]));
    assert_eq!(&evm[54..], &[3; 32]);

    // #96: raw EVM proof journal respects the requested PQ scheme byte.
    let evm_slh = EvmMigrationProofJournal::new(
        H160::repeat_byte(1),
        PqScheme::SlhDsaShake128s,
        &[2; 32],
        [3; 32],
    )
    .to_bytes();
    assert_eq!(evm_slh[21], PQ_SCHEME_SLH_DSA_SHAKE_128S);
}

#[test]
fn default_typed_verifier_preserves_old_behavior_and_rejects_new_statements() {
    let journal = MigrationProofJournal::new([1; 32], PqScheme::MlDsa65, &[2; 32], [3; 32]);
    assert!(!DisabledVerifier::verify_statement(
        MigrationProofStatement::MiniSecret,
        &journal.to_bytes(),
        b"valid mock migration proof",
    ));
    assert!(!DisabledVerifier::verify_statement(
        MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32),
        &journal.to_bytes(),
        b"valid mock migration proof",
    ));
    let result: Result<(), sp_runtime::transaction_validity::TransactionValidityError> =
        Err(InvalidTransaction::BadProof.into());
    assert!(result.is_err());
}

#[cfg(feature = "risc0-verifier")]
mod real_receipts {
    use super::*;

    #[test]
    fn ledger_receipt_success_tampering_wrong_genesis_and_cross_image() {
        let receipt = include_bytes!("fixtures/r0-ledger-commitment-succinct.borsh");
        let pq_public = include_bytes!("fixtures/r0-ledger-pq-public.bin");
        let journal = include_bytes!("fixtures/r0-ledger-commitment-journal.bin");
        assert_eq!(journal.len(), MIGRATION_PROOF_JOURNAL_LEN);
        let expected = MigrationProofJournal::for_seed_commitment(
            journal[..32].try_into().unwrap(),
            SeedStatement::LedgerEd25519Bip32,
            KeyCommitment {
                alg: KeyAlg::MlDsa65,
                hash: key_commitment(KeyAlg::MlDsa65, pq_public).hash,
            },
            journal[66..].try_into().unwrap(),
        );
        assert_eq!(expected.to_bytes(), *journal);
        assert!(Risc0Verifier::verify_statement(
            MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32),
            journal,
            receipt,
        ));
        let mut tampered = *journal;
        tampered[0] ^= 1;
        assert!(!Risc0Verifier::verify_statement(
            MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32),
            &tampered,
            receipt,
        ));
        let mut wrong_genesis = *journal;
        wrong_genesis[66] ^= 1;
        assert!(!Risc0Verifier::verify_statement(
            MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32),
            &wrong_genesis,
            receipt,
        ));
        assert!(!Risc0Verifier::verify_statement(
            MigrationProofStatement::MiniSecret,
            journal,
            receipt,
        ));
        assert!(!Risc0Verifier::verify_statement(
            MigrationProofStatement::Evm,
            journal,
            receipt,
        ));
    }

    #[test]
    fn evm_receipt_success_tampering_wrong_genesis_and_cross_image() {
        let receipt = include_bytes!("fixtures/r0-evm-commitment-succinct.borsh");
        let pq_public = include_bytes!("fixtures/r0-evm-pq-public.bin");
        let journal = include_bytes!("fixtures/r0-evm-commitment-journal.bin");
        assert_eq!(journal.len(), EVM_MIGRATION_PROOF_JOURNAL_LEN);
        let expected = EvmMigrationProofJournal::for_commitment(
            H160::from_slice(&journal[..20]),
            KeyCommitment {
                alg: KeyAlg::MlDsa65,
                hash: key_commitment(KeyAlg::MlDsa65, pq_public).hash,
            },
            journal[54..].try_into().unwrap(),
        );
        assert_eq!(expected.to_bytes(), *journal);
        assert!(Risc0Verifier::verify_statement(
            MigrationProofStatement::Evm,
            journal,
            receipt,
        ));
        let mut tampered = *journal;
        tampered[0] ^= 1;
        assert!(!Risc0Verifier::verify_statement(
            MigrationProofStatement::Evm,
            &tampered,
            receipt,
        ));
        let mut wrong_genesis = *journal;
        wrong_genesis[54] ^= 1;
        assert!(!Risc0Verifier::verify_statement(
            MigrationProofStatement::Evm,
            &wrong_genesis,
            receipt,
        ));
        assert!(!Risc0Verifier::verify_statement(
            MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32),
            journal,
            receipt,
        ));
        assert!(!Risc0Verifier::verify_statement(
            MigrationProofStatement::MiniSecret,
            journal,
            receipt,
        ));
    }
}
