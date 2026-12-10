//! Dependency-minimal RISC Zero receipt verification shared by the pallet and
//! the no_std Wasm benchmark. Keep this module independent of FRAME.
use borsh::BorshDeserialize;
use risc0_zkvm::{
    Journal, MaybePruned, ReceiptClaim, ReceiptMetadata, SuccinctReceipt, sha::Digestible,
};

/// SHA-256 image ID of the RISC Zero 3.1.0 mini-secret guest in
/// `tools/pq-migration-prover`; upgrade only with a reviewed guest change.
/// SHA-256 image ID of the pre-commitment mini-secret guest. Its legacy migration
/// receipts prove the raw public-key journal; new receipts use the rebuilt guest.
pub const RISC0_LEGACY_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x53, 0x3b, 0x08, 0x7d, 0xc6, 0xce, 0x93, 0x43, 0xd2, 0x11, 0x62, 0x3e, 0xb9, 0xe0, 0xbc, 0x82,
    0xa3, 0x30, 0x79, 0x14, 0x79, 0xf1, 0xfd, 0xd3, 0x21, 0xdf, 0x19, 0xb2, 0xe8, 0xc4, 0x1a, 0xcc,
];
pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x9f, 0x6c, 0x61, 0x2d, 0xbd, 0x09, 0x23, 0xa2, 0x27, 0xc3, 0xde, 0xc5, 0x3a, 0x2b, 0xc5, 0x87,
    0xf1, 0xe1, 0xee, 0xad, 0xd6, 0x92, 0x73, 0x6c, 0xa0, 0xf3, 0x91, 0x9d, 0x43, 0x77, 0x25, 0x34,
];
/// Legacy Ledger and EVM guests retain compatibility with raw public-key receipts.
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
    0x10, 0x46, 0xdb, 0x44, 0x6d, 0x4a, 0xb0, 0x73, 0x0c, 0x93, 0x75, 0x7a, 0x87, 0xb9, 0xe5, 0xad,
    0xb3, 0x2a, 0x0a, 0x22, 0xf6, 0xef, 0xa0, 0x82, 0xf3, 0xb7, 0x44, 0x29, 0xe0, 0xa0, 0x91, 0x27,
];
/// SHA-256 image ID of the reviewed EVM guest.
pub const RISC0_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0x0d, 0x36, 0x44, 0xb4, 0x50, 0x79, 0x82, 0x7b, 0x55, 0x29, 0x7c, 0xdf, 0x59, 0xd5, 0xb2, 0x97,
    0xef, 0xee, 0xcd, 0x32, 0x60, 0x24, 0x0c, 0xa7, 0x4a, 0xde, 0xa3, 0x7e, 0xb9, 0x1b, 0x30, 0x95,
];
/// SHA-256 image ID of the reviewed in-guest BIP-39 PBKDF2 + SURI + Ledger + EVM
/// migration guest (P-384, ML-DSA-65, SLH-DSA, and `HashedV1` Sr25519/Ed25519).
pub const RISC0_MNEMONIC_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x31, 0x86, 0xd2, 0x1a, 0x71, 0x1e, 0x90, 0xe5, 0x4d, 0xfa, 0xf4, 0x48, 0xf0, 0xb1, 0x33, 0xac,
    0xfe, 0x79, 0xbc, 0x49, 0xdd, 0xff, 0x67, 0xc0, 0xea, 0x79, 0x08, 0x5e, 0x32, 0xbf, 0xc9, 0xce,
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
