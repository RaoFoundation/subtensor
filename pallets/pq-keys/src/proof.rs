use crate::{KeyAlg, KeyCommitment, PqScheme};
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;

/// Raw journal identifiers are protocol values, not SCALE enum discriminants.
pub const CLASSICAL_SR25519: u8 = 0;
pub const CLASSICAL_LEDGER_ED25519_BIP32: u8 = 2;
pub const CLASSICAL_EVM: u8 = 0x10;
pub const PQ_SCHEME_ML_DSA_65: u8 = 1;
/// Journal identifier for SLH-DSA-SHAKE-128s. Unlike the pallet enum, the existing
/// journal assigns 1 to ML-DSA-65; retaining that encoding prevents cross-scheme proofs.
pub const PQ_SCHEME_SLH_DSA_SHAKE_128S: u8 = 2;
pub const MIGRATION_PROOF_JOURNAL_LEN: usize = 98;
pub const EVM_MIGRATION_PROOF_JOURNAL_LEN: usize = 86;

/// Classical seed derivation committed to by a seed migration proof.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub enum SeedStatement {
    #[codec(index = 0)]
    LedgerEd25519Bip32,
}

/// Selects the statement and guest image without changing the mini-secret verifier API.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationProofStatement {
    MiniSecret,
    Seed(SeedStatement),
    Evm,
}

fn key_alg_byte(alg: KeyAlg) -> u8 {
    alg as u8
}

/// The 98-byte mini-secret statement:
/// address (32) | classical scheme (1) | key algorithm (1) |
/// commitment hash (32) | genesis hash (32).
///
/// The legacy ML-DSA constructors preserve the original raw public-key hash. Generic
/// constructors use the domain-separated algorithm-tagged commitment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MigrationProofJournal {
    pub address: [u8; 32],
    pub classical_scheme: u8,
    pub pq_scheme: PqScheme,
    pub pq_public_hash: [u8; 32],
    pub genesis_hash: [u8; 32],
    commitment: Option<KeyCommitment>,
}

impl MigrationProofJournal {
    pub fn new(address: [u8; 32], scheme: PqScheme, public: &[u8], genesis_hash: [u8; 32]) -> Self {
        Self {
            address,
            classical_scheme: CLASSICAL_SR25519,
            pq_scheme: scheme,
            pq_public_hash: sp_core::hashing::blake2_256(public),
            genesis_hash,
            commitment: None,
        }
    }

    pub fn for_commitment(
        address: [u8; 32],
        commitment: KeyCommitment,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self::with_classical_scheme(address, CLASSICAL_SR25519, commitment, genesis_hash)
    }

    pub fn for_seed(
        address: [u8; 32],
        statement: SeedStatement,
        scheme: PqScheme,
        public: &[u8],
        genesis_hash: [u8; 32],
    ) -> Self {
        Self {
            address,
            classical_scheme: match statement {
                SeedStatement::LedgerEd25519Bip32 => CLASSICAL_LEDGER_ED25519_BIP32,
            },
            pq_scheme: scheme,
            pq_public_hash: sp_core::hashing::blake2_256(public),
            genesis_hash,
            commitment: None,
        }
    }

    pub fn for_seed_commitment(
        address: [u8; 32],
        statement: SeedStatement,
        commitment: KeyCommitment,
        genesis_hash: [u8; 32],
    ) -> Self {
        let classical_scheme = match statement {
            SeedStatement::LedgerEd25519Bip32 => CLASSICAL_LEDGER_ED25519_BIP32,
        };
        Self::with_classical_scheme(address, classical_scheme, commitment, genesis_hash)
    }

    fn with_classical_scheme(
        address: [u8; 32],
        classical_scheme: u8,
        commitment: KeyCommitment,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self {
            address,
            classical_scheme,
            pq_scheme: PqScheme::MlDsa65,
            pq_public_hash: *commitment.hash.as_fixed_bytes(),
            genesis_hash,
            commitment: Some(commitment),
        }
    }

