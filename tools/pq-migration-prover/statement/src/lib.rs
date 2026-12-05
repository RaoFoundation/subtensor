#![no_std]
extern crate alloc;
pub mod derivation;
use alloc::vec::Vec;

use blake2::{Blake2b, Digest, digest::consts::U32};
use schnorrkel::{ExpansionMode, MiniSecretKey};
use serde::{Deserialize, Serialize};

pub const CLASSICAL_SR25519: u8 = 0;
pub const CLASSICAL_LEDGER_ED25519_BIP32: u8 = 2;
pub const CLASSICAL_EVM_SECP256K1_BIP32: u8 = 0x10;
pub const PQ_SCHEME_ML_DSA_65: u8 = 1;
pub const PQ_PUBLIC_LEN: usize = 1952;
pub const JOURNAL_LEN: usize = 98;
pub const EVM_JOURNAL_LEN: usize = 86;
pub type Blake2b256 = Blake2b<U32>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PublicInputs {
    pub address: [u8; 32],
    pub scheme: u8,
    pub pq_scheme: u8,
    pub pq_public_hash: [u8; 32],
    pub genesis_hash: [u8; 32],
}

impl PublicInputs {
    pub fn journal(&self) -> [u8; JOURNAL_LEN] {
        let mut out = [0; JOURNAL_LEN];
        out[..32].copy_from_slice(&self.address);
        out[32] = self.scheme;
        out[33] = self.pq_scheme;
        out[34..66].copy_from_slice(&self.pq_public_hash);
        out[66..].copy_from_slice(&self.genesis_hash);
        out
    }

    pub fn from_journal(journal: &[u8]) -> Option<Self> {
        let journal: &[u8; JOURNAL_LEN] = journal.try_into().ok()?;
        Some(Self {
            address: journal[..32].try_into().ok()?,
            scheme: journal[32],
            pq_scheme: journal[33],
            pq_public_hash: journal[34..66].try_into().ok()?,
            genesis_hash: journal[66..].try_into().ok()?,
        })
    }
}

pub fn pq_public_hash(pq_public: &[u8]) -> [u8; 32] {
    Blake2b256::digest(pq_public).into()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct EvmPublicInputs {
    pub address: [u8; 20],
    pub scheme: u8,
    pub pq_scheme: u8,
    pub pq_public_hash: [u8; 32],
    pub genesis_hash: [u8; 32],
}

impl EvmPublicInputs {
    pub fn journal(&self) -> [u8; EVM_JOURNAL_LEN] {
        let mut out = [0; EVM_JOURNAL_LEN];
        out[..20].copy_from_slice(&self.address);
        out[20] = self.scheme;
        out[21] = self.pq_scheme;
        out[22..54].copy_from_slice(&self.pq_public_hash);
        out[54..].copy_from_slice(&self.genesis_hash);
        out
    }
}

pub fn prove_ledger_statement(
    seed: [u8; 64],
    path: Vec<u8>,
    input: PublicInputs,
    pq_public: &[u8],
) -> PublicInputs {
    assert_eq!(input.scheme, CLASSICAL_LEDGER_ED25519_BIP32);
    assert_eq!(input.pq_scheme, PQ_SCHEME_ML_DSA_65);
    assert_eq!(pq_public.len(), PQ_PUBLIC_LEN);
    assert!(path.len() % 4 == 0, "invalid path encoding");
    let path: Vec<u32> = path
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().expect("four bytes")))
        .collect();
    assert_eq!(
        derivation::derive_ledger_ed25519_public(&seed, &path),
        input.address,
        "derived Ledger public key != address"
    );
    assert_eq!(input.pq_public_hash, pq_public_hash(pq_public));
    input
}

