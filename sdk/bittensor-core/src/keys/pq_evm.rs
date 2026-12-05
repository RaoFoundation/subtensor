//! Ethereum ownership proofs for permanent H160 post-quantum authorization.
//! Keep this client derivation separate from the no-std seed-proof statement;
//! the shared vector and derivation domain make the merge boundary explicit.

#![allow(clippy::indexing_slicing)]

use bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint;
use bip39::Mnemonic;
use blake2::{digest::consts::U32, Blake2b, Digest};
use codec::Encode;
use sp_core::{ecdsa, hashing, Pair};
use zeroize::Zeroizing;

use crate::{error::CoreError, keys::PqMigrationKeypair};

pub const DEFAULT_ETH_PATH: &str = "m/44'/60'/0'/0/0";
pub const H160_BIND_DOMAIN: &[u8; 22] = b"bittensor/pq-bind-h160";
pub const EVM_PQ_DERIVATION_DOMAIN: &[u8] = b"bittensor/ml-dsa-65/evm-secp256k1";

fn err(message: impl Into<String>) -> CoreError {
    CoreError::Crypto(message.into())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvmPqDerivation {
    pub h160: [u8; 20],
    pub mapped_account: [u8; 32],
    pub pq_public: [u8; 1952],
    pub eth_signature: [u8; 65],
    pub pq_signature: [u8; 3309],
}

pub fn h160_bind_message(genesis: &[u8; 32], address: &[u8; 20], public: &[u8]) -> String {
    format!(
        "bittensor/pq-bind-h160\ngenesis: 0x{}\naddress: 0x{}\nscheme: ml-dsa-65\npq_key: 0x{}",
        hex::encode(genesis),
        hex::encode(address),
        hex::encode(hashing::blake2_256(public)),
    )
}

pub fn h160_bind_pq_payload(genesis: &[u8; 32], address: &[u8; 20]) -> Vec<u8> {
    (genesis, address, H160_BIND_DOMAIN).encode()
}

pub fn mapped_evm_account(address: &[u8; 20]) -> [u8; 32] {
    let mut preimage = [0u8; 24];
    preimage[..4].copy_from_slice(b"evm:");
    preimage[4..].copy_from_slice(address);
    hashing::blake2_256(&preimage)
}

pub fn h160_from_ecdsa_public(public: &ecdsa::Public) -> [u8; 20] {
    let compressed = public.0;
    let point = bip32::secp256k1::PublicKey::from_sec1_bytes(&compressed)
        .expect("sp-core only constructs valid secp256k1 public keys");
    let encoded = point.to_encoded_point(false);
    let hash = hashing::keccak_256(&encoded.as_bytes()[1..]);
    hash[12..].try_into().expect("H160 suffix")
}

pub fn h160_from_private_key(private_key: &[u8]) -> Result<[u8; 20], CoreError> {
    let secret = Zeroizing::new(
        <[u8; 32]>::try_from(private_key)
            .map_err(|_| err("secp256k1 private key must be exactly 32 bytes"))?,
    );
    let pair = ecdsa::Pair::from_seed_slice(secret.as_slice())
        .map_err(|_| err("invalid secp256k1 private key"))?;
    Ok(h160_from_ecdsa_public(&pair.public()))
}

pub fn eth_path(index: u32) -> String {
    format!("m/44'/60'/0'/0/{index}")
}

pub fn path_numbers(path: &str) -> Result<Vec<u32>, CoreError> {
    let parsed: bip32::DerivationPath = path.parse().map_err(|_| err("invalid BIP32 path"))?;
    Ok(parsed.into_iter().map(u32::from).collect())
}

/// The common pre-freeze/post-crack ML-DSA derivation. `path` is SCALE Vec<u32>,
/// including the compact length prefix. This intentionally uses the full BIP39
/// seed, not the 32-byte Substrate mini secret.
pub fn derive_evm_pq_seed(bip39_seed: &[u8; 64], path: &[u32]) -> [u8; 32] {
    let mut hasher = Blake2b::<U32>::new();
    hasher.update(bip39_seed);
    hasher.update(EVM_PQ_DERIVATION_DOMAIN);
    hasher.update(path.encode());
    hasher.finalize().into()
}

pub fn derive_h160_bind(
    mnemonic: &str,
    passphrase: Option<&str>,
    path: &str,
    genesis: &[u8; 32],
) -> Result<EvmPqDerivation, CoreError> {
    let parsed = Mnemonic::parse_normalized(mnemonic).map_err(|_| err("invalid mnemonic"))?;
    let seed = Zeroizing::new(parsed.to_seed(passphrase.unwrap_or("")));
    let numbers = path_numbers(path)?;
    let extended = bip32::XPrv::derive_from_path(
        seed.as_slice(),
        &path.parse().map_err(|_| err("invalid BIP32 path"))?,
    )
    .map_err(|_| err("could not derive Ethereum private key"))?;
    let secret = Zeroizing::new(extended.to_bytes());
    let pair = ecdsa::Pair::from_seed_slice(secret.as_slice())
        .map_err(|_| err("invalid secp256k1 private key"))?;
    let h160 = h160_from_ecdsa_public(&pair.public());
    let pq = PqMigrationKeypair::from_pq_seed(derive_evm_pq_seed(&seed, &numbers))?;
    sign_h160_bind(&pair, &pq, &h160, genesis)
}

pub fn derive_h160_bind_from_private_key(
    private_key: &[u8],
    pq: &PqMigrationKeypair,
    genesis: &[u8; 32],
) -> Result<EvmPqDerivation, CoreError> {
    let secret = Zeroizing::new(
        <[u8; 32]>::try_from(private_key)
            .map_err(|_| err("secp256k1 private key must be exactly 32 bytes"))?,
    );
    let pair = ecdsa::Pair::from_seed_slice(secret.as_slice())
        .map_err(|_| err("invalid secp256k1 private key"))?;
    let h160 = h160_from_ecdsa_public(&pair.public());
    sign_h160_bind(&pair, pq, &h160, genesis)
}

fn sign_h160_bind(
    pair: &ecdsa::Pair,
    pq: &PqMigrationKeypair,
    h160: &[u8; 20],
    genesis: &[u8; 32],
) -> Result<EvmPqDerivation, CoreError> {
    let message = h160_bind_message(genesis, h160, pq.public_key());
    let mut prefixed = format!("\x19Ethereum Signed Message:\n{}", message.len()).into_bytes();
    prefixed.extend_from_slice(message.as_bytes());
    let eth_signature = pair.sign_prehashed(&hashing::keccak_256(&prefixed)).0;
    let pq_signature = pq.sign_for_address_with_randomness(
        mapped_evm_account(h160),
        &h160_bind_pq_payload(genesis, h160),
        &[0; 32],
    )?;
    Ok(EvmPqDerivation {
        h160: *h160,
        mapped_account: mapped_evm_account(h160),
        pq_public: *pq.public_key(),
        eth_signature,
        pq_signature: pq_signature.sig,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::keys::ss58_from_public;

    const MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn ethereum_derivation_matches_independent_vectors() {
        let seed = Mnemonic::parse_normalized(MNEMONIC).unwrap().to_seed("");
        let zero =
            bip32::XPrv::derive_from_path(&seed, &DEFAULT_ETH_PATH.parse().unwrap()).unwrap();
        assert_eq!(
            h160_from_private_key(&zero.to_bytes()).unwrap(),
            hex::decode("9858effd232b4033e47d90003d41ec34ecaeda94")
                .unwrap()
                .as_slice()
        );
        let one = bip32::XPrv::derive_from_path(&seed, &eth_path(1).parse().unwrap()).unwrap();
        assert_eq!(
            h160_from_private_key(&one.to_bytes()).unwrap(),
            hex::decode("6fac4d18c912343bf86fa7049364dd4e424ab9c0")
                .unwrap()
                .as_slice()
        );
    }

    #[test]
    fn invalid_private_keys_are_rejected_without_panicking() {
        for invalid in [[0u8; 32], [0xff; 32]] {
            assert!(h160_from_private_key(&invalid).is_err());
        }
    }

    #[test]
    fn bind_encoding_and_mapped_account_are_stable() {
        let genesis = [1; 32];
        let h160 = [2; 20];
        let public = [3; 1952];
        let message = h160_bind_message(&genesis, &h160, &public);
        assert!(message.starts_with("bittensor/pq-bind-h160\ngenesis: 0x010101"));
        assert!(message.contains(
            "\naddress: 0x0202020202020202020202020202020202020202\nscheme: ml-dsa-65\npq_key: 0x"
        ));
        assert!(!message.ends_with('\n'));
        let payload = h160_bind_pq_payload(&genesis, &h160);
        assert_eq!(payload.len(), 74);
        assert_eq!(&payload[52..], H160_BIND_DOMAIN);
        assert_eq!(
            mapped_evm_account(&[0; 20]),
            hashing::blake2_256(b"evm:\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0")
        );
        assert_eq!(ss58_from_public(mapped_evm_account(&h160), 42).len(), 48);
    }

    #[test]
    fn real_derived_bind_verifies_and_pq_derivation_commits_to_path() {
        let derived = derive_h160_bind(MNEMONIC, None, DEFAULT_ETH_PATH, &[7; 32]).unwrap();
        assert_eq!(
            derived.h160,
            hex::decode("9858effd232b4033e47d90003d41ec34ecaeda94")
                .unwrap()
                .as_slice()
        );
        assert!(crate::keys::verify_pq_transaction(
            &derived.pq_public,
            &h160_bind_pq_payload(&[7; 32], &derived.h160),
            &derived.pq_signature
        ));
        let seed = Mnemonic::parse_normalized(MNEMONIC).unwrap().to_seed("");
        assert_ne!(
            derive_evm_pq_seed(&seed, &path_numbers(DEFAULT_ETH_PATH).unwrap()),
            derive_evm_pq_seed(&seed, &path_numbers(&eth_path(1)).unwrap())
        );
    }
}