    pub fn to_bytes(&self) -> [u8; MIGRATION_PROOF_JOURNAL_LEN] {
        let mut journal = [0u8; MIGRATION_PROOF_JOURNAL_LEN];
        journal[..32].copy_from_slice(&self.address);
        journal[32] = self.classical_scheme;
        journal[33] = self.commitment.map_or_else(
            || match self.pq_scheme {
                PqScheme::MlDsa65 => PQ_SCHEME_ML_DSA_65,
                PqScheme::SlhDsaShake128s => PQ_SCHEME_SLH_DSA_SHAKE_128S,
            },
            |commitment| key_alg_byte(commitment.alg),
        );
        journal[34..66].copy_from_slice(&self.pq_public_hash);
        journal[66..].copy_from_slice(&self.genesis_hash);
        journal
    }
}

/// The 86-byte EVM statement:
/// address (20) | classical scheme (1) | key algorithm (1) |
/// key hash or tagged commitment (32) | genesis hash (32).
/// Legacy constructors retain the raw public-key hash; commitment constructors use the
/// domain-separated algorithm-tagged commitment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvmMigrationProofJournal {
    pub address: sp_core::H160,
    pub pq_scheme: PqScheme,
    pub pq_public_hash: [u8; 32],
    pub genesis_hash: [u8; 32],
    commitment: Option<KeyCommitment>,
}

impl EvmMigrationProofJournal {
    pub fn new(
        address: sp_core::H160,
        scheme: PqScheme,
        public: &[u8],
        genesis_hash: [u8; 32],
    ) -> Self {
        Self {
            address,
            pq_scheme: scheme,
            pq_public_hash: sp_core::hashing::blake2_256(public),
            genesis_hash,
            commitment: None,
        }
    }

    pub fn for_commitment(
        address: sp_core::H160,
        commitment: KeyCommitment,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self {
            address,
            pq_scheme: PqScheme::MlDsa65,
            pq_public_hash: *commitment.hash.as_fixed_bytes(),
            genesis_hash,
            commitment: Some(commitment),
        }
    }

