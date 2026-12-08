use crate::{KeyAlg, KeyCommitment, PqScheme};
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;

/// Raw journal identifiers are protocol values, not SCALE enum discriminants.
pub const CLASSICAL_SR25519: u8 = 0;
pub const CLASSICAL_ED25519: u8 = 1;
pub const CLASSICAL_LEDGER_ED25519_BIP32: u8 = 2;
pub const CLASSICAL_EVM: u8 = 0x10;
pub const PQ_SCHEME_P384_ROLLING: u8 = 0;
pub const PQ_SCHEME_ML_DSA_65: u8 = 1;
/// Journal identifier for SLH-DSA-SHAKE-128s. Unlike the pallet enum, the existing
/// journal assigns 1 to ML-DSA-65; retaining that encoding prevents cross-scheme proofs.
pub const PQ_SCHEME_SLH_DSA_SHAKE_128S: u8 = 2;
/// Journal identifiers for `pallet-hashed-accounts` V1 rotating Sr25519/Ed25519 migration targets.
pub const PQ_SCHEME_HASHED_V1_SR25519: u8 = 3;
pub const PQ_SCHEME_HASHED_V1_ED25519: u8 = 4;
/// Reserved non-colliding journal tag for ML-DSA-44 (never accepted by ZK migration).
pub const PQ_SCHEME_ML_DSA_44: u8 = 5;
pub const MIGRATION_PROOF_JOURNAL_LEN: usize = 98;
pub const EVM_MIGRATION_PROOF_JOURNAL_LEN: usize = 86;

pub fn hashed_v1_scheme_byte(scheme: subtensor_hashed::Scheme) -> u8 {
    match scheme {
        subtensor_hashed::Scheme::Sr25519 => PQ_SCHEME_HASHED_V1_SR25519,
        subtensor_hashed::Scheme::Ed25519 => PQ_SCHEME_HASHED_V1_ED25519,
    }
}

pub fn hashed_v1_commitment_hash(descriptor: &subtensor_hashed::Descriptor) -> [u8; 32] {
    let mut preimage = [0u8; 31 + 1 + 32];
    preimage[..31].copy_from_slice(crate::KEY_COMMITMENT_DOMAIN);
    preimage[31] = hashed_v1_scheme_byte(descriptor.scheme);
    preimage[32..].copy_from_slice(&descriptor.initial_commitment);
    sp_core::hashing::blake2_256(&preimage)
}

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
    match alg {
        KeyAlg::P384Rolling => PQ_SCHEME_P384_ROLLING,
        KeyAlg::MlDsa65 => PQ_SCHEME_ML_DSA_65,
        KeyAlg::SlhDsaShake128s => PQ_SCHEME_SLH_DSA_SHAKE_128S,
        KeyAlg::MlDsa44 => PQ_SCHEME_ML_DSA_44,
    }
}

