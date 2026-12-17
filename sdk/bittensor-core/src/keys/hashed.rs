//! Mnemonic-recoverable rotating keys. This module has no mutable signing
//! counter: the chain selects a generation and a wallet derives it independently.

use codec::{Decode, Encode};
use ed25519_zebra::SigningKey;
use hkdf::Hkdf;
use sha2::Sha256;
use sp_core::{crypto::Pair as _, ed25519, sr25519};
use subtensor_hashed::{account_id, key_commitment, Descriptor, Proof, Scheme, SignerAddress};
use zeroize::Zeroizing;

use super::{
    crypto_err, ed25519_public, Keypair, KeypairInner, CRYPTO_HASHED, CRYPTO_HASHED_ED25519,
};
use crate::error::CoreError;

const VERSION: u8 = 1;
const DERIVATION_SALT: &[u8] = b"bittensor/hashed/v1/derive";
pub const KEY_ALG_HASHED_V1_SR25519: u8 = 3;
pub const KEY_ALG_HASHED_V1_ED25519: u8 = 4;
const HASHED_V1_MIGRATION_DOMAIN: &[u8] = b"bittensor/hashed/v1/migration";
const HASHED_V1_MIGRATION_SURI_DOMAIN: &[u8] = b"bittensor/hashed/v1/migration/suri";

/// Protocol key-algorithm byte for `pallet-hashed-accounts` V1 rotating wallets.
pub fn hashed_v1_alg_byte(crypto_type: u8) -> Result<u8, CoreError> {
    match crypto_type {
        CRYPTO_HASHED => Ok(KEY_ALG_HASHED_V1_SR25519),
        CRYPTO_HASHED_ED25519 => Ok(KEY_ALG_HASHED_V1_ED25519),
        _ => Err(crypto_err(
            "rotating migration target must be hashed-sr25519 or hashed-ed25519",
        )),
    }
}

/// Derive a deterministic 32-byte V1 rotating master seed from a Substrate mini-secret.
pub fn derive_hashed_v1_migration_seed(mini_secret: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    use blake2::{digest::consts::U32, Blake2b, Digest};
    let mut hasher = Blake2b::<U32>::new();
    Digest::update(&mut hasher, mini_secret);
    Digest::update(&mut hasher, HASHED_V1_MIGRATION_DOMAIN);
    Zeroizing::new(hasher.finalize().into())
}

/// Scope fresh in-place migrations to the authorized source account, chain and
/// destination scheme. Existing V1 keyfiles retain their original master.
pub fn scope_hashed_v1_migration_seed(
    source_seed: &[u8; 32],
    account: &[u8; 32],
    genesis: &[u8; 32],
    algorithm: u8,
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    use blake2::{
        digest::{consts::U32, KeyInit, Mac},
        Blake2bMac,
    };
    let mut mac = <Blake2bMac<U32> as KeyInit>::new_from_slice(source_seed)
        .map_err(|_| CoreError::Crypto("invalid BLAKE2b migration key length".into()))?;
    mac.update(b"bittensor/hashed/v1/migration/scoped/v1");
    mac.update(genesis);
    mac.update(account);
    mac.update(&[algorithm]);
    Ok(Zeroizing::new(mac.finalize().into_bytes().into()))
}

/// Derive a deterministic 32-byte V1 rotating master seed from a Substrate mnemonic,
/// optional password (`///...`), SURI path (`""`, `"//hard"`, `"/soft"`), and classical scheme.
/// Equivalent SURI spellings (such as `//1` and `//01`) normalize to the same canonical
/// junctions and derive the exact same rotating seed.
pub fn derive_substrate_suri_hashed_v1_seed(
    mnemonic: &str,
    password: Option<&str>,
    suri_path: &str,
    classical_scheme: u8,
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    use blake2::{digest::consts::U32, Blake2b, Digest};
    let mini = super::mini_secret_from_mnemonic(mnemonic, password)?;
    if suri_path.is_empty() {
        return Ok(derive_hashed_v1_migration_seed(&mini));
    }
    let junctions = super::pq_migration::canonical_suri_junctions(suri_path)?;
    let _ = super::derive_substrate_suri_address(mnemonic, password, suri_path, classical_scheme)?;
    let mut hasher = Blake2b::<U32>::new();
    Digest::update(&mut hasher, HASHED_V1_MIGRATION_SURI_DOMAIN);
    Digest::update(&mut hasher, [classical_scheme]);
    Digest::update(&mut hasher, mini.as_slice());
    Digest::update(&mut hasher, (junctions.len() as u32).to_le_bytes());
    for (hard, chain_code) in &junctions {
        Digest::update(&mut hasher, [*hard]);
        Digest::update(&mut hasher, chain_code);
    }
    Ok(Zeroizing::new(hasher.finalize().into()))
}

/// Verify a device's complete signing result against independently trusted
/// authority. The proof itself never chooses the account, scheme or current
/// commitment. `payload` must be the full call, extra and implicit bytes, not
/// the ordinary Substrate payload hash used above 256 bytes.
pub fn verify_hashed_authorization(
    encoded: &[u8],
    payload: &[u8],
    descriptor: &[u8],
    generation: u64,
    expected_commitment: &[u8; 32],
) -> Result<bool, CoreError> {
    verify_hashed_authorization_for_account(
        encoded,
        payload,
        descriptor,
        generation,
        expected_commitment,
        None,
    )
}