pub fn prove_evm_statement(
    seed: [u8; 64],
    path: Vec<u8>,
    input: EvmPublicInputs,
    pq_public: &[u8],
) -> EvmPublicInputs {
    assert_eq!(input.scheme, CLASSICAL_EVM_SECP256K1_BIP32);
    assert_eq!(input.pq_scheme, PQ_SCHEME_ML_DSA_65);
    assert_eq!(pq_public.len(), PQ_PUBLIC_LEN);
    assert!(path.len() % 4 == 0, "invalid path encoding");
    let path: Vec<u32> = path
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().expect("four bytes")))
        .collect();
    assert_eq!(
        derivation::derive_evm_secp256k1_address(&seed, &path),
        input.address,
        "derived EVM address != target"
    );
    assert_eq!(input.pq_public_hash, pq_public_hash(pq_public));
    input
}

/// Host-side deterministic PQ seed; key generation is not part of the C circuit.
pub fn pq_seed_from_mini(mini: &[u8; 32]) -> [u8; 32] {
    let mut h = Blake2b256::new();
    h.update(mini);
    h.update(b"bittensor/ml-dsa-65");
    h.finalize().into()
}

/// Standard BIP-39 seed expansion. This is intentionally not Substrate's
/// mini-secret PBKDF2 input convention.
#[cfg(feature = "host-mnemonic")]
pub fn bip39_seed_from_mnemonic(mnemonic: &str, passphrase: &str) -> [u8; 64] {
    let parsed =
        parity_bip39::Mnemonic::parse_normalized(mnemonic).expect("invalid BIP39 mnemonic");
    let mut salt = Vec::from(&b"mnemonic"[..]);
    salt.extend_from_slice(passphrase.as_bytes());
    let mut seed = [0u8; 64];
    let normalized = alloc::format!("{parsed}");
    pbkdf2::pbkdf2::<hmac::Hmac<sha2::Sha512>>(normalized.as_bytes(), &salt, 2048, &mut seed)
        .expect("valid PBKDF2 parameters");
    seed
}

/// Host-side mnemonic convenience; PBKDF2 never runs in the guest.
#[cfg(feature = "host-mnemonic")]
pub fn seed_from_entropy(entropy: &[u8], password: &str) -> [u8; 64] {
    assert!(
        entropy.len() == 16 || entropy.len() == 32,
        "BIP39 entropy must be 16 or 32 bytes"
    );
    let mut salt = [0u8; 264];
    salt[..8].copy_from_slice(b"mnemonic");
    let password = password.as_bytes();
    assert!(password.len() <= 256);
    salt[8..8 + password.len()].copy_from_slice(password);
    let mut seed = [0u8; 64];
    pbkdf2::pbkdf2::<hmac::Hmac<sha2::Sha512>>(
        entropy,
        &salt[..8 + password.len()],
        2048,
        &mut seed,
    )
    .expect("valid PBKDF2 parameters");
    seed
}

pub fn classical_public(mini: &[u8; 32], scheme: u8) -> [u8; 32] {
    assert_eq!(scheme, CLASSICAL_SR25519, "only sr25519 is supported");
    MiniSecretKey::from_bytes(mini)
        .expect("32-byte mini secret")
        .expand_to_keypair(ExpansionMode::Ed25519)
        .public
        .to_bytes()
}

/// Raw mini-secret statement: no mnemonic, password, PBKDF2, or ML-DSA key generation.
pub fn prove_mini_statement(mini: [u8; 32], input: PublicInputs, pq_public: &[u8]) -> PublicInputs {
    assert_eq!(input.pq_scheme, PQ_SCHEME_ML_DSA_65);
    assert_eq!(pq_public.len(), PQ_PUBLIC_LEN);
    let public = classical_public(&mini, input.scheme);
    assert_eq!(
        public, input.address,
        "derived classical public key != address"
    );
    assert_eq!(input.pq_public_hash, pq_public_hash(pq_public));
    input
}

#[cfg(feature = "host-mnemonic")]
pub fn entropy_from_mnemonic(mnemonic: &str) -> Vec<u8> {
    use parity_bip39::Mnemonic;
    let mnemonic = Mnemonic::parse_normalized(mnemonic).expect("invalid test mnemonic");
    let (entropy, len) = mnemonic.to_entropy_array();
    assert!(
        len == 16 || len == 32,
        "mnemonic must contain 12 or 24 words"
    );
    entropy[0..len].to_vec()
}
