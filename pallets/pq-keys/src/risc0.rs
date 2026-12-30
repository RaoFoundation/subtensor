//! Dependency-minimal RISC Zero receipt verification shared by the pallet and
//! the no_std Wasm benchmark. Keep this module independent of FRAME.
use borsh::BorshDeserialize;
use risc0_zkvm::{
    Journal, MaybePruned, ReceiptClaim, ReceiptMetadata, SuccinctReceipt, sha::Digestible,
};

/// Historical pre-commitment mini-secret guest image ID. Its 3.1 receipts are
/// rejected by the fixed verifier; new receipts use the rebuilt guest.
pub const RISC0_LEGACY_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x53, 0x3b, 0x08, 0x7d, 0xc6, 0xce, 0x93, 0x43, 0xd2, 0x11, 0x62, 0x3e, 0xb9, 0xe0, 0xbc, 0x82,
    0xa3, 0x30, 0x79, 0x14, 0x79, 0xf1, 0xfd, 0xd3, 0x21, 0xdf, 0x19, 0xb2, 0xe8, 0xc4, 0x1a, 0xcc,
];
pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [
    0xc3, 0x31, 0x51, 0xb7, 0x00, 0x12, 0xdf, 0x87, 0x33, 0x40, 0xfa, 0xe0, 0x1c, 0xd7, 0xbe, 0x80,
    0x8f, 0x8e, 0x80, 0x4d, 0x91, 0x53, 0xee, 0xb9, 0xbe, 0x4f, 0xb7, 0xa3, 0x46, 0x57, 0xea, 0x70,
];
/// Historical Ledger and EVM guest IDs remain pinned for parsing older records.
/// Their 3.1 receipts fail integrity verification under the fixed control root.
pub const RISC0_LEGACY_LEDGER_SEED_IMAGE_ID: [u8; 32] = [
    0x69, 0x7d, 0xec, 0xca, 0x6b, 0x93, 0x3c, 0x3f, 0xa0, 0xb6, 0x33, 0xc4, 0x5a, 0xf4, 0x0b, 0xde,
    0x6a, 0x8c, 0x20, 0xa6, 0x46, 0x24, 0xe1, 0xc4, 0x6d, 0xc5, 0x4f, 0x5b, 0x86, 0x92, 0x9e, 0xf2,
];
pub const RISC0_LEGACY_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0xf8, 0x97, 0xda, 0x54, 0x8b, 0x85, 0x15, 0x41, 0xf8, 0x8c, 0xba, 0xfc, 0x63, 0x59, 0x80, 0xa4,
    0xab, 0xcb, 0x5f, 0x1e, 0x5e, 0x51, 0xb5, 0xd3, 0xe2, 0x67, 0x59, 0x40, 0xb4, 0x55, 0x9d, 0x1d,
];
/// SHA-256 image ID of the reviewed Ledger Ed25519 BIP32 guest.
pub const RISC0_LEDGER_SEED_IMAGE_ID: [u8; 32] = [
    0x60, 0x0a, 0x44, 0x60, 0xf5, 0x6d, 0x83, 0xcd, 0xfb, 0x22, 0x25, 0x8e, 0x19, 0x4f, 0xf1, 0x22,
    0x02, 0xae, 0xec, 0xf2, 0xe6, 0xd1, 0x0d, 0x13, 0x4c, 0x74, 0x8c, 0x9a, 0x51, 0xac, 0x1c, 0x37,
];
/// SHA-256 image ID of the reviewed EVM guest.
pub const RISC0_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0x7b, 0xb0, 0xec, 0xdb, 0x32, 0x4d, 0xb9, 0xad, 0x0e, 0x62, 0x16, 0x29, 0x32, 0x2e, 0xb1, 0x14,
    0xdd, 0xb0, 0xbc, 0x82, 0x17, 0x1a, 0xb2, 0xaf, 0xf6, 0x80, 0xe2, 0xd7, 0xde, 0x6c, 0xf3, 0x9d,
];
/// SHA-256 image ID of the reviewed in-guest BIP-39 PBKDF2 + SURI + Ledger + EVM
/// migration guest (P-384, ML-DSA-65, SLH-DSA, and `HashedV1` Sr25519/Ed25519).
pub const RISC0_MNEMONIC_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x29, 0x7f, 0x80, 0xa8, 0xc1, 0x6e, 0x03, 0xa9, 0x62, 0x7b, 0x40, 0x2d, 0xd5, 0xdc, 0x03, 0x6c,
    0x39, 0xaa, 0x12, 0x50, 0xd2, 0xa4, 0xc4, 0x83, 0x51, 0xe6, 0xd4, 0x49, 0xc1, 0x9b, 0xe5, 0xdf,
];
/// Bounded calldata must include the 223,371-byte Borsh receipt of the benchmark guest.
pub const MAX_RISC0_RECEIPT_LEN: usize = 256 * 1024;

