#![cfg(feature = "risc0-verifier")]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use crate::risc0::*;

// PROTECTED_REGRESSION: valid rolling-commitment receipts pass inexpensive envelope checks before full verification; changes require explicit human approval.
#[test]
fn p384_commitment_receipt_has_valid_shape() {
    let receipt = include_bytes!("fixtures/r0-p384-rolling-succinct.borsh");
    assert!(valid_proof_shape(receipt));
}

// PROTECTED_REGRESSION: receipts from the unsound 3.1 circuits must fail under the fixed verifier even for a matching commitment journal; changes require explicit human approval.
#[test]
fn old_commitment_receipt_is_rejected_after_verifier_upgrade() {
    let journal = include_bytes!("fixtures/r0-v31-mini-secret-commitment-journal.bin");
    let old_receipt = include_bytes!("fixtures/r0-v31-mini-secret-commitment-succinct.borsh");
    assert!(valid_proof_shape(old_receipt));
    assert!(!verify_image(
        journal,
        old_receipt,
        RISC0_MIGRATION_IMAGE_ID
    ));
    assert!(!verify_image(
        journal,
        old_receipt,
        [
            0x9f, 0x6c, 0x61, 0x2d, 0xbd, 0x09, 0x23, 0xa2, 0x27, 0xc3, 0xde, 0xc5, 0x3a, 0x2b,
            0xc5, 0x87, 0xf1, 0xe1, 0xee, 0xad, 0xd6, 0x92, 0x73, 0x6c, 0xa0, 0xf3, 0x91, 0x9d,
            0x43, 0x77, 0x25, 0x34,
        ],
    ));
}

// PROTECTED_REGRESSION: migration receipts use the exact succinct encoding and canonical claim; changes require explicit human approval.
#[test]
fn receipt_rejects_non_succinct_variants_and_trailing_bytes() {
    let journal = include_bytes!("fixtures/r0-mini-secret-commitment-journal.bin");
    let receipt = include_bytes!("fixtures/r0-mini-secret-commitment-succinct.borsh");
    assert!(verify_image(journal, receipt, RISC0_MIGRATION_IMAGE_ID));
    assert!(valid_proof_shape(receipt));
    for tag in [0, 2, 3, u8::MAX] {
        let mut invalid = receipt.to_vec();
        invalid[0] = tag;
        assert!(!verify_image(journal, &invalid, RISC0_MIGRATION_IMAGE_ID));
        assert!(!valid_proof_shape(&invalid));
    }
    let mut trailing = receipt.to_vec();
    trailing.push(0);
    assert!(!verify_image(journal, &trailing, RISC0_MIGRATION_IMAGE_ID));
    assert!(!valid_proof_shape(&trailing));
}

#[test]
fn receipt_shape_and_metadata_are_checked() {
    let journal = include_bytes!("fixtures/r0-mini-secret-commitment-journal.bin");
    let receipt = include_bytes!("fixtures/r0-mini-secret-commitment-succinct.borsh");
    let hashfn = borsh::to_vec(&"poseidon2".to_owned()).unwrap();
    let suite = receipt
        .windows(hashfn.len())
        .position(|window| window == hashfn)
        .expect("fixture hash suite");
    let mut bad_suite = receipt.to_vec();
    bad_suite[suite] = b'X';
    assert!(!verify_image(journal, &bad_suite, RISC0_MIGRATION_IMAGE_ID));
    assert!(!valid_proof_shape(&bad_suite));

    // The Merkle proof index follows the fixed-size verifier parameters; the
    // control-inclusion vector length follows that u32 index.
    let depth_offset = suite + hashfn.len() + 32 + 4;
    assert_eq!(
        &receipt[depth_offset..depth_offset + 4],
        &8u32.to_le_bytes()
    );
    let mut bad_depth = receipt.to_vec();
    bad_depth[depth_offset..depth_offset + 4].copy_from_slice(&7u32.to_le_bytes());
    assert!(!verify_image(journal, &bad_depth, RISC0_MIGRATION_IMAGE_ID));
    assert!(!valid_proof_shape(&bad_depth));
}

