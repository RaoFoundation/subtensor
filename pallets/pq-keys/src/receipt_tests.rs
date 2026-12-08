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
fn legacy_receipt_is_rejected_on_commitment_verifier_path() {
    use crate::proof::{MigrationProofVerifier, Risc0Verifier};
    let legacy_journal: &[u8; 98] = include_bytes!("fixtures/r0-mini-secret-journal.bin")
        .as_slice()
        .try_into()
        .unwrap();
    let legacy_receipt = include_bytes!("fixtures/r0-mini-secret-succinct.borsh");
    assert!(Risc0Verifier::verify(legacy_journal, legacy_receipt));
    assert!(!Risc0Verifier::verify_commitment(
        legacy_journal,
        legacy_receipt
    ));
}
