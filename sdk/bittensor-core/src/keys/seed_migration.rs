//! Seed-based Ledger/EVM migration wallets. No private classical leaf key is
//! used as PQ secret material: ξ commits to the BIP-39 seed and SCALE(path).
use pq_seed_statement::derivation::{
    try_derive_evm_secp256k1_address, try_derive_ledger_ed25519_public, try_pq_seed_from_bip39,
    try_validate_ledger_path,
};
use zeroize::{Zeroize, Zeroizing};

use super::PqMigrationKeypair;
use crate::error::CoreError;

pub const LEDGER_PQ_DOMAIN: &[u8] = pq_seed_statement::LEDGER_PQ_DOMAIN;
pub const EVM_PQ_DOMAIN: &[u8] = pq_seed_statement::EVM_PQ_DOMAIN;
pub const LEDGER_HASHED_V1_DOMAIN: &[u8] = b"bittensor/hashed/v1/ledger-ed25519";
pub const EVM_HASHED_V1_DOMAIN: &[u8] = b"bittensor/hashed/v1/evm-secp256k1";
pub const HARDENED: u32 = 0x8000_0000;
pub const LEDGER_COIN_TYPE: u32 = 354;

#[cfg(test)]
fn pq_public_from_seed(seed: &[u8; 32]) -> [u8; pq_seed_statement::PQ_PUBLIC_LEN] {
    use fips204::traits::{KeyGen, SerDes};
    fips204::ml_dsa_65::KG::keygen_from_seed(seed)
        .0
        .into_bytes()
}

fn crypto_err(message: impl Into<String>) -> CoreError {
    CoreError::Crypto(message.into())
}

/// Checksum-validated BIP-39 expansion; PBKDF2 runs only on the host.
pub fn bip39_seed_from_mnemonic(
    phrase: &str,
    passphrase: &str,
) -> Result<Zeroizing<[u8; 64]>, CoreError> {
    let parsed = bip39::Mnemonic::parse_normalized(phrase)
        .map_err(|error| crypto_err(format!("invalid BIP39 mnemonic: {error}")))?;
    // pq-seed-statement performs the exact standard NFKD PBKDF2 operation and avoids
    // exposing another Python cryptographic implementation.
    let normalized = Zeroizing::new(parsed.to_string());
    Ok(Zeroizing::new(pq_seed_statement::bip39_seed_from_mnemonic(
        &normalized,
        passphrase,
    )))
}

pub fn ledger_path(account: u32, index: u32) -> Result<[u32; 5], CoreError> {
    if account >= HARDENED || index >= HARDENED {
        return Err(crypto_err("Ledger path index exceeds 2^31 - 1"));
    }
    Ok([
        44 | HARDENED,
        LEDGER_COIN_TYPE | HARDENED,
        account | HARDENED,
        HARDENED,
        index | HARDENED,
    ])
}

pub fn default_evm_path(index: u32) -> Result<[u32; 5], CoreError> {
    if index >= HARDENED {
        return Err(crypto_err("EVM path index exceeds 2^31 - 1"));
    }
    Ok([44 | HARDENED, 60 | HARDENED, HARDENED, 0, index])
}

/// Parse m/44'/354'/0'/0'/0' or m/44'/60'/0'/0/0 without treating the path as
/// secret input in logs. The path is optional privacy, not a security secret.
pub fn parse_bip32_path(path: &str) -> Result<Vec<u32>, CoreError> {
    let mut parts = path.split('/');
    if parts.next() != Some("m") {
        return Err(crypto_err("BIP32 path must begin with m/"));
    }
    let path: Vec<u32> = parts
        .map(|part| {
            let (number, hardened) = part
                .strip_suffix(['\'', 'h', 'H'])
                .map_or((part, false), |number| (number, true));
            let index = number
                .parse::<u32>()
                .map_err(|_| crypto_err("invalid BIP32 path index"))?;
            if index >= HARDENED {
                return Err(crypto_err("BIP32 path index exceeds 2^31 - 1"));
            }
            Ok(index | if hardened { HARDENED } else { 0 })
        })
        .collect::<Result<_, CoreError>>()?;
    if path.is_empty() || path.len() > pq_seed_statement::derivation::MAX_DERIVATION_DEPTH {
        return Err(crypto_err("BIP32 path depth must be between 1 and 8"));
    }
    Ok(path)
}

pub fn derive_ledger_address(seed: &[u8; 64], path: &[u32]) -> Result<[u8; 32], CoreError> {
    try_derive_ledger_ed25519_public(seed, path).map_err(crypto_err)
}

pub fn derive_evm_address(seed: &[u8; 64], path: &[u32]) -> Result<[u8; 20], CoreError> {
    try_derive_evm_secp256k1_address(seed, path).map_err(crypto_err)
}

pub fn derive_ledger_pq_seed(
    seed: &[u8; 64],
    path: &[u32],
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    try_validate_ledger_path(path).map_err(crypto_err)?;
    try_pq_seed_from_bip39(seed, path, LEDGER_PQ_DOMAIN)
        .map(Zeroizing::new)
        .map_err(crypto_err)
}

pub fn derive_evm_pq_seed(seed: &[u8; 64], path: &[u32]) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    try_pq_seed_from_bip39(seed, path, EVM_PQ_DOMAIN)
        .map(Zeroizing::new)
        .map_err(crypto_err)
}