#[test]
fn unreduced_poseidon2_digest_in_merkle_proof_is_rejected_without_panicking() {
    let journal = include_bytes!("fixtures/r0-mini-secret-commitment-journal.bin");
    let receipt = include_bytes!("fixtures/r0-mini-secret-commitment-succinct.borsh");
    let hashfn = borsh::to_vec(&"poseidon2".to_owned()).unwrap();
    let suite = receipt
        .windows(hashfn.len())
        .position(|window| window == hashfn)
        .expect("fixture hash suite");
    // Layout after hashfn: verifier_parameters (32) | index (u32) | digests_len (u32) | digests[0..8]
    let index_offset = suite + hashfn.len() + 32;
    let first_digest_offset = index_offset + 8;

    let mut unreduced_digest = receipt.to_vec();
    unreduced_digest[first_digest_offset..first_digest_offset + 4]
        .copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!valid_proof_shape(&unreduced_digest));
    assert!(!verify_image(
        journal,
        &unreduced_digest,
        RISC0_MIGRATION_IMAGE_ID
    ));

    let mut out_of_range_index = receipt.to_vec();
    out_of_range_index[index_offset..index_offset + 4].copy_from_slice(&(1u32 << 8).to_le_bytes());
    assert!(!valid_proof_shape(&out_of_range_index));
    assert!(!verify_image(
        journal,
        &out_of_range_index,
        RISC0_MIGRATION_IMAGE_ID
    ));
}

// PROTECTED_REGRESSION: legacy 3.1 raw-key receipts must never authorize migration after the 3.2 verifier upgrade; changes require explicit human approval.
#[test]
fn legacy_raw_key_receipts_are_rejected_by_commitment_verification() {
    use crate::{
        EvmMigrationProofJournal, KeyAlg, KeyCommitment, MigrationProofJournal,
        MigrationProofStatement, MigrationProofVerifier, Risc0Verifier, SeedStatement,
    };

    // 1. Mini-secret legacy raw-key receipt cannot satisfy commitment verification
    let legacy_mini_receipt = include_bytes!("fixtures/r0-mini-secret-succinct.borsh");
    let legacy_mini_journal = include_bytes!("fixtures/r0-mini-secret-journal.bin");
    assert!(!Risc0Verifier::verify_legacy_statement(
        MigrationProofStatement::MiniSecret,
        legacy_mini_journal,
        legacy_mini_receipt
    ));
    assert!(!Risc0Verifier::verify_commitment_statement(
        MigrationProofStatement::MiniSecret,
        legacy_mini_journal,
        legacy_mini_receipt
    ));
    let forged_mini = MigrationProofJournal::for_commitment(
        legacy_mini_journal[..32].try_into().unwrap(),
        KeyCommitment {
            alg: KeyAlg::MlDsa65,
            hash: sp_core::H256::from_slice(&legacy_mini_journal[34..66]),
        },
        legacy_mini_journal[66..].try_into().unwrap(),
    )
    .to_bytes();
    assert_eq!(forged_mini, *legacy_mini_journal);
    assert!(!Risc0Verifier::verify_commitment_statement(
        MigrationProofStatement::MiniSecret,
        &forged_mini,
        legacy_mini_receipt
    ));

    // 2. Ledger seed legacy raw-key receipt cannot satisfy commitment verification
    let legacy_ledger_receipt = include_bytes!("fixtures/r0-ledger-succinct.borsh");
    let legacy_ledger_journal = include_bytes!("fixtures/r0-ledger-journal.bin");
    assert!(!Risc0Verifier::verify_legacy_statement(
        MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32),
        legacy_ledger_journal,
        legacy_ledger_receipt
    ));
    assert!(!Risc0Verifier::verify_commitment_statement(
        MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32),
        legacy_ledger_journal,
        legacy_ledger_receipt
    ));

    // 3. EVM seed legacy raw-key receipt cannot satisfy commitment verification
    let legacy_evm_receipt = include_bytes!("fixtures/r0-evm-succinct.borsh");
    let legacy_evm_journal = include_bytes!("fixtures/r0-evm-journal.bin");
    assert!(!Risc0Verifier::verify_legacy_statement(
        MigrationProofStatement::Evm,
        legacy_evm_journal,
        legacy_evm_receipt
    ));
    let forged_evm = EvmMigrationProofJournal::for_commitment(
        sp_core::H160::from_slice(&legacy_evm_journal[..20]),
        KeyCommitment {
            alg: KeyAlg::MlDsa65,
            hash: sp_core::H256::from_slice(&legacy_evm_journal[22..54]),
        },
        legacy_evm_journal[54..].try_into().unwrap(),
    )
    .to_bytes();
    assert_eq!(forged_evm, *legacy_evm_journal);
    assert!(!Risc0Verifier::verify_commitment_statement(
        MigrationProofStatement::Evm,
        &forged_evm,
        legacy_evm_receipt
    ));
}

