//! Dependency-minimal RISC Zero receipt verification shared by the pallet and
//! the no_std Wasm benchmark. Keep this module independent of FRAME.
use borsh::BorshDeserialize;
use risc0_zkvm::{InnerReceipt, MaybePruned, Receipt, ReceiptClaim, sha::Digestible};

/// SHA-256 image ID of the RISC Zero 3.1.0 mini-secret guest in
/// `tools/pq-migration-prover`; upgrade only with a reviewed guest change.
pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x53, 0x3b, 0x08, 0x7d, 0xc6, 0xce, 0x93, 0x43, 0xd2, 0x11, 0x62, 0x3e, 0xb9, 0xe0, 0xbc, 0x82,
    0xa3, 0x30, 0x79, 0x14, 0x79, 0xf1, 0xfd, 0xd3, 0x21, 0xdf, 0x19, 0xb2, 0xe8, 0xc4, 0x1a, 0xcc,
];
/// SHA-256 image ID of the reviewed Ledger Ed25519 BIP32 guest.
pub const RISC0_LEDGER_SEED_IMAGE_ID: [u8; 32] = [
    0x69, 0x7d, 0xec, 0xca, 0x6b, 0x93, 0x3c, 0x3f, 0xa0, 0xb6, 0x33, 0xc4, 0x5a, 0xf4, 0x0b, 0xde,
    0x6a, 0x8c, 0x20, 0xa6, 0x46, 0x24, 0xe1, 0xc4, 0x6d, 0xc5, 0x4f, 0x5b, 0x86, 0x92, 0x9e, 0xf2,
];
/// SHA-256 image ID of the reviewed EVM guest.
pub const RISC0_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0xf8, 0x97, 0xda, 0x54, 0x8b, 0x85, 0x15, 0x41, 0xf8, 0x8c, 0xba, 0xfc, 0x63, 0x59, 0x80, 0xa4,
    0xab, 0xcb, 0x5f, 0x1e, 0x5e, 0x51, 0xb5, 0xd3, 0xe2, 0x67, 0x59, 0x40, 0xb4, 0x55, 0x9d, 0x1d,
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