/// Derive a deterministic 32-byte V1 rotating master seed for a Ledger Ed25519 account.
pub fn derive_ledger_hashed_v1_seed(
    seed: &[u8; 64],
    path: &[u32],
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    try_validate_ledger_path(path).map_err(crypto_err)?;
    try_pq_seed_from_bip39(seed, path, LEDGER_HASHED_V1_DOMAIN)
        .map(Zeroizing::new)
        .map_err(crypto_err)
}

/// Derive a deterministic 32-byte V1 rotating master seed for an EVM secp256k1 account.
pub fn derive_evm_hashed_v1_seed(
    seed: &[u8; 64],
    path: &[u32],
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    try_pq_seed_from_bip39(seed, path, EVM_HASHED_V1_DOMAIN)
        .map(Zeroizing::new)
        .map_err(crypto_err)
}

pub fn ledger_pq_keypair(seed: &[u8; 64], path: &[u32]) -> Result<PqMigrationKeypair, CoreError> {
    let mut seed_copy = Zeroizing::new(*seed);
    let pq_seed = derive_ledger_pq_seed(&seed_copy, path)?;
    let result = PqMigrationKeypair::from_pq_seed_ref(&pq_seed);
    seed_copy.zeroize();
    result
}

pub fn evm_pq_keypair(seed: &[u8; 64], path: &[u32]) -> Result<PqMigrationKeypair, CoreError> {
    let mut seed_copy = Zeroizing::new(*seed);
    let pq_seed = derive_evm_pq_seed(&seed_copy, path)?;
    let result = PqMigrationKeypair::from_pq_seed_ref(&pq_seed);
    seed_copy.zeroize();
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const ABANDON: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn paths_and_pq_seed_are_seed_bound() {
        let seed = bip39_seed_from_mnemonic(ABANDON, "").unwrap();
        let l0 = ledger_path(0, 0).unwrap();
        let l1 = ledger_path(0, 1).unwrap();
        let e0 = default_evm_path(0).unwrap();
        assert_eq!(parse_bip32_path("m/44'/354'/0'/0'/0'").unwrap(), l0);
        assert_eq!(parse_bip32_path("m/44'/60'/0'/0/0").unwrap(), e0);
        assert_eq!(
            parse_bip32_path("m/44'/60'/1'/0/0").unwrap(),
            [44 | HARDENED, 60 | HARDENED, 1 | HARDENED, 0, 0]
        );
        assert!(parse_bip32_path("m/44'/60'/2147483648/0/0").is_err());
        assert!(bip39_seed_from_mnemonic("abandon abandon about", "").is_err());
        assert_eq!(
            derive_ledger_address(&seed, &l0).unwrap(),
            hex::decode("45ba94a6b068f7330138bdb2f94e4c3fb89fc8b972c62cc398bd9e97147f79cb")
                .unwrap()
                .as_slice()
        );
        assert_eq!(
            derive_evm_address(&seed, &e0).unwrap(),
            hex::decode("9858effd232b4033e47d90003d41ec34ecaeda94")
                .unwrap()
                .as_slice()
        );
        assert_ne!(
            derive_ledger_pq_seed(&seed, &l0).unwrap(),
            derive_ledger_pq_seed(&seed, &l1).unwrap()
        );
        assert_ne!(
            derive_ledger_pq_seed(&seed, &l0).unwrap(),
            derive_evm_pq_seed(&seed, &l0).unwrap()
        );
        assert_eq!(
            ledger_pq_keypair(&seed, &l0)
                .unwrap()
                .public_key()
                .as_slice(),
            pq_public_from_seed(&derive_ledger_pq_seed(&seed, &l0).unwrap())
        );
        assert_eq!(
            evm_pq_keypair(&seed, &e0).unwrap().public_key().as_slice(),
            pq_public_from_seed(&derive_evm_pq_seed(&seed, &e0).unwrap())
        );
        assert!(evm_pq_keypair(&seed, &e0).is_ok());
    }

    #[test]
    fn non_hardened_and_invalid_paths_return_errors_instead_of_panicking() {
        let seed = bip39_seed_from_mnemonic(ABANDON, "").unwrap();
        let non_hardened = parse_bip32_path("m/44'/354'/0'/0/0").unwrap();
        assert!(derive_ledger_address(&seed, &non_hardened).is_err());
        assert!(derive_ledger_pq_seed(&seed, &non_hardened).is_err());
        assert!(ledger_pq_keypair(&seed, &non_hardened).is_err());
        assert!(derive_ledger_address(&seed, &[]).is_err());
        assert!(derive_evm_address(&seed, &[]).is_err());
        assert!(derive_evm_pq_seed(&seed, &[]).is_err());
        assert!(ledger_path(HARDENED, 0).is_err());
        assert!(ledger_path(0, HARDENED).is_err());
        assert!(default_evm_path(HARDENED).is_err());
    }

    #[test]
    fn bip39_passphrase_applies_nfkd_normalization() {
        let nfc = bip39_seed_from_mnemonic(ABANDON, "caf\u{00e9}").unwrap();
        let nfd = bip39_seed_from_mnemonic(ABANDON, "cafe\u{0301}").unwrap();
        assert_eq!(nfc, nfd);
        assert_ne!(nfc, bip39_seed_from_mnemonic(ABANDON, "cafe").unwrap());
    }
}
