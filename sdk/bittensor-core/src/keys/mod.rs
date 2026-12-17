//! Substrate `sp-core` key primitives (absorbed from `py-sp-core`).
//!
//! Keypair derivation, signing, verification, sealed-box encryption, and
//! SS58 codec — built against the same `sp-core` revision as the runtime, so
//! client crypto can never drift from the chain's.

// Client-side code: slicing and arithmetic on locally validated buffers is
// the norm here, and this crate never runs inside the runtime.
#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use ed25519_zebra::{SigningKey, VerificationKey};
#[cfg(feature = "host")]
use sodiumoxide::crypto::box_;
#[cfg(feature = "host")]
use sodiumoxide::crypto::sealedbox;
#[cfg(feature = "host")]
use sodiumoxide::crypto::sign::ed25519 as sign_ed25519;
use sp_core::crypto::{Pair as PairT, Ss58AddressFormat};
use sp_core::{ed25519, sr25519, ByteArray};
use zeroize::Zeroizing;

use crate::error::CoreError;

mod base58;
mod ed25519_seed;
mod hashed;
pub use hashed::{
    derive_hashed_v1_migration_seed, derive_substrate_suri_hashed_v1_seed, hashed_v1_alg_byte,
    scope_hashed_v1_migration_seed, verify_hashed_authorization,
    verify_hashed_authorization_for_account, HashedKeypair, KEY_ALG_HASHED_V1_ED25519,
    KEY_ALG_HASHED_V1_SR25519,
};
mod falcon;
mod mldsa;
pub use mldsa::{verify_mldsa_authorization, MldsaKeypair, ROLE_TRANSACTION};
mod p384_rolling;
pub use p384_rolling::{
    commitment_hash, verify_signature as verify_p384_rolling_signature,
    verify_transition_signature as verify_p384_transition_signature, P384RollingKeypair,
    P384RollingSignature, P384TransitionSignature, DEFAULT_RECOVERY_SCAN_LIMIT, KEY_ALG_ML_DSA_65,
    KEY_ALG_P384_ROLLING, P384_DERIVATION_DOMAIN, P384_TRANSACTION_DOMAIN, P384_TRANSITION_DOMAIN,
    P384_TRANSITION_SIGNATURE_VERSION,
};
#[cfg(feature = "host")]
mod pq_consensus;
mod pq_migration;
#[cfg(feature = "host")]
pub use pq_consensus::{PqConsensusKeys, PQ_AUTHORITY_SCHEMES};
pub use pq_migration::{
    derive_ml_dsa_44_seed, derive_pq_seed, derive_slh_pq_seed, derive_substrate_suri_address,
    derive_substrate_suri_pq_seed, mini_secret_from_mnemonic, sign_ec_binding_with_randomness,
    verify_ec_binding, verify_ml_dsa_44_pq_transaction, verify_ml_dsa_44_sudo_binding,
    verify_pq_transaction, verify_slh_ec_binding, verify_slh_pq_transaction,
    MlDsa44PqMigrationKeypair, MlDsa44PqMigrationSignature, PqMigrationKeypair,
    PqMigrationSignature, SlhPqMigrationKeypair, SlhPqMigrationSignature, CRYPTO_PQ_MIGRATION,
    PQ_MIGRATION_SIGNATURE_VERSION, PQ_ML_DSA_44_KEY_TYPE, PQ_ML_DSA_44_PUBLIC_KEY_LEN,
    PQ_ML_DSA_44_SIGNATURE_LEN, PQ_ML_DSA_44_SIGNATURE_VERSION, PQ_PUBLIC_KEY_LEN,
    PQ_SIGNATURE_LEN, PQ_SLH_KEY_TYPE, PQ_SLH_MIGRATION_SIGNATURE_VERSION, PQ_SLH_PUBLIC_KEY_LEN,
    PQ_SLH_SIGNATURE_LEN, PQ_TRANSACTION_CONTEXT,
};
#[cfg(feature = "host")]
pub use pq_migration::{
    ml_dsa_44_pq_keyfile_data, ml_dsa_44_pq_keypair_from_keyfile_data, pq_keyfile_data,
    pq_keypair_from_keyfile_data, slh_pq_keyfile_data, slh_pq_keypair_from_keyfile_data,
};
mod seed_migration;
pub use seed_migration::{
    bip39_seed_from_mnemonic, default_evm_path, derive_evm_address, derive_evm_hashed_v1_seed,
    derive_evm_pq_seed, derive_ledger_address, derive_ledger_hashed_v1_seed, derive_ledger_pq_seed,
    evm_pq_keypair, ledger_path, ledger_pq_keypair, parse_bip32_path, EVM_HASHED_V1_DOMAIN,
    EVM_PQ_DOMAIN, HARDENED, LEDGER_COIN_TYPE, LEDGER_HASHED_V1_DOMAIN, LEDGER_PQ_DOMAIN,
};
mod pq_evm;
#[cfg(any(test, feature = "host"))]
pub use pq_evm::evm_private_key_from_mnemonic;
pub use pq_evm::{
    commitment_bind_message, derive_h160_bind, derive_h160_bind_from_private_key, eth_path,
    evm_commitment_bind_message, evm_commitment_signature_from_private_key, h160_bind_message,
    h160_bind_pq_payload, h160_from_compressed_public, h160_from_ecdsa_public,
    h160_from_private_key, mapped_evm_account, path_numbers, sign_ethereum_message,
    EvmPqDerivation, DEFAULT_ETH_PATH, H160_BIND_DOMAIN, H160_COMMITMENT_BIND_DOMAIN,
};
mod receiving;
pub use receiving::{
    decode_hashed_receiving_address, decode_mldsa_receiving_address,
    encode_hashed_receiving_address, encode_mldsa_receiving_address,
};
#[cfg(feature = "host")]
mod encrypted_json;

/// Crypto type codes, matching the py-substrate-interface / btwallet convention.
pub const CRYPTO_ED25519: u8 = 0;
pub const CRYPTO_SR25519: u8 = 1;
pub const CRYPTO_ECDSA: u8 = 2;
/// Length of a compressed secp256k1 public key.
pub const ECDSA_PUBLIC_KEY_LEN: usize = sp_core::ecdsa::PUBLIC_KEY_SERIALIZED_SIZE;
/// Raw signature lengths per crypto type (without a MultiSignature variant byte).
pub const ED25519_SIGNATURE_LEN: usize = ed25519::SIGNATURE_SERIALIZED_SIZE;
pub const SR25519_SIGNATURE_LEN: usize = sr25519::SIGNATURE_SERIALIZED_SIZE;
pub const ECDSA_SIGNATURE_LEN: usize = sp_core::ecdsa::SIGNATURE_SERIALIZED_SIZE;
/// Versioned rotating commitment wrapper; initially wraps sr25519.
pub const CRYPTO_HASHED: u8 = 4;
pub const CRYPTO_HASHED_ED25519: u8 = 6;
/// SDK identifier; distinct from the ML-DSA wire algorithm value 4.
pub const CRYPTO_MLDSA65: u8 = 7;
/// Fixed-key ML-DSA-65. Preserve code 7 and all original rotating identities.
pub const CRYPTO_MLDSA65_FIXED: u8 = 8;
/// Deterministic P-384 rolling commitments; SDK code, not the wire enum index.
pub const CRYPTO_P384_ROLLING: u8 = 13;

