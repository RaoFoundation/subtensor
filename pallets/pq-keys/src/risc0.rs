//! Dependency-minimal RISC Zero receipt verification shared by the pallet and
//! the no_std Wasm benchmark. Keep this module independent of FRAME.
use borsh::BorshDeserialize;
use risc0_zkvm::{InnerReceipt, MaybePruned, Receipt, ReceiptClaim, sha::Digestible};

/// SHA-256 image ID of the RISC Zero 3.1.0 mini-secret guest in
/// `tools/pq-migration-prover`; upgrade only with a reviewed guest change.
/// SHA-256 image ID of the pre-commitment mini-secret guest. Its legacy migration
/// receipts prove the raw public-key journal; new receipts use the rebuilt guest.
pub const RISC0_LEGACY_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x53, 0x3b, 0x08, 0x7d, 0xc6, 0xce, 0x93, 0x43, 0xd2, 0x11, 0x62, 0x3e, 0xb9, 0xe0, 0xbc, 0x82,
    0xa3, 0x30, 0x79, 0x14, 0x79, 0xf1, 0xfd, 0xd3, 0x21, 0xdf, 0x19, 0xb2, 0xe8, 0xc4, 0x1a, 0xcc,
];
pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x46, 0xf4, 0x1e, 0xf9, 0xa6, 0xd4, 0xd2, 0x6d, 0x73, 0x51, 0x48, 0x4b, 0x7f, 0xe1, 0x04, 0x68,
    0xaa, 0xb0, 0x27, 0x49, 0x0c, 0xd3, 0xcd, 0xbe, 0x47, 0xf8, 0xe7, 0x23, 0x7d, 0xb1, 0xa2, 0x00,
];
/// SHA-256 image ID of the reviewed Ledger Ed25519 BIP32 guest.
pub const RISC0_LEDGER_SEED_IMAGE_ID: [u8; 32] = [
    0x10, 0x46, 0xdb, 0x44, 0x6d, 0x4a, 0xb0, 0x73, 0x0c, 0x93, 0x75, 0x7a, 0x87, 0xb9, 0xe5, 0xad,
    0xb3, 0x2a, 0x0a, 0x22, 0xf6, 0xef, 0xa0, 0x82, 0xf3, 0xb7, 0x44, 0x29, 0xe0, 0xa0, 0x91, 0x27,
];
/// SHA-256 image ID of the reviewed EVM guest.
pub const RISC0_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0x0d, 0x36, 0x44, 0xb4, 0x50, 0x79, 0x82, 0x7b, 0x55, 0x29, 0x7c, 0xdf, 0x59, 0xd5, 0xb2, 0x97,
    0xef, 0xee, 0xcd, 0x32, 0x60, 0x24, 0x0c, 0xa7, 0x4a, 0xde, 0xa3, 0x7e, 0xb9, 0x1b, 0x30, 0x95,
];
/// Bounded calldata must include the 223,371-byte Borsh receipt of the benchmark guest.
pub const MAX_RISC0_RECEIPT_LEN: usize = 256 * 1024;

pub fn verify_image(journal: &[u8], proof: &[u8], image_id: [u8; 32]) -> bool {
    if proof.is_empty() || proof.len() > MAX_RISC0_RECEIPT_LEN {
        return false;
    }
    let Ok(receipt) = Receipt::try_from_slice(proof) else {
        return false;
    };
    if receipt.journal.bytes.as_slice() != journal {
        return false;
    }
    let InnerReceipt::Succinct(inner) = receipt.inner else {
        return false;
    };
    let expected = ReceiptClaim::ok(
        risc0_zkp::core::digest::Digest::from(image_id),
        MaybePruned::Pruned(journal.digest()),
    );
    inner.verify_integrity().is_ok() && inner.claim.digest() == expected.digest()
}

/// Statement bytes are the protocol journal bytes, not SCALE enum discriminants.
pub fn verify_statement(statement: u8, journal: &[u8], proof: &[u8]) -> bool {
    let image_id = match statement {
        0 => RISC0_MIGRATION_IMAGE_ID,
        2 => RISC0_LEDGER_SEED_IMAGE_ID,
        0x10 => RISC0_EVM_SEED_IMAGE_ID,
        _ => return false,
    };
    verify_image(journal, proof, image_id)
}