/// Verify a device's complete signing result against independently trusted
/// authority, optionally targeting an explicit permanent `account` (required for
/// wallets migrated in place onto an existing AccountId32 rather than
/// `account_id(&descriptor)`).
pub fn verify_hashed_authorization_for_account(
    encoded: &[u8],
    payload: &[u8],
    descriptor: &[u8],
    generation: u64,
    expected_commitment: &[u8; 32],
    account: Option<[u8; 32]>,
) -> Result<bool, CoreError> {
    let mut input = descriptor;
    let descriptor = Descriptor::decode(&mut input)
        .map_err(|_| crypto_err("invalid hashed account descriptor"))?;
    if !input.is_empty() || !descriptor.is_supported() {
        return Err(crypto_err("invalid hashed account descriptor"));
    }
    // Fixed-size SDK proof: generation, current key, next commitment, signature.
    if encoded.len() != 8 + 32 + 32 + 64 || generation == u64::MAX {
        return Ok(false);
    }
    let proof = Proof::decode(&mut &encoded[..])
        .map_err(|_| crypto_err("invalid hashed authorization proof"))?;
    if proof.generation != generation
        || key_commitment(descriptor.scheme, &proof.public_key) != *expected_commitment
        || proof.next_commitment == [0; 32]
        || proof.next_commitment == *expected_commitment
    {
        return Ok(false);
    }
    let address = SignerAddress {
        account: account.unwrap_or_else(|| account_id(&descriptor)),
        version: descriptor.version,
        scheme: descriptor.scheme,
        generation,
        public_key: proof.public_key,
        next_commitment: proof.next_commitment,
    };
    let message = address.signing_hash(payload);
    Ok(match descriptor.scheme {
        Scheme::Sr25519 => sr25519::Pair::verify(
            &sr25519::Signature::from_raw(proof.signature),
            message,
            &sr25519::Public::from_raw(proof.public_key),
        ),
        Scheme::Ed25519 => ed25519::Pair::verify(
            &ed25519::Signature::from_raw(proof.signature),
            message,
            &ed25519::Public::from_raw(proof.public_key),
        ),
    })
}

/// Public metadata is sufficient to preserve an address in a watch-only wallet.
/// Signing additionally requires the original, independent master seed.
/// When migrated in place from an existing permanent account, `account_override`
/// preserves that permanent `AccountId32` instead of `account_id(&descriptor)`.
#[derive(Clone)]
pub struct HashedKeypair {
    descriptor: Descriptor,
    master_seed: Option<Zeroizing<[u8; 32]>>,
    generation: u64,
    account_override: Option<[u8; 32]>,
}

impl HashedKeypair {
    pub(super) fn from_seed(seed: &[u8], crypto_type: u8) -> Result<Self, CoreError> {
        if seed.len() != 32 {
            return Err(crypto_err("hashed master seed must be exactly 32 bytes"));
        }
        // Copy straight into the wiping owner; an intermediate array would
        // leave an unwiped copy of the master seed on the stack.
        let mut master_seed = Zeroizing::new([0u8; 32]);
        master_seed.copy_from_slice(seed);
        let scheme = match crypto_type {
            CRYPTO_HASHED => Scheme::Sr25519,
            CRYPTO_HASHED_ED25519 => Scheme::Ed25519,
            _ => return Err(crypto_err("unsupported hashed signing scheme")),
        };
        let version = VERSION;
        let initial_commitment = match scheme {
            Scheme::Sr25519 => key_commitment(scheme, &Self::derive(&master_seed, 0)?.public().0),
            Scheme::Ed25519 => {
                key_commitment(scheme, &ed25519_public(&Self::derive_ed(&master_seed, 0)?))
            }
        };
        Ok(Self {
            descriptor: Descriptor {
                version,
                scheme,
                initial_commitment,
            },
            master_seed: Some(master_seed),
            generation: 0,
            account_override: None,
        })
    }

    fn derive(master: &[u8; 32], generation: u64) -> Result<sr25519::Pair, CoreError> {
        // HKDF uses the secret master independently for every generation. In
        // particular, the next seed is never derived from the current signer.
        let kdf = Hkdf::<Sha256>::new(Some(DERIVATION_SALT), master);
        let info = (VERSION, Scheme::Sr25519, generation).encode();
        let mut seed = Zeroizing::new([0u8; 32]);
        kdf.expand(&info, seed.as_mut())
            .map_err(|_| crypto_err("hashed signing-key derivation failed"))?;
        Ok(sr25519::Pair::from_seed(&seed))
    }

    /// The derived signing key is held only by `Zeroizing`, which erases its
    /// seed, expanded scalar and nonce prefix when dropped. A
    /// `sp_core::ed25519::Pair` owns the same Zebra key without a wiping
    /// destructor, so it is not used to hold a hashed-account secret.
    fn derive_ed(master: &[u8; 32], generation: u64) -> Result<Zeroizing<SigningKey>, CoreError> {
        let kdf = Hkdf::<Sha256>::new(Some(DERIVATION_SALT), master);
        let mut seed = Zeroizing::new([0u8; 32]);
        kdf.expand(
            &(VERSION, Scheme::Ed25519, generation).encode(),
            seed.as_mut(),
        )
        .map_err(|_| crypto_err("Ed25519 signing-key derivation failed"))?;
        // Same key as `ed25519::Pair::from_seed`, which also builds a Zebra
        // `SigningKey` from the 32-byte seed.
        let secret = SigningKey::try_from(&seed[..])
            .map_err(|_| crypto_err("Ed25519 signing-key derivation failed"))?;
        Ok(Zeroizing::new(secret))
    }

    fn ed_at(&self, generation: u64) -> Result<Zeroizing<SigningKey>, CoreError> {
        let master = self
            .master_seed()
            .ok_or_else(|| crypto_err("signing requires a private wallet"))?;
        Self::derive_ed(master, generation)
    }