pub const CRYPTO_FALCON512: u8 = 9;
pub const CRYPTO_FALCON512_HASHED: u8 = 10;
pub const CRYPTO_FALCON1024: u8 = 11;
pub const CRYPTO_FALCON1024_HASHED: u8 = 12;

/// Shape-correct fee-estimation proof. Contains no signing key or valid signature.
pub fn dummy_authorization(crypto_type: u8, account: [u8; 32]) -> Result<Vec<u8>, CoreError> {
    use codec::{Encode, MaxEncodedLen};
    use subtensor_hashed::{falcon, mldsa};
    if is_falcon_crypto(crypto_type) {
        let profile = pq_profile(crypto_type).ok_or_else(|| crypto_err("unknown PQ profile"))?;
        return Ok(falcon::SignerAddress {
            account,
            version: falcon::VERSION,
            algorithm: profile,
            generation: 0,
            public_key: vec![
                0;
                falcon::public_key_len(profile)
                    .ok_or_else(|| crypto_err("unknown Falcon profile"))?
            ],
            next_commitment: [1; 64],
            signature: vec![
                0;
                falcon::signature_len(profile)
                    .ok_or_else(|| crypto_err("unknown Falcon profile"))?
            ],
        }
        .encode());
    }
    if is_mldsa_crypto(crypto_type) {
        return Ok(mldsa::SignerAddress {
            account,
            version: mldsa::VERSION,
            algorithm: pq_profile(crypto_type).ok_or_else(|| crypto_err("unknown PQ profile"))?,
            generation: 0,
            public_key: [0; mldsa::PUBLIC_KEY_LEN],
            next_commitment: [1; 64],
            signature: [0; mldsa::SIGNATURE_LEN],
        }
        .encode());
    }
    if is_hashed_crypto(crypto_type) {
        return Ok(vec![0; subtensor_hashed::Proof::max_encoded_len()]);
    }
    if crypto_type == CRYPTO_ED25519 || crypto_type == CRYPTO_SR25519 {
        return Ok(vec![0; 64]);
    }
    Err(crypto_err("unsupported crypto type"))
}

pub fn is_falcon_crypto(crypto_type: u8) -> bool {
    matches!(
        crypto_type,
        CRYPTO_FALCON512 | CRYPTO_FALCON512_HASHED | CRYPTO_FALCON1024 | CRYPTO_FALCON1024_HASHED
    )
}

pub fn is_pq_crypto(crypto_type: u8) -> bool {
    is_mldsa_crypto(crypto_type) || is_falcon_crypto(crypto_type)
}

pub fn is_fixed_pq_crypto(crypto_type: u8) -> bool {
    matches!(
        crypto_type,
        CRYPTO_MLDSA65_FIXED | CRYPTO_FALCON512 | CRYPTO_FALCON1024
    )
}

pub fn pq_profile(crypto_type: u8) -> Option<u8> {
    match crypto_type {
        CRYPTO_MLDSA65 => Some(4),
        CRYPTO_MLDSA65_FIXED => Some(5),
        CRYPTO_FALCON512_HASHED => Some(6),
        CRYPTO_FALCON512 => Some(7),
        CRYPTO_FALCON1024_HASHED => Some(8),
        CRYPTO_FALCON1024 => Some(9),
        _ => None,
    }
}

pub fn is_mldsa_crypto(crypto_type: u8) -> bool {
    matches!(crypto_type, CRYPTO_MLDSA65 | CRYPTO_MLDSA65_FIXED)
}

pub fn is_hashed_crypto(crypto_type: u8) -> bool {
    matches!(crypto_type, CRYPTO_HASHED | CRYPTO_HASHED_ED25519)
}

pub fn is_rotating_crypto(crypto_type: u8) -> bool {
    is_hashed_crypto(crypto_type)
        || matches!(
            crypto_type,
            CRYPTO_MLDSA65 | CRYPTO_FALCON512_HASHED | CRYPTO_FALCON1024_HASHED
        )
}

/// Return `true` iff 32-byte `account` decompresses as neither Ed25519 (ZIP-215) nor Ristretto255.
pub fn rejects_legacy_public_keys(account: &[u8; 32]) -> bool {
    subtensor_hashed::mldsa::rejects_legacy_public_keys(account)
}

/// Compose account mode with a signing scheme; omitted mode preserves legacy codes.
pub fn account_crypto_type(crypto_type: u8, mode: Option<&str>) -> Result<u8, CoreError> {
    if is_falcon_crypto(crypto_type) {
        let (fixed, hashed) = if matches!(crypto_type, CRYPTO_FALCON512 | CRYPTO_FALCON512_HASHED) {
            (CRYPTO_FALCON512, CRYPTO_FALCON512_HASHED)
        } else {
            (CRYPTO_FALCON1024, CRYPTO_FALCON1024_HASHED)
        };
        return match mode {
            None => Ok(crypto_type),
            Some("hashed") => Ok(hashed),
            Some("standard") => Ok(fixed),
            _ => Err(crypto_err("account type must be standard or hashed")),
        };
    }
    if is_mldsa_crypto(crypto_type) {
        return match mode {
            None => Ok(crypto_type),
            Some("hashed") => Ok(CRYPTO_MLDSA65),
            Some("standard") => Ok(CRYPTO_MLDSA65_FIXED),
            _ => Err(crypto_err("account type must be standard or hashed")),
        };
    }
    let Some(mode) = mode else {
        return match crypto_type {
            CRYPTO_SR25519 | CRYPTO_ED25519 | CRYPTO_HASHED | CRYPTO_HASHED_ED25519 => {
                Ok(crypto_type)
            }
            _ => Err(crypto_err("unsupported signing scheme")),
        };
    };
    let scheme = match crypto_type {
        CRYPTO_SR25519 | CRYPTO_HASHED => CRYPTO_SR25519,
        CRYPTO_ED25519 | CRYPTO_HASHED_ED25519 => CRYPTO_ED25519,
        _ => return Err(crypto_err("unsupported signing scheme")),
    };
    match (mode, scheme) {
        ("standard", CRYPTO_SR25519) => Ok(CRYPTO_SR25519),
        ("standard", CRYPTO_ED25519) => Ok(CRYPTO_ED25519),
        ("hashed", CRYPTO_SR25519) => Ok(CRYPTO_HASHED),
        ("hashed", CRYPTO_ED25519) => Ok(CRYPTO_HASHED_ED25519),
        _ => Err(crypto_err("account type must be standard or hashed")),
    }
}

