//! Ethereum ownership proofs for permanent H160 post-quantum authorization.
//! Seed and PQ derivation share the canonical seed-migration implementation.

#![allow(clippy::indexing_slicing)]

use bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint;
use codec::Encode;
use sp_core::{ecdsa, hashing, Pair};
use zeroize::Zeroizing;

use crate::{
    error::CoreError,
    keys::{bip39_seed_from_mnemonic, derive_evm_address, evm_pq_keypair, PqMigrationKeypair},
};

pub const DEFAULT_ETH_PATH: &str = "m/44'/60'/0'/0/0";
pub const H160_BIND_DOMAIN: &[u8; 22] = b"bittensor/pq-bind-h160";
pub const H160_COMMITMENT_BIND_DOMAIN: &str = "bittensor/pq-bind-h160-commitment";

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

/// Human-readable EIP-191 (`personal_sign`) statement for binding an H160 account
/// to a tagged PQ commitment `(key_alg, commitment)`.
pub fn evm_commitment_bind_message(
    genesis: &[u8; 32],
    address: &[u8; 20],
    key_alg: u8,
    commitment: &[u8; 32],
) -> Result<String, CoreError> {
    let alg_name = match key_alg {
        super::KEY_ALG_P384_ROLLING => "p384-rolling",
        super::KEY_ALG_ML_DSA_65 => "ml-dsa-65",
        _ => return Err(err("unsupported PQ commitment key algorithm")),
    };
    Ok(format!(
        "{H160_COMMITMENT_BIND_DOMAIN}\ngenesis: 0x{}\naddress: 0x{}\nalg: {alg_name}\ncommitment: 0x{}",
        hex::encode(genesis),
        hex::encode(address),
        hex::encode(commitment),
    ))
}

/// Convenience wrapper computing `commitment_hash(key_alg, public)` and returning
/// the exact UTF-8 bytes of the EIP-191 commitment binding statement.
pub fn commitment_bind_message(
    genesis: &[u8; 32],
    address: &[u8; 20],
    key_alg: u8,
    public: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let commitment = super::commitment_hash(key_alg, public);
    evm_commitment_bind_message(genesis, address, key_alg, &commitment).map(String::into_bytes)
}