    pub(super) fn crypto_type(&self) -> u8 {
        match self.descriptor.scheme {
            Scheme::Sr25519 => CRYPTO_HASHED,

            Scheme::Ed25519 => CRYPTO_HASHED_ED25519,
        }
    }

    pub(super) fn master_seed(&self) -> Option<&[u8; 32]> {
        self.master_seed.as_deref()
    }

    pub(super) fn account_id(&self) -> [u8; 32] {
        self.account_override
            .unwrap_or_else(|| account_id(&self.descriptor))
    }

    pub(super) fn migrated_account_id(&self) -> Option<[u8; 32]> {
        self.account_override
    }

    fn pair_at(&self, generation: u64) -> Result<sr25519::Pair, CoreError> {
        let master = self.master_seed().ok_or_else(|| {
            crypto_err("hashed signing-key derivation requires the mnemonic or master seed")
        })?;
        Self::derive(master, generation)
    }
}

impl Keypair {
    fn hashed(&self) -> Result<&HashedKeypair, CoreError> {
        match &self.inner {
            KeypairInner::Hashed(hashed) => Ok(hashed),
            _ => Err(crypto_err("operation requires a hashed key descriptor")),
        }
    }

    /// Restore public account metadata without retaining any signing material.
    pub fn from_hashed_descriptor(encoded: &[u8], ss58_format: u16) -> Result<Self, CoreError> {
        if encoded.first() == Some(&subtensor_hashed::mldsa::VERSION) {
            return Self::from_mldsa_descriptor(encoded, ss58_format);
        }
        let mut input = encoded;
        let descriptor = Descriptor::decode(&mut input)
            .map_err(|_| crypto_err("invalid or unsupported hashed account descriptor"))?;
        if !input.is_empty() || !descriptor.is_supported() {
            return Err(crypto_err(
                "invalid or unsupported hashed account descriptor",
            ));
        }
        Ok(Self {
            derivation_source: None,
            inner: KeypairInner::Hashed(HashedKeypair {
                descriptor,
                master_seed: None,
                generation: 0,
                account_override: None,
            }),
            ss58_format,
            mnemonic: None,
            seed: None,
        })
    }

    /// Restore public metadata for a V1 rotating wallet bound in place on an
    /// existing permanent `AccountId32` (different from `account_id(&descriptor)`).
    pub fn from_hashed_descriptor_for_account(
        encoded: &[u8],
        account: [u8; 32],
        ss58_format: u16,
    ) -> Result<Self, CoreError> {
        if account == [0u8; 32] {
            return Err(crypto_err("migrated account ID must not be all zeros"));
        }
        if encoded.first() == Some(&subtensor_hashed::mldsa::VERSION) {
            return Err(crypto_err(
                "in-place migration account binding is only supported for V1 rotating descriptors",
            ));
        }
        Self::from_hashed_descriptor(encoded, ss58_format)?.with_migrated_account(account)
    }

    /// Bind this V1 rotating keypair in place to an existing permanent `AccountId32`.
    pub fn with_migrated_account(&self, account: [u8; 32]) -> Result<Self, CoreError> {
        if account == [0u8; 32] {
            return Err(crypto_err("migrated account ID must not be all zeros"));
        }
        let hashed = self.hashed()?;
        Ok(Self {
            inner: KeypairInner::Hashed(HashedKeypair {
                descriptor: hashed.descriptor,
                master_seed: hashed.master_seed.clone(),
                generation: hashed.generation,
                account_override: Some(account),
            }),
            ss58_format: self.ss58_format,
            derivation_source: self.derivation_source.clone(),
            mnemonic: self.mnemonic.clone(),
            seed: self.seed.clone(),
        })
    }

    /// Permanent migrated `AccountId32` when this V1 rotating wallet was bound in place.
    pub fn migrated_account_id(&self) -> Option<[u8; 32]> {
        match &self.inner {
            KeypairInner::Hashed(hashed) => hashed.migrated_account_id(),
            _ => None,
        }
    }

    /// Construct a V1 rotating wallet from a 32-byte master seed bound in place to `account`.
    pub fn from_migrated_seed(
        master_seed: &[u8; 32],
        account: [u8; 32],
        crypto_type: u8,
        ss58_format: u16,
    ) -> Result<Self, CoreError> {
        if !matches!(crypto_type, CRYPTO_HASHED | CRYPTO_HASHED_ED25519) {
            return Err(crypto_err(
                "migrated rotating wallet requires hashed-sr25519 or hashed-ed25519 cryptoType",
            ));
        }
        let mut kp = Self::from_seed(master_seed, crypto_type)?;
        kp.ss58_format = ss58_format;
        kp.with_migrated_account(account)
    }

    /// Clone public metadata only, including the hashed genesis descriptor and any
    /// in-place migrated account ID override.
    pub fn public_only(&self) -> Result<Self, CoreError> {
        if matches!(&self.inner, KeypairInner::Mldsa(_)) {
            return self.mldsa_public_only();
        }
        if let KeypairInner::Hashed(hashed) = &self.inner {
            let mut public =
                Self::from_hashed_descriptor(&hashed.descriptor.encode(), self.ss58_format)?;
            if let KeypairInner::Hashed(copy) = &mut public.inner {
                copy.generation = hashed.generation;
                copy.account_override = hashed.account_override;
            }
            return Ok(public);
        }
        Self::new(
            None,
            Some(&self.public_key_bytes()),
            self.crypto_type(),
            self.ss58_format,
        )
    }

