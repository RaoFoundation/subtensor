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

// PROTECTED_REGRESSION: legacy raw-key receipts must never be accepted by commitment migration calls or current-guest commitment verification, preventing front-run permanent account bricking; changes require explicit human approval.
#[test]
fn legacy_raw_key_receipts_are_rejected_by_commitment_verification() {
    use crate::{
        EvmMigrationProofJournal, KeyAlg, KeyCommitment, MigrationProofJournal,
        MigrationProofStatement, MigrationProofVerifier, Risc0Verifier, SeedStatement,
    };

    // 1. Mini-secret legacy raw-key receipt cannot satisfy commitment verification
    let legacy_mini_receipt = include_bytes!("fixtures/r0-mini-secret-succinct.borsh");
    let legacy_mini_journal = include_bytes!("fixtures/r0-mini-secret-journal.bin");
    assert!(Risc0Verifier::verify_legacy_statement(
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
    assert!(Risc0Verifier::verify_legacy_statement(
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
    assert!(Risc0Verifier::verify_legacy_statement(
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