pub const DEFAULT_SS58_FORMAT: u16 = 42;

const MAX_SS58_ACCOUNT_ADDRESS_LEN: usize = 64;

fn crypto_err(msg: impl Into<String>) -> CoreError {
    CoreError::Crypto(msg.into())
}

#[cfg(feature = "host")]
pub(crate) fn ensure_sodium() -> Result<(), CoreError> {
    sodiumoxide::init().map_err(|_| crypto_err("failed to initialize libsodium"))?;
    Ok(())
}

// sp-core's CryptoBytes has several AsRef impls; pin down the byte view.
fn as_bytes<T: AsRef<[u8]>>(value: &T) -> Vec<u8> {
    value.as_ref().to_vec()
}

fn ed25519_public(secret: &Zeroizing<SigningKey>) -> [u8; 32] {
    let secret: &SigningKey = secret;
    VerificationKey::from(secret).into()
}

/// Decode the 32-byte account identity. Hashed identities are commitments, not
/// signing public keys; the historical function name remains for compatibility.
pub fn public_key_from_ss58(ss58_address: &str) -> Result<[u8; 32], CoreError> {
    if ss58_address.len() > MAX_SS58_ACCOUNT_ADDRESS_LEN {
        return Err(crypto_err("invalid ss58 address length"));
    }
    let decoded = base58::base58_decode(ss58_address)
        .ok_or_else(|| crypto_err("invalid ss58 address: invalid base58"))?;
    if decoded.len() != 35 && decoded.len() != 36 {
        return Err(crypto_err("invalid ss58 address: Length is bad"));
    }
    let (prefix_len, ident) = match decoded[0] {
        0..=63 => (1, decoded[0] as u16),
        64..=127 => {
            let lower = (decoded[0] << 2) | (decoded[1] >> 6);
            let upper = decoded[1] & 0b0011_1111;
            (2, (lower as u16) | ((upper as u16) << 8))
        }
        _ => return Err(crypto_err("invalid ss58 address prefix")),
    };
    if Ss58AddressFormat::from(ident).is_reserved() {
        return Err(crypto_err("invalid ss58 address format"));
    }
    if decoded.len() != prefix_len + 32 + 2 {
        return Err(crypto_err("invalid ss58 account length"));
    }
    let body_end = prefix_len + 32;
    let mut checksum_input = Vec::with_capacity(7 + body_end);
    checksum_input.extend_from_slice(b"SS58PRE");
    checksum_input.extend_from_slice(&decoded[..body_end]);
    let checksum = sp_core::hashing::blake2_512(&checksum_input);
    if decoded[body_end] != checksum[0] || decoded[body_end + 1] != checksum[1] {
        return Err(crypto_err("invalid ss58 checksum"));
    }
    <[u8; 32]>::try_from(&decoded[prefix_len..body_end])
        .map_err(|_| crypto_err("invalid ss58 public key length"))
}

/// ss58 rendering, byte-identical to sp-core's `to_ss58check_with_version`
/// but ~6x faster (see `base58.rs`); every decoded account id goes through
/// here, thousands per storage-map page / metagraph payload.
pub fn ss58_from_public(public_key: [u8; 32], ss58_format: u16) -> String {
    // "SS58PRE" ++ prefix (1-2 bytes) ++ key (32) ++ checksum (2)
    let mut buf = [0u8; 7 + 2 + 32 + 2];
    buf[..7].copy_from_slice(b"SS58PRE");
    let ident = ss58_format & 0b0011_1111_1111_1111;
    let prefix_len = if ident < 64 {
        buf[7] = ident as u8;
        1
    } else {
        // Two-byte prefix encoding per the ss58 registry spec.
        buf[7] = (((ident & 0b0000_0000_1111_1100) >> 2) as u8) | 0b0100_0000;
        buf[8] = ((ident >> 8) as u8) | (((ident & 0b11) as u8) << 6);
        2
    };
    buf[7 + prefix_len..7 + prefix_len + 32].copy_from_slice(&public_key);
    let body_end = 7 + prefix_len + 32;
    let checksum = sp_core::hashing::blake2_512(&buf[..body_end]);
    buf[body_end] = checksum[0];
    buf[body_end + 1] = checksum[1];
    base58::base58_encode(&buf[7..body_end + 2])
}

/// Account id of a secp256k1 public key: `blake2_256(compressed_pubkey)`,
/// the `MultiSigner::Ecdsa` -> `AccountId32` mapping the chain uses.
pub fn account_id_from_ecdsa_public(public_key: &[u8]) -> Result<[u8; 32], CoreError> {
    let compressed = <[u8; ECDSA_PUBLIC_KEY_LEN]>::try_from(public_key).map_err(|_| {
        crypto_err(format!(
            "ecdsa public key must be {ECDSA_PUBLIC_KEY_LEN} bytes (compressed secp256k1)"
        ))
    })?;
    if !matches!(compressed[0], 0x02 | 0x03) {
        return Err(crypto_err(
            "ecdsa public key must be compressed (0x02/0x03 prefix)",
        ));
    }
    Ok(sp_core::hashing::blake2_256(&compressed))
}

/// SS58 address of a compressed secp256k1 public key.
pub fn ss58_from_ecdsa_public(public_key: &[u8], ss58_format: u16) -> Result<String, CoreError> {
    Ok(ss58_from_public(
        account_id_from_ecdsa_public(public_key)?,
        ss58_format,
    ))
}

fn verify_with_crypto(
    crypto_type: u8,
    public_key: &[u8; 32],
    message: &[u8],
    signature: &[u8],
) -> Result<bool, CoreError> {
    match crypto_type {
        CRYPTO_ECDSA => {
            let sig = sp_core::ecdsa::Signature::from_slice(signature)
                .map_err(|_| crypto_err("invalid ecdsa signature length"))?;
            Ok(sig
                .recover(message)
                .is_some_and(|key| sp_core::hashing::blake2_256(key.as_ref()) == *public_key))
        }
        CRYPTO_SR25519 => {
            let public = sr25519::Public::from_raw(*public_key);
            let sig = sr25519::Signature::from_slice(signature)
                .map_err(|_| crypto_err("invalid sr25519 signature length"))?;
            Ok(sr25519::Pair::verify(&sig, message, &public))
        }
        CRYPTO_ED25519 => {
            let public = ed25519::Public::from_raw(*public_key);
            let sig = ed25519::Signature::from_slice(signature)
                .map_err(|_| crypto_err("invalid ed25519 signature length"))?;
            Ok(ed25519::Pair::verify(&sig, message, &public))
        }
        CRYPTO_HASHED | CRYPTO_HASHED_ED25519 => Ok(hashed::verify_message(
            crypto_type,
            public_key,
            message,
            signature,
        )),
        other => Err(crypto_err(format!("unknown crypto type {other}"))),
    }
}