/// Sign `message` with EIP-191 `personal_sign` framing:
/// `keccak256("\x19Ethereum Signed Message:\n" || len(message) || message)`.
pub fn sign_ethereum_message(pair: &ecdsa::Pair, message: &[u8]) -> [u8; 65] {
    let mut prefixed = format!("\x19Ethereum Signed Message:\n{}", message.len()).into_bytes();
    prefixed.extend_from_slice(message);
    pair.sign_prehashed(&hashing::keccak_256(&prefixed)).0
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

pub fn h160_from_ecdsa_public(public: &ecdsa::Public) -> Result<[u8; 20], CoreError> {
    let compressed = public.0;
    let point = bip32::secp256k1::PublicKey::from_sec1_bytes(&compressed)
        .map_err(|_| err("invalid secp256k1 public key"))?;
    let encoded = point.to_encoded_point(false);
    let hash = hashing::keccak_256(&encoded.as_bytes()[1..]);
    let mut address = [0u8; 20];
    address.copy_from_slice(&hash[12..]);
    Ok(address)
}

#[cfg(any(test, feature = "host"))]
pub fn evm_private_key_from_mnemonic(
    mnemonic: &str,
    passphrase: Option<&str>,
    path: &str,
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    let seed = bip39_seed_from_mnemonic(mnemonic, passphrase.unwrap_or(""))?;
    let extended = bip32::XPrv::derive_from_path(
        seed.as_slice(),
        &path.parse().map_err(|_| err("invalid BIP32 path"))?,
    )
    .map_err(|_| err("could not derive Ethereum private key"))?;
    Ok(Zeroizing::new(extended.to_bytes()))
}

pub fn h160_from_private_key(private_key: &[u8]) -> Result<[u8; 20], CoreError> {
    let secret = Zeroizing::new(
        <[u8; 32]>::try_from(private_key)
            .map_err(|_| err("secp256k1 private key must be exactly 32 bytes"))?,
    );
    let pair = ecdsa::Pair::from_seed_slice(secret.as_slice())
        .map_err(|_| err("invalid secp256k1 private key"))?;
    h160_from_ecdsa_public(&pair.public())
}

pub fn eth_path(index: u32) -> String {
    format!("m/44'/60'/0'/0/{index}")
}

/// Parse through the same depth-checked implementation as seed migration.
pub fn path_numbers(path: &str) -> Result<Vec<u32>, CoreError> {
    super::seed_migration::parse_bip32_path(path)
}

pub fn derive_h160_bind(
    mnemonic: &str,
    passphrase: Option<&str>,
    path: &str,
    genesis: &[u8; 32],
) -> Result<EvmPqDerivation, CoreError> {
    let seed = bip39_seed_from_mnemonic(mnemonic, passphrase.unwrap_or(""))?;
    let numbers = path_numbers(path)?;
    let extended = bip32::XPrv::derive_from_path(
        seed.as_slice(),
        &path.parse().map_err(|_| err("invalid BIP32 path"))?,
    )
    .map_err(|_| err("could not derive Ethereum private key"))?;
    let secret = Zeroizing::new(extended.to_bytes());
    let pair = ecdsa::Pair::from_seed_slice(secret.as_slice())
        .map_err(|_| err("invalid secp256k1 private key"))?;
    let h160 = derive_evm_address(&seed, &numbers)?;
    let pq = evm_pq_keypair(&seed, &numbers)?;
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
    let h160 = h160_from_ecdsa_public(&pair.public())?;
    sign_h160_bind(&pair, pq, &h160, genesis)
}

fn sign_h160_bind(
    pair: &ecdsa::Pair,
    pq: &PqMigrationKeypair,
    h160: &[u8; 20],
    genesis: &[u8; 32],
) -> Result<EvmPqDerivation, CoreError> {
    let message = h160_bind_message(genesis, h160, pq.public_key());
    let eth_signature = sign_ethereum_message(pair, message.as_bytes());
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

/// Derive a 20-byte Ethereum H160 address from a compressed 33-byte secp256k1 public key.
pub fn h160_from_compressed_public(public_key: &[u8]) -> Result<[u8; 20], CoreError> {
    let public: [u8; 33] = public_key
        .try_into()
        .map_err(|_| err("compressed public key required"))?;
    h160_from_ecdsa_public(&ecdsa::Public::from(public))
}

/// Sign an EIP-191 H160 commitment-binding message using a 32-byte secp256k1 private key.
pub fn evm_commitment_signature_from_private_key(
    private_key: &[u8],
    genesis: &[u8; 32],
    address: &[u8; 20],
    public: &[u8],
    key_alg: u8,
) -> Result<[u8; 65], CoreError> {
    if key_alg > super::KEY_ALG_ML_DSA_65
        || (key_alg == super::KEY_ALG_ML_DSA_65 && public.len() != 1952)
        || (key_alg == super::KEY_ALG_P384_ROLLING && public.len() != 49)
    {
        return Err(err(
            "unsupported key algorithm or invalid public key length",
        ));
    }
    let private: [u8; 32] = private_key
        .try_into()
        .map_err(|_| err("private key must be exactly 32 bytes"))?;
    let pair =
        ecdsa::Pair::from_seed_slice(&private).map_err(|_| err("invalid secp256k1 private key"))?;
    if h160_from_ecdsa_public(&pair.public())? != *address {
        return Err(err("private key does not match H160 address"));
    }
    let message = commitment_bind_message(genesis, address, key_alg, public)?;
    Ok(sign_ethereum_message(&pair, &message))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::keys::{derive_evm_pq_seed, parse_bip32_path, ss58_from_public};

    const MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn ethereum_derivation_matches_independent_vectors() {
        let seed = bip39_seed_from_mnemonic(MNEMONIC, "").unwrap();
        let numbers = parse_bip32_path(DEFAULT_ETH_PATH).unwrap();
        let zero =
            bip32::XPrv::derive_from_path(seed.as_slice(), &DEFAULT_ETH_PATH.parse().unwrap())
                .unwrap();
        let zero_address = h160_from_private_key(&zero.to_bytes()).unwrap();
        assert_eq!(
            zero_address,
            hex::decode("9858effd232b4033e47d90003d41ec34ecaeda94")
                .unwrap()
                .as_slice()
        );
        assert_eq!(derive_evm_address(&seed, &numbers).unwrap(), zero_address);
        let one =
            bip32::XPrv::derive_from_path(seed.as_slice(), &eth_path(1).parse().unwrap()).unwrap();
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
        let commitment = crate::keys::commitment_hash(1, &public);
        let commitment_message = commitment_bind_message(&genesis, &h160, 1, &public).unwrap();
        let expected_text = format!(
            "bittensor/pq-bind-h160-commitment\ngenesis: 0x{}\naddress: 0x{}\nalg: ml-dsa-65\ncommitment: 0x{}",
            hex::encode(genesis),
            hex::encode(h160),
            hex::encode(commitment),
        );
        assert_eq!(commitment_message, expected_text.as_bytes());
        assert!(!expected_text.ends_with('\n'));
        let p384_msg = evm_commitment_bind_message(&genesis, &h160, 0, &commitment).unwrap();
        assert!(p384_msg.contains("\nalg: p384-rolling\ncommitment: 0x"));
        assert!(evm_commitment_bind_message(&genesis, &h160, 2, &commitment).is_err());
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
        let seed = bip39_seed_from_mnemonic(MNEMONIC, "").unwrap();
        assert_ne!(
            derive_evm_pq_seed(&seed, &parse_bip32_path(DEFAULT_ETH_PATH).unwrap()).unwrap(),
            derive_evm_pq_seed(&seed, &parse_bip32_path(&eth_path(1)).unwrap()).unwrap()
        );
    }
}
