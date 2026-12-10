#![no_std]
extern crate alloc;
#[cfg(feature = "host-mnemonic")]
use alloc::vec::Vec;

use blake2::{digest::consts::U32, Blake2b, Digest};
use schnorrkel::{ExpansionMode, MiniSecretKey};
use serde::{Deserialize, Serialize};

pub const CLASSICAL_SR25519: u8 = 0;
pub const CLASSICAL_ED25519: u8 = 1;
pub const KEY_ALG_P384_ROLLING: u8 = 0;
pub const KEY_ALG_ML_DSA_65: u8 = 1;
pub const KEY_ALG_SLH_DSA_SHAKE128S: u8 = 2;
pub const KEY_COMMITMENT_DOMAIN: &[u8] = b"bittensor/pq-keys/commitment/v1";
pub const PQ_PUBLIC_LEN: usize = 1952;
pub const JOURNAL_LEN: usize = 98;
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

pub fn key_commitment_hash(alg: u8, public: &[u8]) -> [u8; 32] {
    let mut h = Blake2b256::new();
    h.update(KEY_COMMITMENT_DOMAIN);
    h.update([alg]);
    h.update(public);
    h.finalize().into()
}

/// Host-side deterministic PQ seed; key generation is not part of the C circuit.
pub fn pq_seed_from_mini(mini: &[u8; 32]) -> [u8; 32] {
    let mut h = Blake2b256::new();
    h.update(mini);
    h.update(b"bittensor/ml-dsa-65");
    h.finalize().into()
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
    match scheme {
        CLASSICAL_SR25519 => MiniSecretKey::from_bytes(mini)
            .expect("32-byte mini secret")
            .expand_to_keypair(ExpansionMode::Ed25519)
            .public
            .to_bytes(),
        CLASSICAL_ED25519 => ed25519_dalek::SigningKey::from_bytes(mini)
            .verifying_key()
            .to_bytes(),
        _ => panic!("unsupported classical scheme"),
    }
}

/// Raw mini-secret statement: no mnemonic, password, PBKDF2, or ML-DSA key generation.
pub fn prove_mini_statement(mini: [u8; 32], input: PublicInputs, pq_public: &[u8]) -> PublicInputs {
    assert!(
        input.pq_scheme != KEY_ALG_SLH_DSA_SHAKE128S,
        "reserved key algorithm"
    );
    if input.pq_scheme == KEY_ALG_ML_DSA_65 {
        assert_eq!(pq_public.len(), PQ_PUBLIC_LEN);
    } else if input.pq_scheme == KEY_ALG_P384_ROLLING {
        assert_eq!(pq_public.len(), 49);
    } else {
        panic!("unsupported key algorithm");
    }
    let public = classical_public(&mini, input.scheme);
    assert_eq!(
        public, input.address,
        "derived classical public key != address"
    );
    assert_eq!(
        input.pq_public_hash,
        key_commitment_hash(input.pq_scheme, pq_public)
    );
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

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn classical_public_derives_sr25519_and_ed25519() {
        // RFC 8032 §7.1 TEST 1 vector for Ed25519.
        let rfc_seed: [u8; 32] = [
            0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec,
            0x2c, 0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03,
            0x1c, 0xae, 0x7f, 0x60,
        ];
        let rfc_pub: [u8; 32] = [
            0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64,
            0x07, 0x3a, 0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68,
            0xf7, 0x07, 0x51, 0x1a,
        ];
        assert_eq!(classical_public(&rfc_seed, CLASSICAL_ED25519), rfc_pub);

        let sr_pub = classical_public(&rfc_seed, CLASSICAL_SR25519);
        assert_ne!(sr_pub, rfc_pub);

        let pq_public = [0x5au8; 49];
        let input = PublicInputs {
            address: rfc_pub,
            scheme: CLASSICAL_ED25519,
            pq_scheme: KEY_ALG_P384_ROLLING,
            pq_public_hash: key_commitment_hash(KEY_ALG_P384_ROLLING, &pq_public),
            genesis_hash: [0x11; 32],
        };
        let out = prove_mini_statement(rfc_seed, input, &pq_public);
        assert_eq!(out.scheme, CLASSICAL_ED25519);
        assert_eq!(out.address, rfc_pub);

        let sr_input = PublicInputs {
            address: sr_pub,
            scheme: CLASSICAL_SR25519,
            ..input
        };
        let sr_out = prove_mini_statement(rfc_seed, sr_input, &pq_public);
        assert_eq!(sr_out.scheme, CLASSICAL_SR25519);
        assert_eq!(sr_out.address, sr_pub);
    }

    #[test]
    fn classical_public_rejects_unknown_scheme() {
        let result = std::panic::catch_unwind(|| classical_public(&[1u8; 32], 99));
        assert!(result.is_err());
    }
}