#[cfg(feature = "host")]
fn ed25519_to_x25519_pk(public_key: &[u8; 32]) -> Result<box_::PublicKey, CoreError> {
    ensure_sodium()?;
    let ed25519_pk = sign_ed25519::PublicKey::from_slice(public_key)
        .ok_or_else(|| crypto_err("invalid ed25519 public key"))?;
    sign_ed25519::to_curve25519_pk(&ed25519_pk)
        .map_err(|_| crypto_err("failed to convert ed25519 public key to x25519"))
}

#[cfg(feature = "host")]
fn ed25519_x25519_from_secret(
    secret: &SigningKey,
) -> Result<(box_::PublicKey, box_::SecretKey), CoreError> {
    ensure_sodium()?;
    let seed = sign_ed25519::Seed::from_slice(secret.as_ref())
        .ok_or_else(|| crypto_err("failed to derive x25519 keypair for decryption"))?;
    let (pk, sk) = sign_ed25519::keypair_from_seed(&seed);
    let x25519_pk = sign_ed25519::to_curve25519_pk(&pk)
        .map_err(|_| crypto_err("failed to derive x25519 keypair for decryption"))?;
    let x25519_sk = sign_ed25519::to_curve25519_sk(&sk)
        .map_err(|_| crypto_err("failed to derive x25519 keypair for decryption"))?;
    Ok((x25519_pk, x25519_sk))
}

// Each Keypair holds exactly one variant; the size skew between ed25519 and
// public-only is irrelevant here.
#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub enum KeypairInner {
    /// Held only by `Zeroizing`, which erases the seed, expanded scalar and
    /// nonce prefix when dropped. `sp_core::ed25519::Pair` owns the same
    /// Zebra key without a wiping destructor, so it never holds this secret.
    Ed25519(Zeroizing<SigningKey>),
    Sr25519(sr25519::Pair),
    Hashed(HashedKeypair),
    Mldsa(MldsaKeypair),
    PublicOnly {
        public_key: [u8; 32],
        crypto_type: u8,
    },
}

impl KeypairInner {
    fn has_private_key(&self) -> bool {
        match self {
            KeypairInner::Ed25519(_) | KeypairInner::Sr25519(_) => true,
            KeypairInner::Hashed(pair) => pair.master_seed().is_some(),
            KeypairInner::Mldsa(pair) => pair.master_seed().is_some(),
            KeypairInner::PublicOnly { .. } => false,
        }
    }

    fn private_key_bytes(&self) -> Option<Vec<u8>> {
        match self {
            KeypairInner::Ed25519(secret) => Some(secret.as_ref().to_vec()),
            KeypairInner::Sr25519(pair) => Some(pair.to_raw_vec()),
            KeypairInner::Hashed(pair) => pair.master_seed().map(|seed| seed.to_vec()),
            KeypairInner::Mldsa(pair) => pair.master_seed().map(|seed| seed.to_vec()),
            KeypairInner::PublicOnly { .. } => None,
        }
    }
}

#[derive(Clone)]
struct DerivationSource {
    base_uri: Zeroizing<String>,
    password: Option<Zeroizing<String>>,
}

impl DerivationSource {
    fn from_mnemonic(mnemonic: &str, password: Option<&str>) -> Self {
        Self {
            base_uri: Zeroizing::new(mnemonic.to_owned()),
            password: password.map(|value| Zeroizing::new(value.to_owned())),
        }
    }

    fn from_uri(uri: &str) -> Self {
        let Some((base_uri, password)) = uri.split_once("///") else {
            return Self {
                base_uri: Zeroizing::new(uri.to_owned()),
                password: None,
            };
        };
        Self {
            base_uri: Zeroizing::new(base_uri.to_owned()),
            password: Some(Zeroizing::new(password.to_owned())),
        }
    }

    fn child(&self, path: &str) -> Result<Self, CoreError> {
        if path.is_empty() || !path.starts_with('/') || path.contains("///") {
            return Err(crypto_err(
                "derivation path must start with '/' and must not contain a password",
            ));
        }
        let mut base_uri = String::with_capacity(self.base_uri.len() + path.len());
        base_uri.push_str(self.base_uri.as_str());
        base_uri.push_str(path);
        Ok(Self {
            base_uri: Zeroizing::new(base_uri),
            password: self
                .password
                .as_ref()
                .map(|value| Zeroizing::new(value.as_str().to_owned())),
        })
    }

    fn secret_uri(&self) -> Zeroizing<String> {
        let password_len = self.password.as_ref().map_or(0, |value| value.len() + 3);
        let mut uri = String::with_capacity(self.base_uri.len() + password_len);
        uri.push_str(self.base_uri.as_str());
        if let Some(password) = &self.password {
            uri.push_str("///");
            uri.push_str(password.as_str());
        }
        Zeroizing::new(uri)
    }
}

/// A native keypair or a versioned hashed account backed by workspace crypto.
#[derive(Clone)]
pub struct Keypair {
    inner: KeypairInner,
    ss58_format: u16,
    derivation_source: Option<DerivationSource>,
    /// The BIP39 phrase this keypair was derived from, when known and
    /// sufficient on its own to re-derive the key (no derivation password).
    /// Written to keyfiles as ``secretPhrase`` for parity with the legacy
    /// btwallet format that third-party tools parse.
    mnemonic: Option<Zeroizing<String>>,
    /// The raw seed this keypair was derived from, when known. Written to
    /// keyfiles as ``secretSeed`` (legacy-format parity).
    seed: Option<Zeroizing<Vec<u8>>>,
}