    pub fn to_bytes(&self) -> [u8; EVM_MIGRATION_PROOF_JOURNAL_LEN] {
        let mut journal = [0u8; EVM_MIGRATION_PROOF_JOURNAL_LEN];
        journal[..20].copy_from_slice(self.address.as_bytes());
        journal[20] = CLASSICAL_EVM;
        journal[21] = self
            .commitment
            .map(|commitment| key_alg_byte(commitment.alg))
            .unwrap_or(match self.pq_scheme {
                PqScheme::MlDsa65 => PQ_SCHEME_ML_DSA_65,
                PqScheme::SlhDsaShake128s => PQ_SCHEME_SLH_DSA_SHAKE_128S,
            });
        journal[22..54].copy_from_slice(&self.pq_public_hash);
        journal[54..].copy_from_slice(&self.genesis_hash);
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
    /// Proof wire format accepted by the inexpensive inclusion checks. This includes
    /// every field required by receipt integrity verification and no proof work.
    fn valid_proof_shape(proof: &[u8]) -> bool {
        !proof.is_empty() && proof.len() <= 256 * 1024 && proof.first() == Some(&1)
    }
    fn verify(journal: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool;

    fn verify_statement(statement: MigrationProofStatement, journal: &[u8], proof: &[u8]) -> bool {
        if statement != MigrationProofStatement::MiniSecret {
            return false;
        }
        let Ok(journal) = <&[u8; MIGRATION_PROOF_JOURNAL_LEN]>::try_from(journal) else {
            return false;
        };
        Self::verify(journal, proof)
    }

    /// Verify a commitment-mode migration proof. Implementations that retain legacy
    /// raw-public-key image IDs MUST override this and reject legacy image IDs so a
    /// raw-hash receipt cannot be replayed into `PqCommitmentOf` (which is unrevealable).
    fn verify_commitment(journal: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        Self::verify(journal, proof)
    }

    /// Verify a commitment-mode seed/EVM migration proof without accepting legacy image IDs.
    fn verify_commitment_statement(
        statement: MigrationProofStatement,
        journal: &[u8],
        proof: &[u8],
    ) -> bool {
        Self::verify_statement(statement, journal, proof)
    }
}

/// Production fail-closed implementation. This cannot be used for migration.
pub struct DisabledVerifier;
impl MigrationProofVerifier for DisabledVerifier {
    fn verify(_: &[u8; MIGRATION_PROOF_JOURNAL_LEN], _: &[u8]) -> bool {
        false
    }
}

/// Version-pinned RISC Zero succinct verifier for migration statements.
#[cfg(feature = "risc0-verifier")]
pub struct Risc0Verifier;

#[cfg(feature = "risc0-verifier")]
pub use crate::risc0::{
    MAX_RISC0_RECEIPT_LEN, RISC0_EVM_SEED_IMAGE_ID, RISC0_LEDGER_SEED_IMAGE_ID,
    RISC0_LEGACY_EVM_SEED_IMAGE_ID, RISC0_LEGACY_LEDGER_SEED_IMAGE_ID,
    RISC0_LEGACY_MIGRATION_IMAGE_ID, RISC0_MIGRATION_IMAGE_ID,
};

#[cfg(feature = "risc0-verifier")]
impl MigrationProofVerifier for Risc0Verifier {
    fn valid_proof_shape(proof: &[u8]) -> bool {
        crate::risc0::valid_proof_shape(proof)
    }

    fn verify(journal: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        crate::risc0::verify_image(journal, proof, RISC0_MIGRATION_IMAGE_ID)
            || crate::risc0::verify_image(journal, proof, RISC0_LEGACY_MIGRATION_IMAGE_ID)
    }

    fn verify_statement(statement: MigrationProofStatement, journal: &[u8], proof: &[u8]) -> bool {
        let (image_id, legacy_image_id) = match statement {
            MigrationProofStatement::MiniSecret => {
                (RISC0_MIGRATION_IMAGE_ID, RISC0_LEGACY_MIGRATION_IMAGE_ID)
            }
            MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32) => (
                RISC0_LEDGER_SEED_IMAGE_ID,
                RISC0_LEGACY_LEDGER_SEED_IMAGE_ID,
            ),
            MigrationProofStatement::Evm => {
                (RISC0_EVM_SEED_IMAGE_ID, RISC0_LEGACY_EVM_SEED_IMAGE_ID)
            }
        };
        crate::risc0::verify_image(journal, proof, image_id)
            || crate::risc0::verify_image(journal, proof, legacy_image_id)
    }

    fn verify_commitment(journal: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        crate::risc0::verify_image(journal, proof, RISC0_MIGRATION_IMAGE_ID)
    }

    fn verify_commitment_statement(
        statement: MigrationProofStatement,
        journal: &[u8],
        proof: &[u8],
    ) -> bool {
        let image_id = match statement {
            MigrationProofStatement::MiniSecret => RISC0_MIGRATION_IMAGE_ID,
            MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32) => {
                RISC0_LEDGER_SEED_IMAGE_ID
            }
            MigrationProofStatement::Evm => RISC0_EVM_SEED_IMAGE_ID,
        };
        crate::risc0::verify_image(journal, proof, image_id)
    }
}

/// Test-only interface checker. This is deliberately absent from production builds.
#[cfg(any(test, feature = "runtime-benchmarks"))]
pub struct MockVerifier;
#[cfg(any(test, feature = "runtime-benchmarks"))]
impl MigrationProofVerifier for MockVerifier {
    fn valid_proof_shape(_: &[u8]) -> bool {
        true
    }

    fn verify(_: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        proof == b"valid mock migration proof"
    }

    fn verify_statement(_: MigrationProofStatement, _: &[u8], proof: &[u8]) -> bool {
        proof == b"valid mock migration proof"
    }
}