#[test]
fn hashed_v1_rotating_receipts_verify_and_reject_tampering_and_cross_domain() {
    use crate::{
        EvmMigrationProofJournal, MigrationProofJournal, MigrationProofStatement,
        MigrationProofVerifier, Risc0Verifier, SeedStatement,
    };
    use codec::Decode;

    // 1. Mini-secret (Sr25519) -> HashedV1 Sr25519
    let mini_receipt = include_bytes!("fixtures/r0-hashed-v1-mini-secret-succinct.borsh");
    let mini_journal = include_bytes!("fixtures/r0-hashed-v1-mini-secret-journal.bin");
    let mini_desc = subtensor_hashed::Descriptor::decode(
        &mut &include_bytes!("fixtures/r0-hashed-v1-mini-secret-descriptor.bin")[..],
    )
    .unwrap();
    let expected_mini = MigrationProofJournal::for_hashed_v1(
        mini_journal[..32].try_into().unwrap(),
        &mini_desc,
        mini_journal[66..].try_into().unwrap(),
    )
    .to_bytes();
    assert_eq!(expected_mini, *mini_journal);
    assert!(valid_proof_shape(mini_receipt));
    assert!(Risc0Verifier::verify_rotating_statement(
        MigrationProofStatement::MiniSecret,
        mini_journal,
        mini_receipt,
    ));
    // A commitment journal (alg = MlDsa65 or P384Rolling) cannot reuse a HashedV1 rotating receipt,
    // because byte 33 commits to the distinct HashedV1 target tag (3/4 vs 0/1).
    for alg in [crate::KeyAlg::MlDsa65, crate::KeyAlg::P384Rolling] {
        let forged_commitment = MigrationProofJournal::for_commitment(
            mini_journal[..32].try_into().unwrap(),
            crate::KeyCommitment {
                alg,
                hash: sp_core::H256::from_slice(&mini_journal[34..66]),
            },
            mini_journal[66..].try_into().unwrap(),
        )
        .to_bytes();
        assert!(!Risc0Verifier::verify_commitment_statement(
            MigrationProofStatement::MiniSecret,
            &forged_commitment,
            mini_receipt,
        ));
    }
    // Cross-domain: legacy C-guest commitment receipts cannot verify under verify_rotating_statement.
    assert!(!Risc0Verifier::verify_rotating_statement(
        MigrationProofStatement::MiniSecret,
        include_bytes!("fixtures/r0-mini-secret-commitment-journal.bin"),
        include_bytes!("fixtures/r0-mini-secret-commitment-succinct.borsh"),
    ));
    let mut tampered_mini = *mini_journal;
    tampered_mini[66] ^= 1;
    assert!(!Risc0Verifier::verify_rotating_statement(
        MigrationProofStatement::MiniSecret,
        &tampered_mini,
        mini_receipt,
    ));

    // 2. Ed25519 -> HashedV1 Ed25519
    let ed_receipt = include_bytes!("fixtures/r0-hashed-v1-ed25519-succinct.borsh");
    let ed_journal = include_bytes!("fixtures/r0-hashed-v1-ed25519-journal.bin");
    let ed_desc = subtensor_hashed::Descriptor::decode(
        &mut &include_bytes!("fixtures/r0-hashed-v1-ed25519-descriptor.bin")[..],
    )
    .unwrap();
    let expected_ed = MigrationProofJournal::for_ed25519_hashed_v1(
        ed_journal[..32].try_into().unwrap(),
        &ed_desc,
        ed_journal[66..].try_into().unwrap(),
    )
    .to_bytes();
    assert_eq!(expected_ed, *ed_journal);
    assert!(valid_proof_shape(ed_receipt));
    assert!(Risc0Verifier::verify_rotating_statement(
        MigrationProofStatement::MiniSecret,
        ed_journal,
        ed_receipt,
    ));

    // 3. Ledger Ed25519 BIP32 -> HashedV1 Sr25519
    let ledger_receipt = include_bytes!("fixtures/r0-hashed-v1-ledger-succinct.borsh");
    let ledger_journal = include_bytes!("fixtures/r0-hashed-v1-ledger-journal.bin");
    let ledger_desc = subtensor_hashed::Descriptor::decode(
        &mut &include_bytes!("fixtures/r0-hashed-v1-ledger-descriptor.bin")[..],
    )
    .unwrap();
    let expected_ledger = MigrationProofJournal::for_seed_hashed_v1(
        ledger_journal[..32].try_into().unwrap(),
        SeedStatement::LedgerEd25519Bip32,
        &ledger_desc,
        ledger_journal[66..].try_into().unwrap(),
    )
    .to_bytes();
    assert_eq!(expected_ledger, *ledger_journal);
    assert!(valid_proof_shape(ledger_receipt));
    assert!(Risc0Verifier::verify_rotating_statement(
        MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32),
        ledger_journal,
        ledger_receipt,
    ));

    // 4. EVM secp256k1 -> HashedV1 Sr25519
    let evm_receipt = include_bytes!("fixtures/r0-hashed-v1-evm-succinct.borsh");
    let evm_journal = include_bytes!("fixtures/r0-hashed-v1-evm-journal.bin");
    let evm_desc = subtensor_hashed::Descriptor::decode(
        &mut &include_bytes!("fixtures/r0-hashed-v1-evm-descriptor.bin")[..],
    )
    .unwrap();
    let expected_evm = EvmMigrationProofJournal::for_hashed_v1(
        sp_core::H160::from_slice(&evm_journal[..20]),
        &evm_desc,
        evm_journal[54..].try_into().unwrap(),
    )
    .to_bytes();
    assert_eq!(expected_evm, *evm_journal);
    assert!(valid_proof_shape(evm_receipt));
    assert!(Risc0Verifier::verify_rotating_statement(
        MigrationProofStatement::Evm,
        evm_journal,
        evm_receipt,
    ));
}