impl Keypair {
    pub fn account_type(&self) -> &'static str {
        if is_rotating_crypto(self.crypto_type()) {
            "hashed"
        } else {
            "standard"
        }
    }

    pub fn signing_scheme(&self) -> &'static str {
        match self.crypto_type() {
            CRYPTO_HASHED | CRYPTO_SR25519 => "sr25519",
            CRYPTO_HASHED_ED25519 | CRYPTO_ED25519 => "ed25519",
            CRYPTO_MLDSA65 | CRYPTO_MLDSA65_FIXED => "mldsa65",
            CRYPTO_FALCON512 | CRYPTO_FALCON512_HASHED => "falcon512",
            CRYPTO_FALCON1024 | CRYPTO_FALCON1024_HASHED => "falcon1024",
            _ => "unknown",
        }
    }
    /// Public-only or full keypair from SS58 address and/or raw public key bytes.
    pub fn new(
        ss58_address: Option<&str>,
        public_key: Option<&[u8]>,
        crypto_type: u8,
        ss58_format: u16,
    ) -> Result<Self, CoreError> {
        match crypto_type {
            CRYPTO_SR25519
            | CRYPTO_ED25519
            | CRYPTO_HASHED
            | CRYPTO_HASHED_ED25519
            | CRYPTO_MLDSA65
            | CRYPTO_MLDSA65_FIXED
            | CRYPTO_FALCON512
            | CRYPTO_FALCON512_HASHED
            | CRYPTO_FALCON1024
            | CRYPTO_FALCON1024_HASHED => {}
            other => return Err(crypto_err(format!("unknown crypto type {other}"))),
        }

        let public_key = match (ss58_address, public_key) {
            (Some(addr), None) => public_key_from_ss58(addr)?,
            (None, Some(pk)) => <[u8; 32]>::try_from(pk)
                .map_err(|_| crypto_err("public key must be exactly 32 bytes"))?,
            (Some(addr), Some(pk)) => {
                let from_addr = public_key_from_ss58(addr)?;
                let from_pk = <[u8; 32]>::try_from(pk)
                    .map_err(|_| crypto_err("public key must be exactly 32 bytes"))?;
                if from_addr != from_pk {
                    return Err(crypto_err(
                        "ss58 address and public key refer to different accounts",
                    ));
                }
                from_pk
            }
            (None, None) => {
                return Err(crypto_err(
                    "no ss58 formatted address or public key provided",
                ));
            }
        };

        Ok(Self {
            inner: KeypairInner::PublicOnly {
                public_key,
                crypto_type,
            },
            ss58_format,
            derivation_source: None,
            mnemonic: None,
            seed: None,
        })
    }

    /// Derive a keypair from a BIP39 mnemonic (with optional password).
    pub fn from_mnemonic(
        mnemonic: &str,
        crypto_type: u8,
        password: Option<&str>,
    ) -> Result<Self, CoreError> {
        let (inner, seed) = match crypto_type {
            crypto if is_pq_crypto(crypto) => {
                let phrase = bip39::Mnemonic::parse_in(bip39::Language::English, mnemonic)
                    .map_err(|_| crypto_err("invalid post-quantum mnemonic"))?;
                if phrase.word_count() != 24 {
                    return Err(crypto_err(
                        "post-quantum wallets require a 24-word mnemonic with 256-bit entropy",
                    ));
                }
                let expanded = Zeroizing::new(phrase.to_seed(password.unwrap_or("")));
                let seed = expanded[..32].to_vec();
                (
                    KeypairInner::Mldsa(MldsaKeypair::from_seed(&seed, crypto_type)?),
                    seed,
                )
            }
            CRYPTO_SR25519 => {
                let (pair, seed) = sr25519::Pair::from_phrase(mnemonic, password)
                    .map_err(|_| crypto_err("invalid mnemonic"))?;
                (KeypairInner::Sr25519(pair), seed.to_vec())
            }
            CRYPTO_ED25519 => {
                let seed = ed25519_seed::from_phrase(mnemonic, password)
                    .map_err(|_| crypto_err("invalid mnemonic"))?;
                (
                    KeypairInner::Ed25519(Zeroizing::new(SigningKey::from(*seed))),
                    seed.to_vec(),
                )
            }
            CRYPTO_HASHED | CRYPTO_HASHED_ED25519 => {
                let (_, seed) = sr25519::Pair::from_phrase(mnemonic, password)
                    .map_err(|_| crypto_err("invalid mnemonic"))?;
                (
                    KeypairInner::Hashed(HashedKeypair::from_seed(&seed, crypto_type)?),
                    seed.to_vec(),
                )
            }
            other => return Err(crypto_err(format!("unknown crypto type {other}"))),
        };
        Ok(Self {
            inner,
            ss58_format: DEFAULT_SS58_FORMAT,
            derivation_source: Some(DerivationSource::from_mnemonic(mnemonic, password)),
            // A phrase with a derivation password cannot re-derive the key on
            // its own, so only a passwordless phrase is kept (and written to
            // keyfiles); the derived seed is always sufficient.
            mnemonic: password
                .is_none()
                .then(|| Zeroizing::new(mnemonic.to_string())),
            seed: Some(Zeroizing::new(seed)),
        })
    }

    /// Derive a keypair from a 32-byte seed.
    pub fn from_seed(seed: &[u8], crypto_type: u8) -> Result<Self, CoreError> {
        let inner = match crypto_type {
            crypto if is_pq_crypto(crypto) => {
                KeypairInner::Mldsa(MldsaKeypair::from_seed(seed, crypto_type)?)
            }
            CRYPTO_SR25519 => KeypairInner::Sr25519(
                sr25519::Pair::from_seed_slice(seed).map_err(|_| crypto_err("invalid seed"))?,
            ),
            CRYPTO_ED25519 => KeypairInner::Ed25519(Zeroizing::new(
                SigningKey::try_from(seed).map_err(|_| crypto_err("invalid seed"))?,
            )),
            CRYPTO_HASHED | CRYPTO_HASHED_ED25519 => {
                KeypairInner::Hashed(HashedKeypair::from_seed(seed, crypto_type)?)
            }
            other => return Err(crypto_err(format!("unknown crypto type {other}"))),
        };
        Ok(Self {
            inner,
            ss58_format: DEFAULT_SS58_FORMAT,
            derivation_source: None,
            mnemonic: None,
            seed: Some(Zeroizing::new(seed.to_vec())),
        })
    }

    fn inner_from_uri(uri: &str, crypto_type: u8) -> Result<KeypairInner, CoreError> {
        if is_hashed_crypto(crypto_type) || is_pq_crypto(crypto_type) {
            return Err(crypto_err("hashed and post-quantum wallets require a mnemonic or a 32-byte master seed; secret URIs are unsupported"));
        }
        // Don't interpolate the URI error: it carries a copy of the whole URI.
        match crypto_type {
            CRYPTO_SR25519 => sr25519::Pair::from_string(uri, None)
                .map(KeypairInner::Sr25519)
                .map_err(|_| crypto_err("invalid secret uri")),
            CRYPTO_ED25519 => ed25519_seed::from_uri(uri)
                .map(|seed| KeypairInner::Ed25519(Zeroizing::new(SigningKey::from(*seed))))
                .map_err(|_| crypto_err("invalid secret uri")),
            other => Err(crypto_err(format!("unknown crypto type {other}"))),
        }
    }

    fn from_derivation_source(
        source: DerivationSource,
        crypto_type: u8,
        ss58_format: u16,
    ) -> Result<Self, CoreError> {
        let secret_uri = source.secret_uri();
        let inner = Self::inner_from_uri(secret_uri.as_str(), crypto_type)?;
        // A URI may carry derivation junctions, so neither the phrase nor a
        // bare seed is retained.
        Ok(Self {
            inner,
            ss58_format,
            derivation_source: Some(source),
            mnemonic: None,
            seed: None,
        })
    }

    /// Derive a keypair from a secret URI (e.g. "//Alice" or "<mnemonic>//hard/soft").
    pub fn from_uri(uri: &str, crypto_type: u8) -> Result<Self, CoreError> {
        Self::from_derivation_source(
            DerivationSource::from_uri(uri),
            crypto_type,
            DEFAULT_SS58_FORMAT,
        )
    }

    /// Derive a child without exposing or reconstructing its secret URI outside Rust.
    pub fn derive(&self, path: &str) -> Result<Self, CoreError> {
        let source = self
            .derivation_source
            .as_ref()
            .ok_or_else(|| crypto_err("derivation requires a mnemonic or secret URI keypair"))?;
        Self::from_derivation_source(source.child(path)?, self.crypto_type(), self.ss58_format)
    }

    /// Derive a keypair from a hex-encoded private key or seed bytes.
    pub fn from_private_key(private_key: &str, crypto_type: u8) -> Result<Self, CoreError> {
        // Don't interpolate the hex error: it echoes offending secret characters.
        let private_key_vec = Zeroizing::new(
            hex::decode(private_key.trim_start_matches("0x"))
                .map_err(|_| crypto_err("invalid private_key hex string"))?,
        );

        if is_hashed_crypto(crypto_type) || is_pq_crypto(crypto_type) {
            return Self::from_seed(&private_key_vec, crypto_type);
        }

        let inner = match crypto_type {
            CRYPTO_SR25519 => KeypairInner::Sr25519(
                sr25519::Pair::from_seed_slice(&private_key_vec)
                    .map_err(|_| crypto_err("invalid sr25519 private key"))?,
            ),
            CRYPTO_ED25519 => {
                let seed = if private_key_vec.len() >= 32 {
                    &private_key_vec[..32]
                } else {
                    return Err(crypto_err("ed25519 private key must be at least 32 bytes"));
                };
                KeypairInner::Ed25519(Zeroizing::new(
                    SigningKey::try_from(seed)
                        .map_err(|_| crypto_err("invalid ed25519 private key"))?,
                ))
            }
            other => return Err(crypto_err(format!("unknown crypto type {other}"))),
        };

        Ok(Self {
            inner,
            ss58_format: DEFAULT_SS58_FORMAT,
            derivation_source: None,
            mnemonic: None,
            seed: None,
        })
    }

    /// Generate a fresh mnemonic with ``n_words`` (12/15/18/21/24).
    pub fn generate_mnemonic(n_words: usize) -> Result<String, CoreError> {
        use bip39::{Language, Mnemonic};

        if !matches!(n_words, 12 | 15 | 18 | 21 | 24) {
            return Err(crypto_err(format!(
                "unsupported mnemonic length {n_words}; expected 12, 15, 18, 21, or 24"
            )));
        }

        Mnemonic::generate_in(Language::English, n_words)
            .map(|mnemonic| mnemonic.to_string())
            .map_err(|error| crypto_err(format!("failed to generate mnemonic: {error}")))
    }

    /// Import a keypair from a PolkadotJS encrypted JSON keystore (v3).
    #[cfg(feature = "host")]
    pub fn from_encrypted_json(json_data: &str, passphrase: &str) -> Result<Self, CoreError> {
        encrypted_json::create_from_encrypted_json(json_data, passphrase)
    }

    pub fn crypto_type(&self) -> u8 {
        match &self.inner {
            KeypairInner::Ed25519(_) => CRYPTO_ED25519,
            KeypairInner::Sr25519(_) => CRYPTO_SR25519,
            KeypairInner::Hashed(key) => key.crypto_type(),
            KeypairInner::Mldsa(key) => match key.descriptor.algorithm {
                4 => CRYPTO_MLDSA65,
                5 => CRYPTO_MLDSA65_FIXED,
                6 => CRYPTO_FALCON512_HASHED,
                7 => CRYPTO_FALCON512,
                8 => CRYPTO_FALCON1024_HASHED,
                9 => CRYPTO_FALCON1024,
                _ => unreachable!("validated post-quantum profile"),
            },
            KeypairInner::PublicOnly { crypto_type, .. } => *crypto_type,
        }
    }

    /// Stable account identity. For hashed wallets, obtain the active signer
    /// separately with `hashed_public_key`, only when constructing its proof.
    pub fn public_key_bytes(&self) -> [u8; 32] {
        match &self.inner {
            KeypairInner::Ed25519(secret) => ed25519_public(secret),
            KeypairInner::Sr25519(pair) => pair.public().0,
            KeypairInner::Hashed(pair) => pair.account_id(),
            KeypairInner::Mldsa(pair) => pair.account_id(),
            KeypairInner::PublicOnly { public_key, .. } => *public_key,
        }
    }

    pub fn ss58_address(&self) -> String {
        ss58_from_public(self.public_key_bytes(), self.ss58_format)
    }

    pub fn ss58_format(&self) -> u16 {
        self.ss58_format
    }

    pub fn has_private_key(&self) -> bool {
        self.inner.has_private_key()
    }

    pub fn private_key_bytes(&self) -> Option<Vec<u8>> {
        self.inner.private_key_bytes()
    }

    /// The BIP39 phrase this keypair was derived from, when retained.
    pub fn mnemonic(&self) -> Option<&str> {
        self.mnemonic.as_deref().map(String::as_str)
    }

    /// The raw seed this keypair was derived from, when retained.
    pub fn seed_bytes(&self) -> Option<&[u8]> {
        self.seed.as_deref().map(Vec::as_slice)
    }

    #[cfg(feature = "host")]
    pub(crate) fn from_inner(inner: KeypairInner, ss58_format: u16) -> Self {
        Self {
            inner,
            ss58_format,
            derivation_source: None,
            mnemonic: None,
            seed: None,
        }
    }

    /// Sign a message; returns the raw 64-byte signature.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CoreError> {
        match &self.inner {
            KeypairInner::Ed25519(secret) => Ok(secret.sign(message).to_bytes().to_vec()),
            KeypairInner::Sr25519(pair) => Ok(as_bytes(&pair.sign(message))),
            KeypairInner::Hashed(_) => self.sign_hashed_message(message),
            KeypairInner::Mldsa(_) => Err(crypto_err(
                "post-quantum arbitrary message signing is not supported",
            )),
            KeypairInner::PublicOnly { .. } => {
                Err(crypto_err("no private key set to create signatures"))
            }
        }
    }

    /// Verify a signature. Matches btwallet's ``<Bytes>`` wrapping fallback.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> Result<bool, CoreError> {
        let public_key = self.public_key_bytes();
        let crypto_type = self.crypto_type();
        if verify_with_crypto(crypto_type, &public_key, message, signature)? {
            return Ok(true);
        }
        let wrapped = [b"<Bytes>", message, b"</Bytes>"].concat();
        verify_with_crypto(crypto_type, &public_key, &wrapped, signature)
    }

    /// Encrypt a message to this keypair's ed25519 public key (sealed box).
    #[cfg(feature = "host")]
    pub fn encrypt(&self, message: &[u8]) -> Result<Vec<u8>, CoreError> {
        if self.crypto_type() != CRYPTO_ED25519 {
            return Err(crypto_err(
                "encrypt/decrypt is only supported for ed25519 keypairs",
            ));
        }
        ensure_sodium()?;
        let x25519_pk = ed25519_to_x25519_pk(&self.public_key_bytes())?;
        Ok(sealedbox::seal(message, &x25519_pk))
    }

    /// Decrypt a sealed-box ciphertext with this ed25519 keypair's private key.
    #[cfg(feature = "host")]
    pub fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CoreError> {
        if self.crypto_type() != CRYPTO_ED25519 {
            return Err(crypto_err(
                "encrypt/decrypt is only supported for ed25519 keypairs",
            ));
        }
        let KeypairInner::Ed25519(secret) = &self.inner else {
            return Err(crypto_err(
                "decryption requires a keypair with a private key",
            ));
        };
        ensure_sodium()?;
        let (x25519_pk, x25519_sk) = ed25519_x25519_from_secret(secret)?;
        sealedbox::open(ciphertext, &x25519_pk, &x25519_sk)
            .map_err(|_| crypto_err("decryption failed: invalid ciphertext or wrong key"))
    }

    /// Encrypt a message for a recipient SS58 address (ed25519 sealed box).
    #[cfg(feature = "host")]
    pub fn encrypt_for(
        ss58_address: &str,
        message: &[u8],
        crypto_type: u8,
    ) -> Result<Vec<u8>, CoreError> {
        let recipient = Self::new(Some(ss58_address), None, crypto_type, DEFAULT_SS58_FORMAT)?;
        recipient.encrypt(message)
    }
}