fn pq_scheme_byte(scheme: PqScheme) -> u8 {
    match scheme {
        PqScheme::MlDsa65 => PQ_SCHEME_ML_DSA_65,
        PqScheme::SlhDsaShake128s => PQ_SCHEME_SLH_DSA_SHAKE_128S,
        PqScheme::MlDsa44 => PQ_SCHEME_ML_DSA_44,
    }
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
    alg_override: Option<u8>,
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
            alg_override: None,
        }
    }

    pub fn for_commitment(
        address: [u8; 32],
        commitment: KeyCommitment,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self::with_classical_scheme(address, CLASSICAL_SR25519, commitment, genesis_hash)
    }

    pub fn for_ed25519_commitment(
        address: [u8; 32],
        commitment: KeyCommitment,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self::with_classical_scheme(address, CLASSICAL_ED25519, commitment, genesis_hash)
    }

    pub fn for_hashed_v1(
        address: [u8; 32],
        descriptor: &subtensor_hashed::Descriptor,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self::with_hashed_v1_scheme(address, CLASSICAL_SR25519, descriptor, genesis_hash)
    }

    pub fn for_ed25519_hashed_v1(
        address: [u8; 32],
        descriptor: &subtensor_hashed::Descriptor,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self::with_hashed_v1_scheme(address, CLASSICAL_ED25519, descriptor, genesis_hash)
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
            alg_override: None,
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

    pub fn for_seed_hashed_v1(
        address: [u8; 32],
        statement: SeedStatement,
        descriptor: &subtensor_hashed::Descriptor,
        genesis_hash: [u8; 32],
    ) -> Self {
        let classical_scheme = match statement {
            SeedStatement::LedgerEd25519Bip32 => CLASSICAL_LEDGER_ED25519_BIP32,
        };
        Self::with_hashed_v1_scheme(address, classical_scheme, descriptor, genesis_hash)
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
            alg_override: None,
        }
    }

    fn with_hashed_v1_scheme(
        address: [u8; 32],
        classical_scheme: u8,
        descriptor: &subtensor_hashed::Descriptor,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self {
            address,
            classical_scheme,
            pq_scheme: PqScheme::MlDsa65,
            pq_public_hash: hashed_v1_commitment_hash(descriptor),
            genesis_hash,
            commitment: None,
            alg_override: Some(hashed_v1_scheme_byte(descriptor.scheme)),
        }
    }

    pub fn to_bytes(&self) -> [u8; MIGRATION_PROOF_JOURNAL_LEN] {
        let mut journal = [0u8; MIGRATION_PROOF_JOURNAL_LEN];
        journal[..32].copy_from_slice(&self.address);
        journal[32] = self.classical_scheme;
        journal[33] = self.alg_override.unwrap_or_else(|| {
            self.commitment.map_or_else(
                || pq_scheme_byte(self.pq_scheme),
                |commitment| key_alg_byte(commitment.alg),
            )
        });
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
    alg_override: Option<u8>,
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
            alg_override: None,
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
            alg_override: None,
        }
    }

    pub fn for_hashed_v1(
        address: sp_core::H160,
        descriptor: &subtensor_hashed::Descriptor,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self {
            address,
            pq_scheme: PqScheme::MlDsa65,
            pq_public_hash: hashed_v1_commitment_hash(descriptor),
            genesis_hash,
            commitment: None,
            alg_override: Some(hashed_v1_scheme_byte(descriptor.scheme)),
        }
    }

    pub fn to_bytes(&self) -> [u8; EVM_MIGRATION_PROOF_JOURNAL_LEN] {
        let mut journal = [0u8; EVM_MIGRATION_PROOF_JOURNAL_LEN];
        journal[..20].copy_from_slice(self.address.as_bytes());
        journal[20] = CLASSICAL_EVM;
        journal[21] = self.alg_override.unwrap_or_else(|| {
            self.commitment.map_or_else(
                || pq_scheme_byte(self.pq_scheme),
                |commitment| key_alg_byte(commitment.alg),
            )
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

    /// Verify a receipt produced exclusively by the current commitment guest image.
    fn verify_commitment_statement(
        statement: MigrationProofStatement,
        journal: &[u8],
        proof: &[u8],
    ) -> bool {
        Self::verify_statement(statement, journal, proof)
    }

    /// Verify a receipt produced exclusively by the legacy raw-key guest image.
    fn verify_legacy_statement(
        statement: MigrationProofStatement,
        journal: &[u8],
        proof: &[u8],
    ) -> bool {
        Self::verify_statement(statement, journal, proof)
    }

    /// Verify a receipt targeting a `HashedAccounts` V1 rotating wallet.
    fn verify_rotating_statement(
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
    RISC0_LEGACY_MIGRATION_IMAGE_ID, RISC0_MIGRATION_IMAGE_ID, RISC0_MNEMONIC_MIGRATION_IMAGE_ID,
};

#[cfg(feature = "risc0-verifier")]
fn journal_algorithm(statement: MigrationProofStatement, journal: &[u8]) -> Option<u8> {
    match statement {
        MigrationProofStatement::MiniSecret | MigrationProofStatement::Seed(_) => {
            let journal: &[u8; MIGRATION_PROOF_JOURNAL_LEN] = journal.try_into().ok()?;
            let source_matches = match statement {
                MigrationProofStatement::MiniSecret => {
                    matches!(journal[32], CLASSICAL_SR25519 | CLASSICAL_ED25519)
                }
                _ => journal[32] == CLASSICAL_LEDGER_ED25519_BIP32,
            };
            source_matches.then_some(journal[33])
        }
        MigrationProofStatement::Evm => {
            let journal: &[u8; EVM_MIGRATION_PROOF_JOURNAL_LEN] = journal.try_into().ok()?;
            (journal[20] == CLASSICAL_EVM).then_some(journal[21])
        }
    }
}

#[cfg(feature = "risc0-verifier")]
impl MigrationProofVerifier for Risc0Verifier {
    fn valid_proof_shape(proof: &[u8]) -> bool {
        crate::risc0::valid_proof_shape(proof)
    }

    fn verify(journal: &[u8; MIGRATION_PROOF_JOURNAL_LEN], proof: &[u8]) -> bool {
        Self::verify_commitment_statement(MigrationProofStatement::MiniSecret, journal, proof)
    }

    fn verify_statement(statement: MigrationProofStatement, journal: &[u8], proof: &[u8]) -> bool {
        Self::verify_commitment_statement(statement, journal, proof)
    }

    fn verify_commitment_statement(
        statement: MigrationProofStatement,
        journal: &[u8],
        proof: &[u8],
    ) -> bool {
        if !matches!(
            journal_algorithm(statement, journal),
            Some(PQ_SCHEME_P384_ROLLING | PQ_SCHEME_ML_DSA_65)
        ) {
            return false;
        }
        let image_id = match statement {
            MigrationProofStatement::MiniSecret => RISC0_MIGRATION_IMAGE_ID,
            MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32) => {
                RISC0_LEDGER_SEED_IMAGE_ID
            }
            MigrationProofStatement::Evm => RISC0_EVM_SEED_IMAGE_ID,
        };
        crate::risc0::verify_image_any(
            journal,
            proof,
            &[image_id, RISC0_MNEMONIC_MIGRATION_IMAGE_ID],
        )
    }

    fn verify_legacy_statement(
        statement: MigrationProofStatement,
        journal: &[u8],
        proof: &[u8],
    ) -> bool {
        let legacy_image_id = match statement {
            MigrationProofStatement::MiniSecret => RISC0_LEGACY_MIGRATION_IMAGE_ID,
            MigrationProofStatement::Seed(SeedStatement::LedgerEd25519Bip32) => {
                RISC0_LEGACY_LEDGER_SEED_IMAGE_ID
            }
            MigrationProofStatement::Evm => RISC0_LEGACY_EVM_SEED_IMAGE_ID,
        };
        crate::risc0::verify_image(journal, proof, legacy_image_id)
    }

    fn verify_rotating_statement(
        statement: MigrationProofStatement,
        journal: &[u8],
        proof: &[u8],
    ) -> bool {
        matches!(
            journal_algorithm(statement, journal),
            Some(PQ_SCHEME_HASHED_V1_SR25519 | PQ_SCHEME_HASHED_V1_ED25519)
        ) && crate::risc0::verify_image(journal, proof, RISC0_MNEMONIC_MIGRATION_IMAGE_ID)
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