    /// A new view of the same stable account at the generation read from chain.
    /// Neither this operation nor signing mutates any persisted wallet state.
    pub fn at_generation(&self, generation: u64) -> Result<Self, CoreError> {
        if super::is_pq_crypto(self.crypto_type()) {
            return self.mldsa_at_generation(generation);
        }
        let hashed = self.hashed()?;
        if hashed.master_seed.is_none() {
            return Err(crypto_err(
                "hashed generation selection requires a private wallet",
            ));
        }
        Ok(Self {
            inner: KeypairInner::Hashed(HashedKeypair {
                descriptor: hashed.descriptor,
                master_seed: hashed.master_seed.clone(),
                generation,
                account_override: hashed.account_override,
            }),
            ss58_format: self.ss58_format,
            derivation_source: self.derivation_source.clone(),
            mnemonic: self.mnemonic.clone(),
            seed: self.seed.clone(),
        })
    }

    pub fn hashed_descriptor(&self) -> Result<Vec<u8>, CoreError> {
        Ok(self.hashed()?.descriptor.encode())
    }

    pub fn hashed_generation(&self) -> Result<u64, CoreError> {
        Ok(self.hashed()?.generation)
    }

    pub fn hashed_public_key(&self) -> Result<[u8; 32], CoreError> {
        let hashed = self.hashed()?;
        if hashed.descriptor.scheme == Scheme::Ed25519 {
            return Ok(ed25519_public(&hashed.ed_at(hashed.generation)?));
        }
        Ok(hashed.pair_at(hashed.generation)?.public().0)
    }

    pub fn hashed_commitment(&self, generation: u64) -> Result<[u8; 32], CoreError> {
        let hashed = self.hashed()?;
        if generation == 0 {
            return Ok(hashed.descriptor.initial_commitment);
        }
        Ok(match hashed.descriptor.scheme {
            Scheme::Sr25519 => {
                key_commitment(Scheme::Sr25519, &hashed.pair_at(generation)?.public().0)
            }
            Scheme::Ed25519 => {
                key_commitment(Scheme::Ed25519, &ed25519_public(&hashed.ed_at(generation)?))
            }
        })
    }

    pub fn hashed_current_commitment(&self) -> Result<[u8; 32], CoreError> {
        self.hashed_commitment(self.hashed_generation()?)
    }

    pub fn hashed_next_commitment(&self) -> Result<[u8; 32], CoreError> {
        let next = self
            .hashed_generation()?
            .checked_add(1)
            .ok_or_else(|| crypto_err("hashed signing generation exhausted"))?;
        self.hashed_commitment(next)
    }

    /// Sign a direct call's complete, unshortened Substrate payload. Bind the
    /// versioned raw signer address (account, scheme, generation, current key
    /// and next commitment) under the transaction domain before signing.
    pub fn sign_hashed(&self, payload: &[u8]) -> Result<Vec<u8>, CoreError> {
        let hashed = self.hashed()?;
        let address = SignerAddress {
            version: VERSION,
            scheme: hashed.descriptor.scheme,
            account: self.public_key_bytes(),
            generation: hashed.generation,
            public_key: self.hashed_public_key()?,
            next_commitment: self.hashed_next_commitment()?,
        };
        let payload = address.signing_hash(payload);
        let signature = match hashed.descriptor.scheme {
            Scheme::Sr25519 => hashed.pair_at(hashed.generation)?.sign(&payload).0,
            Scheme::Ed25519 => hashed.ed_at(hashed.generation)?.sign(&payload).to_bytes(),
        };
        Ok(Proof {
            generation: hashed.generation,
            public_key: self.hashed_public_key()?,
            next_commitment: self.hashed_next_commitment()?,
            signature,
        }
        .encode())
    }

    pub fn hashed_signing_public_key(&self) -> Result<Vec<u8>, CoreError> {
        let hashed = self.hashed()?;
        Ok(match hashed.descriptor.scheme {
            Scheme::Sr25519 => hashed.pair_at(hashed.generation)?.public().0.to_vec(),
            Scheme::Ed25519 => ed25519_public(&hashed.ed_at(hashed.generation)?).to_vec(),
        })
    }

    /// Sign with the original identity key, never the current rotating sr25519
    /// spending key. For sr25519, the caller must select a generation obtained
    /// from finalized chain state and must have retired generation zero first.
    pub(super) fn sign_hashed_message(&self, message: &[u8]) -> Result<Vec<u8>, CoreError> {
        let hashed = self.hashed()?;
        let payload = message_payload(&hashed.account_id(), message);
        let mut envelope = MESSAGE_MAGIC.to_vec();
        envelope.extend(hashed.descriptor.encode());
        match hashed.descriptor.scheme {
            Scheme::Sr25519 => {
                if hashed.generation == 0 {
                    return Err(crypto_err(
                        "hashed message signing requires generation zero to be retired on chain first",
                    ));
                }
                let pair = hashed.pair_at(0)?;
                envelope.extend_from_slice(&pair.public().0);
                envelope.extend_from_slice(&pair.sign(&payload).0);
            }
            Scheme::Ed25519 => {
                if hashed.generation == 0 {
                    return Err(crypto_err(
                        "hashed message signing requires generation zero to be retired on chain first",
                    ));
                }
                let secret = hashed.ed_at(0)?;
                envelope.extend_from_slice(&ed25519_public(&secret));
                envelope.extend_from_slice(&secret.sign(&payload).to_bytes());
            }
        }
        Ok(envelope)
    }
}

const MESSAGE_MAGIC: &[u8] = b"BTHMSG01";

fn message_payload(account: &[u8; 32], message: &[u8]) -> Vec<u8> {
    let mut payload = b"bittensor/hashed/v1/message".to_vec();
    (account, message).encode_to(&mut payload);
    payload
}