// Only the rotating migration may consume its guest's authenticated Sr25519 wallet journal.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn rotating_wallet_receipt_is_exclusive_to_the_rotating_verifier() {
    use crate::{MigrationProofStatement, MigrationProofVerifier, Risc0Verifier};

    let journal = include_bytes!("fixtures/r0-hashed-v1-mini-secret-journal.bin");
    let receipt = include_bytes!("fixtures/r0-hashed-v1-mini-secret-succinct.borsh");
    let statement = MigrationProofStatement::MiniSecret;
    assert!(Risc0Verifier::verify_rotating_statement(
        statement, journal, receipt
    ));
    assert!(!Risc0Verifier::verify_commitment_statement(
        statement, journal, receipt
    ));
}

#[test]
fn verify_statement_rejects_mismatched_selector_and_empty_journal() {
    use crate::risc0::{RISC0_MIGRATION_IMAGE_ID, verify_image, verify_statement};

    let mini_receipt = include_bytes!("fixtures/r0-hashed-v1-mini-secret-succinct.borsh");
    let mini_journal = include_bytes!("fixtures/r0-hashed-v1-mini-secret-journal.bin");
    let ledger_receipt = include_bytes!("fixtures/r0-hashed-v1-ledger-succinct.borsh");
    let ledger_journal = include_bytes!("fixtures/r0-hashed-v1-ledger-journal.bin");
    let evm_receipt = include_bytes!("fixtures/r0-hashed-v1-evm-succinct.borsh");
    let evm_journal = include_bytes!("fixtures/r0-hashed-v1-evm-journal.bin");

    // Valid matching statement selectors succeed.
    assert!(verify_statement(0, mini_journal, mini_receipt));
    assert!(verify_statement(2, ledger_journal, ledger_receipt));
    assert!(verify_statement(0x10, evm_journal, evm_receipt));

    // Shared mnemonic image must reject mismatched statement selectors.
    assert!(!verify_statement(1, mini_journal, mini_receipt));
    assert!(!verify_statement(2, mini_journal, mini_receipt));
    assert!(!verify_statement(0x10, mini_journal, mini_receipt));
    assert!(!verify_statement(0, ledger_journal, ledger_receipt));
    assert!(!verify_statement(0, evm_journal, evm_receipt));

    // Empty journals are always rejected (no envelope-byte equality bypass).
    assert!(!verify_image(&[], mini_receipt, RISC0_MIGRATION_IMAGE_ID));
    assert!(!verify_statement(0, &[], mini_receipt));
}
