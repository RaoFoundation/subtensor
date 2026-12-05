//! Dependency-minimal RISC Zero receipt verification shared by the pallet and
//! the no_std Wasm benchmark. Keep this module independent of FRAME.
use borsh::BorshDeserialize;
use risc0_zkvm::{InnerReceipt, MaybePruned, Receipt, ReceiptClaim, sha::Digestible};

/// SHA-256 image ID of the RISC Zero 3.1.0 mini-secret guest in
/// `tools/pq-migration-prover`; upgrade only with a reviewed guest change.
pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x63, 0xf3, 0x6e, 0x60, 0x4d, 0x0d, 0x78, 0xd9, 0x79, 0xc0, 0x55, 0x4f, 0x66, 0xdc, 0x6c, 0xaa,
    0x65, 0xf4, 0xc6, 0x9c, 0x58, 0xf7, 0xcb, 0xad, 0x15, 0x4e, 0xe5, 0x62, 0xe0, 0x51, 0x43, 0xa7,
];
/// SHA-256 image ID of the reviewed Ledger Ed25519 BIP32 guest.
pub const RISC0_LEDGER_SEED_IMAGE_ID: [u8; 32] = [
    0xda, 0x0c, 0x14, 0xd2, 0xbf, 0x86, 0x83, 0x96, 0xd7, 0x44, 0x69, 0x59, 0xaf, 0xb2, 0x00, 0x9b,
    0x4b, 0xb1, 0x58, 0x03, 0x3d, 0x05, 0x64, 0x88, 0x5f, 0x38, 0x0b, 0x3b, 0xa6, 0xaf, 0x18, 0x66,
];
/// SHA-256 image ID of the reviewed EVM guest.
pub const RISC0_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0xfb, 0xf3, 0x10, 0xf8, 0xcd, 0x94, 0xa1, 0x33, 0xab, 0x91, 0xcc, 0xa6, 0xcb, 0xd3, 0xbd, 0xf4,
    0x6a, 0x9a, 0x65, 0x37, 0x0b, 0x56, 0x12, 0xa0, 0x1a, 0xfa, 0xe3, 0xb9, 0xd2, 0xbd, 0x2d, 0xc3,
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