pub(super) fn verify_message(
    crypto_type: u8,
    account: &[u8; 32],
    message: &[u8],
    envelope: &[u8],
) -> bool {
    let expected_len = 8 + 34 + 32 + 64;
    if envelope.len() != expected_len || !envelope.starts_with(MESSAGE_MAGIC) {
        return false;
    }
    let mut input = &envelope[8..];
    let Ok(descriptor) = Descriptor::decode(&mut input) else {
        return false;
    };
    let scheme = if crypto_type == CRYPTO_HASHED_ED25519 {
        Scheme::Ed25519
    } else {
        Scheme::Sr25519
    };
    if !descriptor.is_supported()
        || descriptor.scheme != scheme
        || account_id(&descriptor) != *account
    {
        return false;
    }
    let payload = message_payload(account, message);
    match scheme {
        Scheme::Sr25519 => {
            let (Ok(public), Ok(signature)) = (
                <[u8; 32]>::try_from(&input[..32]),
                <[u8; 64]>::try_from(&input[32..]),
            ) else {
                return false;
            };
            descriptor.initial_commitment == key_commitment(scheme, &public)
                && sr25519::Pair::verify(
                    &sr25519::Signature::from_raw(signature),
                    &payload,
                    &sr25519::Public::from_raw(public),
                )
        }
        Scheme::Ed25519 => {
            let (Ok(public), Ok(signature)) = (
                <[u8; 32]>::try_from(&input[..32]),
                <[u8; 64]>::try_from(&input[32..]),
            ) else {
                return false;
            };
            descriptor.initial_commitment == key_commitment(scheme, &public)
                && ed25519::Pair::verify(
                    &ed25519::Signature::from_raw(signature),
                    &payload,
                    &ed25519::Public::from_raw(public),
                )
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::keys::{CRYPTO_HASHED, DEFAULT_SS58_FORMAT};

    #[test]
    fn scoped_migration_master_commits_to_chain_account_and_algorithm() -> Result<(), CoreError> {
        let master = |account, genesis, algorithm| {
            scope_hashed_v1_migration_seed(&[1; 32], &[account; 32], &[genesis; 32], algorithm)
        };
        let original = master(2, 3, KEY_ALG_HASHED_V1_SR25519)?;
        assert_eq!(
            hex::encode(&original[..]),
            "963f06bc80f24c4a41c6d7a600af8ec63d0b2ebd548798ce4f03e3ddf4f46ad6"
        );
        assert_ne!(original, master(4, 3, KEY_ALG_HASHED_V1_SR25519)?);
        assert_ne!(original, master(2, 4, KEY_ALG_HASHED_V1_SR25519)?);
        assert_ne!(original, master(2, 3, KEY_ALG_HASHED_V1_ED25519)?);
        Ok(())
    }

    fn transaction_payload(
        account: &[u8; 32],
        scheme: Scheme,
        generation: u64,
        next: &[u8; 32],
        public: &[u8; 32],
        call_and_extensions: &[u8],
    ) -> Vec<u8> {
        SignerAddress {
            version: 1,
            scheme,
            account: *account,
            generation,
            public_key: *public,
            next_commitment: *next,
        }
        .signing_hash(call_and_extensions)
        .to_vec()
    }
    fn sign_test_transaction(
        key: &Keypair,
        call_and_extensions: &[u8],
    ) -> Result<Vec<u8>, CoreError> {
        key.sign_hashed(call_and_extensions)
    }

    #[test]
    fn composable_schemes_preserve_mode_recovery_and_signatures() {
        use crate::keys::{account_crypto_type, CRYPTO_ED25519, CRYPTO_SR25519};
        let phrase = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";
        let mut addresses = std::collections::BTreeSet::new();
        for scheme in [CRYPTO_SR25519, CRYPTO_ED25519] {
            for mode in ["standard", "hashed"] {
                let code = account_crypto_type(scheme, Some(mode)).unwrap();
                let key = Keypair::from_mnemonic(phrase, code, None).unwrap();
                assert_eq!(key.account_type(), mode);
                assert!(addresses.insert(key.ss58_address()));
                let recovered = Keypair::from_seed(key.seed_bytes().unwrap(), code).unwrap();
                assert_eq!(recovered.public_key_bytes(), key.public_key_bytes());
                if !super::super::is_hashed_crypto(code) {
                    let signature = key.sign(b"message").unwrap();
                    assert!(recovered.verify(b"message", &signature).unwrap());
                    continue;
                }
                let public = key.public_only().unwrap();
                assert_eq!(public.crypto_type(), code);
                assert_eq!(
                    key.hashed_descriptor().unwrap(),
                    recovered.hashed_descriptor().unwrap()
                );
                assert!(public.sign_hashed(b"implication").is_err());
                let initial = key.hashed_signing_public_key().unwrap();
                let later = key.at_generation(42).unwrap();
                assert_eq!(
                    initial == later.hashed_signing_public_key().unwrap(),
                    mode == "standard"
                );
                assert_eq!(
                    later.hashed_current_commitment().unwrap()
                        == later.hashed_next_commitment().unwrap(),
                    mode == "standard"
                );
                assert_eq!(later.public_key_bytes(), key.public_key_bytes());
                let signature = later.sign(b"message").unwrap();
                assert!(public.verify(b"message", &signature).unwrap());
                assert!(!public.verify(b"changed", &signature).unwrap());
                let wrong_mode = account_crypto_type(
                    scheme,
                    Some(if mode == "standard" {
                        "hashed"
                    } else {
                        "standard"
                    }),
                )
                .unwrap();
                assert!(!super::super::verify_with_crypto(
                    wrong_mode,
                    &key.public_key_bytes(),
                    b"message",
                    &signature
                )
                .unwrap_or(false));
            }
        }
    }

    #[test]
    fn hashed_ed_proof_is_scheme_bound_and_retires_message_key() {
        let key = Keypair::from_seed(&[31; 32], CRYPTO_HASHED_ED25519).unwrap();
        assert!(key.sign(b"message").is_err());
        let signer = key.at_generation(8).unwrap();
        let bytes = sign_test_transaction(&signer, b"implication").unwrap();
        let proof = Proof::decode(&mut bytes.as_slice()).unwrap();
        assert_eq!(proof.generation, 8);
        let payload = transaction_payload(
            &key.public_key_bytes(),
            Scheme::Ed25519,
            8,
            &proof.next_commitment,
            &proof.public_key,
            b"implication",
        );
        assert!(ed25519::Pair::verify(
            &ed25519::Signature::from_raw(proof.signature),
            payload,
            &ed25519::Public::from_raw(proof.public_key)
        ));
        let wrong = transaction_payload(
            &key.public_key_bytes(),
            Scheme::Sr25519,
            8,
            &proof.next_commitment,
            &proof.public_key,
            b"implication",
        );
        assert!(!ed25519::Pair::verify(
            &ed25519::Signature::from_raw(proof.signature),
            wrong,
            &ed25519::Public::from_raw(proof.public_key)
        ));
    }

    #[test]
    fn retired_sr_message_key_never_reveals_current_spending_key() {
        let key = Keypair::from_seed(&[43; 32], CRYPTO_HASHED).unwrap();
        assert!(key.sign(b"challenge").is_err());
        let current = key.at_generation(1).unwrap();
        let envelope = current.sign(b"challenge").unwrap();
        assert_eq!(&envelope[42..74], &key.hashed_public_key().unwrap());
        assert_ne!(&envelope[42..74], &current.hashed_public_key().unwrap());
        assert!(key
            .public_only()
            .unwrap()
            .verify(b"challenge", &envelope)
            .unwrap());
        assert!(!key.verify(b"changed challenge", &envelope).unwrap());
        assert!(!Keypair::from_seed(&[44; 32], CRYPTO_HASHED)
            .unwrap()
            .verify(b"challenge", &envelope)
            .unwrap());
    }

    const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn recovery_derivation_v1_is_pinned() {
        // Independently reproduced with RFC5869 HMAC-SHA256 extract/expand
        // and the ordinary sr25519 from_seed API. These values are a backup
        // compatibility contract, not a signature (sr25519 signing is randomized).
        let key = Keypair::from_seed(&[3; 32], CRYPTO_HASHED).unwrap();
        assert_eq!(
            key.ss58_address(),
            "5Du5D4jstmEn3QPytQLqgowz2huycvq7XvUFpY8u5PJTx6Dd"
        );
        assert_eq!(
            hex::encode(key.hashed_descriptor().unwrap()),
            "010123c2153ab6fc4d0a3f3cf4b2ffcb1bc0ecc5d6737ecb32addbc1f20fadb3223a"
        );
        assert_eq!(
            hex::encode(key.hashed_public_key().unwrap()),
            "4220dab7c75d2b0a2088639dc3d314d22f82493cfc86a0efa36e194bc5443612"
        );
        assert_eq!(
            hex::encode(key.at_generation(872).unwrap().hashed_public_key().unwrap()),
            "18885ee3441c25bd1c0ac0986959fcf33169ec2a6300e7a7a4572010463a7366"
        );
    }

    #[test]
    fn restore_any_generation_from_mnemonic_without_signing_history() {
        let wallet = Keypair::from_mnemonic(PHRASE, CRYPTO_HASHED, None).unwrap();
        assert_eq!(
            wallet.ss58_address(),
            "5ELvzckdbaShVHktHtSa7gH77AWawQSyfeRLXT1sbvquNjha"
        );
        let advanced = wallet.at_generation(872).unwrap();
        let restored = Keypair::from_mnemonic(PHRASE, CRYPTO_HASHED, None)
            .unwrap()
            .at_generation(872)
            .unwrap();
        assert_eq!(wallet.public_key_bytes(), advanced.public_key_bytes());
        assert_eq!(advanced.ss58_address(), restored.ss58_address());
        assert_eq!(
            advanced.hashed_public_key().unwrap(),
            restored.hashed_public_key().unwrap()
        );
        assert_eq!(
            advanced.hashed_next_commitment().unwrap(),
            restored.hashed_next_commitment().unwrap()
        );
        assert_eq!(wallet.hashed_generation().unwrap(), 0);
        assert_ne!(
            wallet.hashed_public_key().unwrap(),
            advanced.hashed_public_key().unwrap()
        );
        assert_ne!(
            wallet.hashed_current_commitment().unwrap(),
            advanced.hashed_current_commitment().unwrap()
        );
    }

    #[test]
    fn proof_binds_next_generation_and_full_transaction() {
        let key = Keypair::from_seed(&[9; 32], CRYPTO_HASHED)
            .unwrap()
            .at_generation(4)
            .unwrap();
        let implication = b"\x01call extensions genesis runtime versions";
        let encoded = sign_test_transaction(&key, implication).unwrap();
        assert_eq!(encoded.len(), 136);
        let proof = Proof::decode(&mut &encoded[..]).unwrap();
        let payload = transaction_payload(
            &key.public_key_bytes(),
            Scheme::Sr25519,
            4,
            &proof.next_commitment,
            &proof.public_key,
            implication,
        );
        assert!(sr25519::Pair::verify(
            &sr25519::Signature::from_raw(proof.signature),
            payload,
            &sr25519::Public::from_raw(proof.public_key)
        ));
        for altered in [
            transaction_payload(
                &key.public_key_bytes(),
                Scheme::Sr25519,
                5,
                &proof.next_commitment,
                &proof.public_key,
                implication,
            ),
            transaction_payload(
                &key.public_key_bytes(),
                Scheme::Sr25519,
                4,
                &[0; 32],
                &proof.public_key,
                implication,
            ),
            transaction_payload(
                &[0; 32],
                Scheme::Sr25519,
                4,
                &proof.next_commitment,
                &proof.public_key,
                implication,
            ),
            transaction_payload(
                &key.public_key_bytes(),
                Scheme::Sr25519,
                4,
                &proof.next_commitment,
                &proof.public_key,
                b"different call",
            ),
        ] {
            assert!(!sr25519::Pair::verify(
                &sr25519::Signature::from_raw(proof.signature),
                altered,
                &sr25519::Public::from_raw(proof.public_key)
            ));
        }
    }

    #[test]
    fn restored_current_key_verifies_but_old_and_sibling_keys_do_not() {
        let original = Keypair::from_mnemonic(PHRASE, CRYPTO_HASHED, None).unwrap();
        let previous = original.at_generation(40).unwrap();
        let current = original.at_generation(41).unwrap();
        let recovered = Keypair::from_mnemonic(PHRASE, CRYPTO_HASHED, None)
            .unwrap()
            .at_generation(41)
            .unwrap();
        let implication = b"\x01restored device transaction";
        let proof =
            Proof::decode(&mut &sign_test_transaction(&recovered, implication).unwrap()[..])
                .unwrap();
        let payload = transaction_payload(
            &current.public_key_bytes(),
            Scheme::Sr25519,
            proof.generation,
            &proof.next_commitment,
            &proof.public_key,
            implication,
        );
        assert_eq!(proof.generation, 41);
        assert_eq!(
            previous.hashed_next_commitment().unwrap(),
            current.hashed_current_commitment().unwrap()
        );
        assert_eq!(
            proof.next_commitment,
            original.hashed_commitment(42).unwrap()
        );
        let signature = sr25519::Signature::from_raw(proof.signature);
        assert!(sr25519::Pair::verify(
            &signature,
            payload,
            &sr25519::Public::from_raw(current.hashed_public_key().unwrap())
        ));
        let sibling = Keypair::from_seed(&[19; 32], CRYPTO_HASHED)
            .unwrap()
            .at_generation(41)
            .unwrap();
        for other in [previous, sibling] {
            assert_ne!(
                key_commitment(Scheme::Sr25519, &other.hashed_public_key().unwrap()),
                current.hashed_current_commitment().unwrap()
            );
            let other_proof =
                Proof::decode(&mut &sign_test_transaction(&other, implication).unwrap()[..])
                    .unwrap();
            let other_signature = sr25519::Signature::from_raw(other_proof.signature);
            // These are valid signatures from the old/sibling wallet, not
            // random invalid bytes. Neither controls the expected current key.
            let other_payload = transaction_payload(
                &other.public_key_bytes(),
                Scheme::Sr25519,
                other_proof.generation,
                &other_proof.next_commitment,
                &other_proof.public_key,
                implication,
            );
            assert!(sr25519::Pair::verify(
                &other_signature,
                other_payload,
                &sr25519::Public::from_raw(other_proof.public_key)
            ));
            let expected_payload = transaction_payload(
                &current.public_key_bytes(),
                Scheme::Sr25519,
                41,
                &other_proof.next_commitment,
                &other_proof.public_key,
                implication,
            );
            assert!(!sr25519::Pair::verify(
                &other_signature,
                expected_payload,
                &sr25519::Public::from_raw(current.hashed_public_key().unwrap())
            ));
        }
        // Signing alone does not claim chain acceptance or consume a counter.
        assert_eq!(recovered.hashed_generation().unwrap(), 41);
        let retry =
            Proof::decode(&mut &recovered.sign_hashed(b"replacement transaction").unwrap()[..])
                .unwrap();
        assert_eq!(retry.generation, 41);
        assert_eq!(retry.public_key, proof.public_key);
        assert_eq!(retry.next_commitment, proof.next_commitment);
    }

    #[test]
    fn recovery_requires_the_same_mnemonic_and_derivation_passphrase() {
        const OTHER_PHRASE: &str =
            "legal winner thank year wave sausage worth useful legal winner thank yellow";
        let original = Keypair::from_mnemonic(PHRASE, CRYPTO_HASHED, Some("correct passphrase"))
            .unwrap()
            .at_generation(73)
            .unwrap();
        let recovered = Keypair::from_mnemonic(PHRASE, CRYPTO_HASHED, Some("correct passphrase"))
            .unwrap()
            .at_generation(73)
            .unwrap();
        assert_eq!(
            recovered.hashed_descriptor().unwrap(),
            original.hashed_descriptor().unwrap()
        );
        assert_eq!(
            recovered.hashed_current_commitment().unwrap(),
            original.hashed_current_commitment().unwrap()
        );
        for incorrect in [
            Keypair::from_mnemonic(PHRASE, CRYPTO_HASHED, None).unwrap(),
            Keypair::from_mnemonic(PHRASE, CRYPTO_HASHED, Some("wrong passphrase")).unwrap(),
            Keypair::from_mnemonic(OTHER_PHRASE, CRYPTO_HASHED, Some("correct passphrase"))
                .unwrap(),
        ] {
            // BIP39 passphrases and other valid phrases create different
            // wallets; the chain commitment is what detects the wrong backup.
            assert_ne!(incorrect.ss58_address(), original.ss58_address());
            assert_ne!(
                incorrect.hashed_commitment(73).unwrap(),
                original.hashed_current_commitment().unwrap()
            );
        }
        assert!(Keypair::from_mnemonic("not a valid mnemonic", CRYPTO_HASHED, None).is_err());
    }

    #[test]
    fn final_usable_generation_commits_terminal_key_without_wrapping() {
        let wallet = Keypair::from_seed(&[23; 32], CRYPTO_HASHED).unwrap();
        let last = wallet.at_generation(u64::MAX - 1).unwrap();
        let terminal = wallet.at_generation(u64::MAX).unwrap();
        let proof =
            Proof::decode(&mut &last.sign_hashed(b"last authorization").unwrap()[..]).unwrap();
        assert_eq!(proof.generation, u64::MAX - 1);
        assert_eq!(
            proof.next_commitment,
            terminal.hashed_current_commitment().unwrap()
        );
        assert_ne!(
            proof.next_commitment,
            wallet.hashed_current_commitment().unwrap()
        );
        assert!(terminal.hashed_next_commitment().is_err());
        assert!(terminal
            .sign_hashed(b"must never wrap to generation zero")
            .is_err());
        assert_eq!(wallet.hashed_generation().unwrap(), 0);
    }

    #[test]
    fn public_descriptor_preserves_identity_without_exposing_signer() {
        let key = Keypair::from_seed(&[3; 32], CRYPTO_HASHED).unwrap();
        let public = key.public_only().unwrap();
        assert_eq!(key.public_key_bytes(), public.public_key_bytes());
        assert_eq!(
            key.hashed_descriptor().unwrap(),
            public.hashed_descriptor().unwrap()
        );
        assert_eq!(
            key.hashed_current_commitment().unwrap(),
            public.hashed_current_commitment().unwrap()
        );
        assert!(public.private_key_bytes().is_none());
        assert!(public.hashed_public_key().is_err());
        assert!(public.sign_hashed(b"message").is_err());
        assert!(key.sign(b"message").is_err());
    }

    #[test]
    fn descriptors_fail_closed_and_derivation_is_separated() {
        let key = Keypair::from_seed(&[3; 32], CRYPTO_HASHED).unwrap();
        let raw = Keypair::from_seed(&[3; 32], super::super::CRYPTO_SR25519).unwrap();
        assert_ne!(key.hashed_public_key().unwrap(), raw.public_key_bytes());
        for offset in [0, 1] {
            let mut descriptor = key.hashed_descriptor().unwrap();
            descriptor[offset] = 255;
            assert!(Keypair::from_hashed_descriptor(&descriptor, DEFAULT_SS58_FORMAT).is_err());
        }
        let mut trailing = key.hashed_descriptor().unwrap();
        trailing.push(0);
        assert!(Keypair::from_hashed_descriptor(&trailing, DEFAULT_SS58_FORMAT).is_err());
        assert!(Keypair::from_uri("//Alice", CRYPTO_HASHED).is_err());
    }

    #[test]
    fn hashed_ed25519_signing_key_has_a_wiping_owner_and_keeps_vectors() {
        // Fails to compile if the derivation returns a non-wiping pair again.
        fn owner(secret: Zeroizing<SigningKey>) -> Zeroizing<SigningKey> {
            secret
        }
        let secret = owner(HashedKeypair::derive_ed(&[31; 32], 8).unwrap());
        // Recorded with the v488 derivation through `ed25519::Pair::from_seed`
        // (Ed25519 signing is deterministic), so keys, proofs and message
        // envelopes are unchanged.
        assert_eq!(
            hex::encode(ed25519_public(&secret)),
            "8b9c4ae043290453eb92a40d48f5074178031bc6623e60544ae4a2f5ab6542a1"
        );
        let key = Keypair::from_seed(&[31; 32], CRYPTO_HASHED_ED25519).unwrap();
        assert_eq!(
            key.ss58_address(),
            "5EPuttWmgUjN8Wq2qKELKso6WrfRpBpgZpuNRzAwyAgQTXzo"
        );
        assert_eq!(
            hex::encode(key.hashed_signing_public_key().unwrap()),
            "87ba9efaab5ed270bf9fa5e8a4101283cd6ba1541f9166177778f1ca47aa88c7"
        );
        let signer = key.at_generation(8).unwrap();
        assert_eq!(
            hex::encode(signer.sign_hashed(b"implication").unwrap()),
            "08000000000000008b9c4ae043290453eb92a40d48f5074178031bc6623e60544ae4a2f5ab6542a17d11decb0793d6c942bd149f0111f6e89a809b9438a355647213877069580c7952715702d31e438a3af305cf648a1ca1d376a5e371ac711d0faa883810639d3df553bbdf37044ad2b656d94d56011574b6673aab2222d22f9750780117a54f07"
        );
        assert_eq!(
            hex::encode(key.at_generation(1).unwrap().sign(b"challenge").unwrap()),
            "4254484d534730310103d49382c67690fe7a07e595daedccb680629a6102d4c8c6986a7ea0fae84548d787ba9efaab5ed270bf9fa5e8a4101283cd6ba1541f9166177778f1ca47aa88c7b0c5ac55ee389545d3086578a4f4d91119b9080d6f36e239c8bc6e8f3bc49825212c1e8f06de0a4c9386c109ca233d0b7b6dd5c82858fe3beef01ea954503404"
        );
        assert!(HashedKeypair::from_seed(&[31; 31], CRYPTO_HASHED_ED25519).is_err());
    }
}