/// Verify exactly the supplied message bytes against an SS58 address.
///
/// Uses the same per-scheme verifier as [`verify`] (pinned Substrate
/// sr25519/ed25519 and the hashed-account message envelopes), without its
/// legacy `<Bytes>` wrapper retry. Invalid SS58 addresses, unsupported crypto
/// types and incorrect sr25519/ed25519 signature lengths return errors; other
/// signatures that do not verify return `Ok(false)`.
pub fn verify_strict(
    message: &[u8],
    signature: &[u8],
    ss58_address: &str,
    crypto_type: u8,
) -> Result<bool, CoreError> {
    let public_key = public_key_from_ss58(ss58_address)?;
    verify_with_crypto(crypto_type, &public_key, message, signature)
}

/// Verify a signature against an SS58 address without holding the secret key.
pub fn verify(
    message: &[u8],
    signature: &[u8],
    ss58_address: &str,
    crypto_type: u8,
) -> Result<bool, CoreError> {
    let public_key = public_key_from_ss58(ss58_address)?;
    if verify_with_crypto(crypto_type, &public_key, message, signature)? {
        return Ok(true);
    }
    let wrapped = [b"<Bytes>", message, b"</Bytes>"].concat();
    verify_with_crypto(crypto_type, &public_key, &wrapped, signature)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use sp_core::crypto::{AccountId32, Ss58AddressFormat, Ss58Codec, DEV_PHRASE};

    use super::*;

    #[test]
    fn external_ecdsa_verifies_recovered_account_identity() {
        let pair = sp_core::ecdsa::Pair::from_seed(&[23; 32]);
        let account = account_id_from_ecdsa_public(pair.public().as_ref()).unwrap();
        let address = ss58_from_public(account, 42);
        let message = b"external transaction payload";
        let signature = pair.sign(message);
        assert!(verify(message, signature.as_ref(), &address, CRYPTO_ECDSA).unwrap());
        assert!(!verify(
            b"different payload",
            signature.as_ref(),
            &address,
            CRYPTO_ECDSA
        )
        .unwrap());
        let other = ss58_from_public([0; 32], 42);
        assert!(!verify(message, signature.as_ref(), &other, CRYPTO_ECDSA).unwrap());
        assert!(verify(message, &[0; 64], &address, CRYPTO_ECDSA).is_err());
    }

    #[test]
    fn ss58_rendering_matches_sp_core() {
        let mut state = 0x243f_6a88_85a3_08d3u64;
        for format in [0u16, 2, 42, 63, 64, 255, 4096, 16383] {
            for i in 0..50u32 {
                let mut key = [0u8; 32];
                key[..4].copy_from_slice(&i.to_le_bytes());
                for b in &mut key[4..] {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    *b = (state >> 33) as u8;
                }
                assert_eq!(
                    ss58_from_public(key, format),
                    AccountId32::from(key)
                        .to_ss58check_with_version(Ss58AddressFormat::custom(format)),
                    "diverged for format {format}"
                );
            }
        }
    }

    #[test]
    fn ss58_decoding_matches_sp_core_allowed_and_reserved_formats() {
        let mut key = [0u8; 32];
        key[..4].copy_from_slice(&42u32.to_le_bytes());
        for format in [0u16, 2, 42, 45, 46, 47, 48, 63, 64, 255, 4096, 16383] {
            let address = ss58_from_public(key, format);
            let ours = public_key_from_ss58(&address);
            let sp_core = AccountId32::from_ss58check_with_version(&address).map(|(account, _)| {
                let bytes: &[u8] = account.as_ref();
                <[u8; 32]>::try_from(bytes).unwrap()
            });
            assert_eq!(
                ours.is_ok(),
                sp_core.is_ok(),
                "decode acceptance diverged for format {format}",
            );
            if let Ok(expected) = sp_core {
                assert_eq!(
                    ours.unwrap(),
                    expected,
                    "decoded key diverged for format {format}"
                );
            }
        }
    }

    #[test]
    fn alice_uri_matches_known_address() {
        let kp = Keypair::from_uri("//Alice", CRYPTO_SR25519).unwrap();
        assert_eq!(
            kp.ss58_address(),
            "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
        );
    }

    #[test]
    fn malformed_uri_error_omits_phrase_and_password() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let password = "disposable-password";
        let uri = format!("{phrase}///{password}\n");
        for crypto_type in [CRYPTO_SR25519, CRYPTO_ED25519] {
            let Err(error) = Keypair::from_uri(&uri, crypto_type) else {
                panic!("malformed uri accepted for crypto type {crypto_type}");
            };
            assert!(matches!(error, CoreError::Crypto(_)));
            for rendered in [error.to_string(), format!("{error:?}")] {
                assert!(!rendered.contains("abandon"), "{rendered}");
                assert!(!rendered.contains(password), "{rendered}");
            }
        }
    }

    #[test]
    fn password_protected_mnemonic_derives_inside_keypair() {
        let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let password = "protected-derivation-password";
        let parent = Keypair::from_mnemonic(mnemonic, CRYPTO_SR25519, Some(password)).unwrap();
        let child = parent.derive("//child").unwrap();
        let expected =
            Keypair::from_uri(&format!("{mnemonic}//child///{password}"), CRYPTO_SR25519).unwrap();
        assert_eq!(child.public_key_bytes(), expected.public_key_bytes());

        let grandchild = child.derive("//grandchild").unwrap();
        let expected = Keypair::from_uri(
            &format!("{mnemonic}//child//grandchild///{password}"),
            CRYPTO_SR25519,
        )
        .unwrap();
        assert_eq!(grandchild.public_key_bytes(), expected.public_key_bytes());
        assert!(parent.derive("///replacement-password").is_err());
    }

    #[test]
    fn public_only_from_ss58_matches_full_key() {
        let full = Keypair::from_uri("//Alice", CRYPTO_SR25519).unwrap();
        let public = Keypair::new(Some(&full.ss58_address()), None, CRYPTO_SR25519, 42).unwrap();
        assert_eq!(public.ss58_address(), full.ss58_address());
        assert_eq!(public.public_key_bytes(), full.public_key_bytes());
    }

    #[test]
    fn public_key_from_ss58_rejects_pathological_length_before_decode() {
        let long_address = "1".repeat(MAX_SS58_ACCOUNT_ADDRESS_LEN + 1);
        let error = public_key_from_ss58(&long_address).expect_err("long ss58 must reject");
        assert!(
            error.to_string().contains("invalid ss58 address length"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn public_key_from_ss58_preserves_legacy_error_for_local_wallet_names() {
        let error = public_key_from_ss58("hotkey1").expect_err("wallet names are not addresses");
        assert!(
            matches!(error, CoreError::Crypto(ref message) if message == "invalid ss58 address: Length is bad"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn sr25519_verify_roundtrip() {
        let kp = Keypair::from_uri("//Alice", CRYPTO_SR25519).unwrap();
        let message = b"hello";
        let sig = kp.sign(message).unwrap();
        assert!(kp.verify(message, &sig).unwrap());
    }

    #[test]
    fn ecdsa_ss58_matches_sp_core() {
        use sp_core::ecdsa;

        // sp-runtime's `MultiSigner::Ecdsa(pk).into_account()` is
        // `blake2_256(pk.as_ref())` over the 33-byte compressed key.
        let pair = ecdsa::Pair::from_string("//Alice", None).unwrap();
        let public = pair.public();
        let compressed: &[u8] = public.as_ref();
        assert_eq!(compressed.len(), ECDSA_PUBLIC_KEY_LEN);
        let expected = AccountId32::from(sp_core::hashing::blake2_256(compressed));
        let account = account_id_from_ecdsa_public(compressed).unwrap();
        assert_eq!(account, <[u8; 32]>::from(expected.clone()));
        for format in [0u16, 42, 4096] {
            assert_eq!(
                ss58_from_ecdsa_public(compressed, format).unwrap(),
                expected.to_ss58check_with_version(Ss58AddressFormat::custom(format))
            );
        }
    }

    #[test]
    fn ecdsa_ss58_rejects_non_compressed_keys() {
        assert!(account_id_from_ecdsa_public(&[0x02; 32]).is_err());
        assert!(account_id_from_ecdsa_public(&[0x04; 33]).is_err());
        assert!(account_id_from_ecdsa_public(&[0x04; 65]).is_err());
    }

    #[test]
    fn sr25519_verify_bytes_wrapping() {
        let kp = Keypair::from_uri("//Alice", CRYPTO_SR25519).unwrap();
        let sig = kp.sign(b"<Bytes>hello</Bytes>").unwrap();
        assert!(kp.verify(b"hello", &sig).unwrap());
    }

    #[test]
    fn ed25519_secret_uris_match_sp_core() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let hex = "0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
        for uri in [
            "//Alice",
            "//Bob//0//1",
            "//Alice///test-password",
            phrase,
            &format!("{phrase}///test-password"),
            &format!("{phrase}//hard//42///test-password"),
            hex,
            &format!("{hex}//Alice"),
            &format!("0x{hex}//01///ignored"),
            "//a-junction-long-enough-for-sp-core-to-hash///",
        ] {
            let expected = ed25519::Pair::from_string(uri, None).unwrap();
            let key = Keypair::from_uri(uri, CRYPTO_ED25519).unwrap();
            assert_eq!(key.private_key_bytes().unwrap(), expected.to_raw_vec());
            assert_eq!(key.public_key_bytes(), expected.public().0);
            assert_eq!(key.sign(b"uri").unwrap(), expected.sign(b"uri").0);
            assert!(key.mnemonic().is_none());
            assert!(key.seed_bytes().is_none());
        }
        for uri in [
            "//Alice/soft",
            "0x01",
            &format!("{hex}00"),
            "0xzz",
            "bad phrase",
            "//",
        ] {
            assert!(ed25519::Pair::from_string(uri, None).is_err());
            assert!(matches!(
                Keypair::from_uri(uri, CRYPTO_ED25519),
                Err(CoreError::Crypto(_))
            ));
        }
    }

    #[test]
    fn ed25519_mnemonic_password_matches_sp_core() {
        let password = Some("test-password");
        let (expected, seed) = ed25519::Pair::from_phrase(DEV_PHRASE, password).unwrap();
        let key = Keypair::from_mnemonic(DEV_PHRASE, CRYPTO_ED25519, password).unwrap();
        assert_eq!(key.public_key_bytes(), expected.public().0);
        assert_eq!(key.seed_bytes(), Some(seed.as_slice()));
        assert!(key.mnemonic().is_none());
    }

    #[test]
    fn ed25519_secret_has_a_wiping_owner_and_matches_sp_core() {
        let seed = [7u8; 32];
        let message = b"hello";
        for (key, pair) in [
            (
                Keypair::from_uri("//Alice", CRYPTO_ED25519).unwrap(),
                ed25519::Pair::from_string("//Alice", None).unwrap(),
            ),
            (
                Keypair::from_mnemonic(DEV_PHRASE, CRYPTO_ED25519, None).unwrap(),
                ed25519::Pair::from_phrase(DEV_PHRASE, None).unwrap().0,
            ),
            (
                Keypair::from_seed(&seed, CRYPTO_ED25519).unwrap(),
                ed25519::Pair::from_seed(&seed),
            ),
            (
                Keypair::from_private_key(&hex::encode(seed), CRYPTO_ED25519).unwrap(),
                ed25519::Pair::from_seed(&seed),
            ),
        ] {
            // Fails to compile if the variant holds a non-wiping pair again.
            let KeypairInner::Ed25519(secret) = &key.inner else {
                panic!("expected an ed25519 keypair");
            };
            let _: &Zeroizing<SigningKey> = secret;
            assert_eq!(key.public_key_bytes(), pair.public().0);
            assert_eq!(key.private_key_bytes().unwrap(), pair.to_raw_vec());
            assert_eq!(key.sign(message).unwrap(), pair.sign(message).0.to_vec());
            #[cfg(feature = "host")]
            assert_eq!(
                key.decrypt(&key.encrypt(message).unwrap()).unwrap(),
                message
            );
        }
        assert!(Keypair::from_seed(&[7; 31], CRYPTO_ED25519).is_err());
    }
}