/// Baby Bear field modulus used by RISC Zero Poseidon2 digests.
const BABY_BEAR_PRIME: u32 = 0x7800_0001;

fn is_valid_poseidon2_digest(digest: &risc0_zkp::core::digest::Digest) -> bool {
    digest.as_words().iter().all(|&word| word < BABY_BEAR_PRIME)
}

/// Decode and compare every inexpensive receipt field before integrity verification.
fn decode_envelope(proof: &[u8]) -> Option<(SuccinctReceipt<ReceiptClaim>, Journal)> {
    if proof.len() > MAX_RISC0_RECEIPT_LEN {
        return None;
    }
    let (&tag, mut input) = proof.split_first()?;
    if tag != 1 {
        return None;
    }
    let (Ok(inner), Ok(encoded_journal), Ok(metadata)) = (
        SuccinctReceipt::<ReceiptClaim>::deserialize(&mut input),
        Journal::deserialize(&mut input),
        ReceiptMetadata::deserialize(&mut input),
    ) else {
        return None;
    };
    if !input.is_empty()
        || metadata.verifier_parameters != inner.verifier_parameters
        || inner.hashfn != "poseidon2"
        || inner.control_inclusion_proof.digests.len() != 8
        || inner.control_inclusion_proof.index >= (1u32 << 8)
        || !is_valid_poseidon2_digest(&inner.control_id)
        || !inner
            .control_inclusion_proof
            .digests
            .iter()
            .all(is_valid_poseidon2_digest)
    {
        return None;
    }
    Some((inner, encoded_journal))
}

fn decode_receipt_any(
    journal: &[u8],
    proof: &[u8],
    image_ids: &[[u8; 32]],
) -> Option<SuccinctReceipt<ReceiptClaim>> {
    if journal.is_empty() {
        return None;
    }
    let (inner, encoded_journal) = decode_envelope(proof)?;
    if encoded_journal.bytes.as_slice() != journal {
        return None;
    }
    let claim_digest = inner.claim.digest();
    let journal_digest = journal.digest();
    let matched = image_ids.iter().any(|&image_id| {
        let expected = ReceiptClaim::ok(
            risc0_zkp::core::digest::Digest::from(image_id),
            MaybePruned::Pruned(journal_digest),
        );
        claim_digest == expected.digest()
    });
    matched.then_some(inner)
}

/// The image-specific journal and claim are checked by full verification after these
/// inexpensive checks. A preliminary claim check would reject valid legacy envelopes.
pub(crate) fn valid_proof_shape(proof: &[u8]) -> bool {
    decode_envelope(proof).is_some()
}

pub fn verify_image(journal: &[u8], proof: &[u8], image_id: [u8; 32]) -> bool {
    verify_image_any(journal, proof, &[image_id])
}

pub fn verify_image_any(journal: &[u8], proof: &[u8], image_ids: &[[u8; 32]]) -> bool {
    decode_receipt_any(journal, proof, image_ids)
        .is_some_and(|inner| inner.verify_integrity().is_ok())
}

/// Statement bytes are the protocol journal bytes, not SCALE enum discriminants.
pub fn verify_statement(statement: u8, journal: &[u8], proof: &[u8]) -> bool {
    let (image_id, expected_len, statement_offset) = match statement {
        0 | 1 => (RISC0_MIGRATION_IMAGE_ID, 98, 32),
        2 => (RISC0_LEDGER_SEED_IMAGE_ID, 98, 32),
        0x10 => (RISC0_EVM_SEED_IMAGE_ID, 86, 20),
        _ => return false,
    };
    if journal.len() != expected_len || journal.get(statement_offset).copied() != Some(statement) {
        return false;
    }
    verify_image_any(
        journal,
        proof,
        &[image_id, RISC0_MNEMONIC_MIGRATION_IMAGE_ID],
    )
}
