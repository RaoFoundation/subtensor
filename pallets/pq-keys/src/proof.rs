use crate::PqScheme;

/// Raw journal identifiers are protocol values, not SCALE enum discriminants.
pub const CLASSICAL_SR25519: u8 = 0;
pub const PQ_SCHEME_ML_DSA_65: u8 = 1;
pub const MIGRATION_PROOF_JOURNAL_LEN: usize = 98;

/// The 98-byte mini-secret statement:
/// address (32) | classical scheme (1) | PQ scheme (1) |
/// BLAKE2b-256(pq_public) (32) | genesis hash (32).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MigrationProofJournal {
    pub address: [u8; 32],
    pub classical_scheme: u8,
    pub pq_scheme: PqScheme,
    pub pq_public_hash: [u8; 32],
    pub genesis_hash: [u8; 32],
}

impl MigrationProofJournal {
    pub fn new(
        address: [u8; 32],
        scheme: PqScheme,
        pq_public: &[u8],
        genesis_hash: [u8; 32],
    ) -> Self {
        Self {
            address,
            classical_scheme: CLASSICAL_SR25519,
            pq_scheme: scheme,
            pq_public_hash: sp_core::hashing::blake2_256(pq_public),
            genesis_hash,
        }
    }

    pub fn to_bytes(&self) -> [u8; MIGRATION_PROOF_JOURNAL_LEN] {
        let mut journal = [0u8; MIGRATION_PROOF_JOURNAL_LEN];
        journal[..32].copy_from_slice(&self.address);
        journal[32] = self.classical_scheme;
        journal[33] = match self.pq_scheme {
            PqScheme::MlDsa65 => PQ_SCHEME_ML_DSA_65,
        };
        journal[34..66].copy_from_slice(&self.pq_public_hash);
        journal[66..].copy_from_slice(&self.genesis_hash);
        journal
    }
}

/// Verify a proof that knowledge of a 32-byte mini secret yields the address through
/// `MiniSecretKey::expand_to_keypair(ExpansionMode::Ed25519).public`.
///
/// The witness is the mini secret, whether derived from a mnemonic or supplied as a raw seed.
/// The verifier must check the exact [`MigrationProofJournal`] statement above. Implementations
/// must not infer the address from the PQ public key or accept an uncommitted public input.
pub trait MigrationProofVerifier {
    fn verify(journal: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool;
}

/// Production fail-closed implementation. This cannot be used for migration.
pub struct DisabledVerifier;
impl MigrationProofVerifier for DisabledVerifier {
    fn verify(_: &[u8; MIGRATION_PROOF_JOURNAL_LEN], _: &[u8]) -> bool {
        false
    }
}

/// Version-pinned RISC Zero succinct verifier for the raw mini-secret migration statement.
#[cfg(feature = "risc0-verifier")]
pub struct Risc0Verifier;

/// SHA-256 image ID of the RISC Zero 3.1.0 mini-secret guest in
/// `tools/pq-migration-prover`; upgrade only with a reviewed guest change.
#[cfg(feature = "risc0-verifier")]
pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x63, 0xf3, 0x6e, 0x60, 0x4d, 0x0d, 0x78, 0xd9, 0x79, 0xc0, 0x55, 0x4f, 0x66, 0xdc, 0x6c, 0xaa,
    0x65, 0xf4, 0xc6, 0x9c, 0x58, 0xf7, 0xcb, 0xad, 0x15, 0x4e, 0xe5, 0x62, 0xe0, 0x51, 0x43, 0xa7,
];

/// Bounded calldata must include the 223,371-byte Borsh receipt of the benchmark guest.
#[cfg(feature = "risc0-verifier")]
pub const MAX_RISC0_RECEIPT_LEN: usize = 256 * 1024;

#[cfg(feature = "risc0-verifier")]
impl MigrationProofVerifier for Risc0Verifier {
    fn verify(journal: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        use borsh::BorshDeserialize;
        use risc0_zkvm::{InnerReceipt, MaybePruned, Receipt, ReceiptClaim, sha::Digestible};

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
            risc0_zkp::core::digest::Digest::from(RISC0_MIGRATION_IMAGE_ID),
            MaybePruned::Pruned(journal.as_slice().digest()),
        );
        inner.verify_integrity().is_ok() && inner.claim.digest() == expected.digest()
    }
}

/// Test-only interface checker. This is deliberately absent from production builds.
#[cfg(any(test, feature = "runtime-benchmarks"))]
pub struct MockVerifier;
#[cfg(any(test, feature = "runtime-benchmarks"))]
impl MigrationProofVerifier for MockVerifier {
    fn verify(_: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        proof == b"valid mock migration proof"
    }
}
