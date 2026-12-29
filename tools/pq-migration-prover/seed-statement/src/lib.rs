//! Ledger/EVM statements shared by their guests and native clients. Kept
//! separate so the original mini-secret guest's image remains unchanged.
#![no_std]
extern crate alloc;
use alloc::vec::Vec;

pub mod derivation;
use blake2::{Blake2b, Digest, digest::consts::U32};
use serde::{Deserialize, Serialize};

pub const CLASSICAL_SR25519: u8 = 0;
pub const CLASSICAL_LEDGER_ED25519_BIP32: u8 = 2;
pub const CLASSICAL_EVM_SECP256K1_BIP32: u8 = 0x10;
pub const KEY_ALG_P384_ROLLING: u8 = 0;
pub const KEY_ALG_ML_DSA_65: u8 = 1;
pub const KEY_ALG_SLH_DSA_SHAKE128S: u8 = 2;
pub const KEY_COMMITMENT_DOMAIN: &[u8] = b"bittensor/pq-keys/commitment/v1";
pub const PQ_PUBLIC_LEN: usize = 1952;
pub const LEDGER_PQ_DOMAIN: &[u8] = b"bittensor/ml-dsa-65/ledger-ed25519";
pub const EVM_PQ_DOMAIN: &[u8] = b"bittensor/ml-dsa-65/evm-secp256k1";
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
        let mut out = [0u8; JOURNAL_LEN];
        out[..32].copy_from_slice(&self.address);
        out[32] = self.scheme;
        out[33] = self.pq_scheme;
        out[34..66].copy_from_slice(&self.pq_public_hash);
        out[66..].copy_from_slice(&self.genesis_hash);
        out
    }
}

pub fn key_commitment_hash(alg: u8, public: &[u8]) -> [u8; 32] {
    let mut h = Blake2b256::new();
    h.update(KEY_COMMITMENT_DOMAIN);
    h.update([alg]);
    h.update(public);
    h.finalize().into()
}

pub fn validate_commitment(alg: u8, public: &[u8]) {
    match alg {
        KEY_ALG_P384_ROLLING => assert_eq!(public.len(), 49),
        KEY_ALG_ML_DSA_65 => assert_eq!(public.len(), PQ_PUBLIC_LEN),
        _ => panic!("unsupported or reserved key algorithm"),
    }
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
        let mut out = [0u8; EVM_JOURNAL_LEN];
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
    assert!(path.len() % 4 == 0, "invalid path encoding");
    #[allow(clippy::chunks_exact_to_as_chunks)]
    let path: Vec<u32> = path
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().expect("four bytes")))
        .collect();
    assert_eq!(
        derivation::derive_ledger_ed25519_public(&seed, &path),
        input.address,
        "derived Ledger public key != address"
    );
    validate_commitment(input.pq_scheme, pq_public);
    assert_eq!(
        input.pq_public_hash,
        key_commitment_hash(input.pq_scheme, pq_public)
    );
    input
}

pub fn prove_evm_statement(
    seed: [u8; 64],
    path: Vec<u8>,
    input: EvmPublicInputs,
    pq_public: &[u8],
) -> EvmPublicInputs {
    assert_eq!(input.scheme, CLASSICAL_EVM_SECP256K1_BIP32);
    assert!(path.len() % 4 == 0, "invalid path encoding");
    #[allow(clippy::chunks_exact_to_as_chunks)]
    let path: Vec<u32> = path
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().expect("four bytes")))
        .collect();
    assert_eq!(
        derivation::derive_evm_secp256k1_address(&seed, &path),
        input.address,
        "derived EVM address != target"
    );
    validate_commitment(input.pq_scheme, pq_public);
    assert_eq!(
        input.pq_public_hash,
        key_commitment_hash(input.pq_scheme, pq_public)
    );
    input
}

/// Standard BIP-39 seed expansion; PBKDF2 never runs in the guest.
/// Host-only ML-DSA generation is intentionally not a guest operation.
#[cfg(feature = "host-pq")]
pub fn ml_dsa_65_public_from_seed(seed: &[u8; 32]) -> [u8; PQ_PUBLIC_LEN] {
    use fips204::traits::{KeyGen, SerDes};
    fips204::ml_dsa_65::KG::keygen_from_seed(seed)
        .0
        .into_bytes()
}

#[cfg(feature = "host-mnemonic")]
pub fn bip39_seed_from_mnemonic(mnemonic: &str, passphrase: &str) -> [u8; 64] {
    use zeroize::Zeroize;

    struct ZeroizeBytes(Vec<u8>);
    impl Drop for ZeroizeBytes {
        fn drop(&mut self) {
            self.0.as_mut_slice().zeroize();
        }
    }

    let parsed =
        parity_bip39::Mnemonic::parse_normalized(mnemonic).expect("invalid BIP39 mnemonic");
    let mut normalized_passphrase = alloc::borrow::Cow::Borrowed(passphrase);
    parity_bip39::Mnemonic::normalize_utf8_cow(&mut normalized_passphrase);
    let mut salt = ZeroizeBytes(Vec::from(&b"mnemonic"[..]));
    salt.0.extend_from_slice(normalized_passphrase.as_bytes());
    if let alloc::borrow::Cow::Owned(owned) = normalized_passphrase {
        drop(ZeroizeBytes(owned.into_bytes()));
    }
    let normalized = ZeroizeBytes(alloc::format!("{parsed}").into_bytes());
    let mut seed = [0u8; 64];
    pbkdf2::pbkdf2::<hmac::Hmac<sha2::Sha512>>(
        normalized.0.as_slice(),
        salt.0.as_slice(),
        2048,
        &mut seed,
    )
    .expect("valid PBKDF2 parameters");
    seed
}
