use crate::PqScheme;
use codec::Encode;

/// Raw sr25519 is the classical scheme identifier in the mini-secret proof journal.
pub const CLASSICAL_SR25519: u8 = 1;
pub const MIGRATION_PROOF_JOURNAL_LEN: usize = 98;

/// The 98-byte mini-secret statement:
/// address (32) | classical scheme (1) | PQ scheme (1) |
/// BLAKE2b-256(pq_public) (32) | genesis hash (32).
#[derive(Clone, Debug, Eq, PartialEq, Encode)]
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
        self.using_encoded(|encoded| {
            journal.copy_from_slice(encoded);
        });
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

/// Test-only interface checker. This is deliberately absent from production builds.
#[cfg(any(test, feature = "runtime-benchmarks"))]
pub struct MockVerifier;
#[cfg(any(test, feature = "runtime-benchmarks"))]
impl MigrationProofVerifier for MockVerifier {
    fn verify(_: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        proof == b"valid mock migration proof"
    }
}
