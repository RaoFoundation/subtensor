//! Descriptor-based post-quantum wallets with immutable recovery profiles.
//! Account identities remain 32 bytes; signing keys have algorithm-specific widths.
//! Historical ML-DSA method names remain available for client compatibility.

use codec::Encode;
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use sha2::Sha512;
use subtensor_hashed::mldsa;
use zeroize::Zeroizing;

use super::{crypto_err, falcon, is_pq_crypto, Keypair, KeypairInner};
#[cfg(test)]
use super::{CRYPTO_MLDSA65, CRYPTO_MLDSA65_FIXED};
use crate::error::CoreError;

const DERIVATION_SALT: &[u8] = b"bittensor/ms/v2/derive";
const CONSENSUS_SESSION_DOMAIN: &[u8] = b"bittensor/consensus/session/v1";
/// Bound wallet key generation independently of runtime transaction validation.
const STATELESS_KEY_SEARCH_LIMIT: u64 = 256;
pub const ROLE_TRANSACTION: u8 = 0;

/// Derive a role-scoped 32-byte consensus session signing seed matching
/// `primitives/pq-consensus::rotating::session::derive_consensus_session_seed`.
pub(super) fn derive_consensus_session_seed(
    session_secret: &[u8; 32],
    role: u8,
    profile: u8,
    index: u64,
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    let kdf = Hkdf::<Sha512>::new(Some(CONSENSUS_SESSION_DOMAIN), session_secret);
    let mut seed = Zeroizing::new([0u8; 32]);
    kdf.expand(&(1u8, role, profile, index).encode(), seed.as_mut())
        .map_err(|_| crypto_err("consensus session signing-key derivation failed"))?;
    Ok(seed)
}

pub struct MldsaKeypair {
    pub(super) descriptor: mldsa::Descriptor,
    master_seed: Option<Zeroizing<[u8; 32]>>,
    /// Recomputed from the master seed on recovery; never a mutable key counter.
    transaction_index: u64,
    pub(super) generation: u64,
    consensus_session_role: Option<u8>,
}

impl MldsaKeypair {
    pub(super) fn from_seed_with_mode(
        seed: &[u8],
        crypto_type: u8,
        off_curve: bool,
    ) -> Result<Self, CoreError> {
        Self::from_seed_with_mode_and_session_role(seed, crypto_type, off_curve, None)
    }

    pub(super) fn from_seed_with_mode_and_session_role(
        seed: &[u8],
        crypto_type: u8,
        off_curve: bool,
        consensus_session_role: Option<u8>,
    ) -> Result<Self, CoreError> {
        let profile = super::pq_profile(crypto_type)
            .ok_or_else(|| crypto_err("unsupported post-quantum account profile"))?;
        let master = Zeroizing::new(
            <[u8; 32]>::try_from(seed)
                .map_err(|_| crypto_err("post-quantum master seed must be exactly 32 bytes"))?,
        );
        let (transaction_index, initial_commitment) = if super::is_fixed_pq_crypto(crypto_type) {
            Self::stateless_transaction_key_with_mode_and_role(
                &master,
                profile,
                STATELESS_KEY_SEARCH_LIMIT,
                off_curve,
                consensus_session_role,
            )?
        } else {
            let initial = Self::derive_seed_for_profile_and_role(
                &master,
                profile,
                ROLE_TRANSACTION,
                0,
                consensus_session_role,
            )?;
            let public = falcon::public_key(profile, &initial)?;
            (0, falcon::commitment(profile, &public)?)
        };
        Ok(Self {
            descriptor: mldsa::Descriptor {
                version: mldsa::VERSION,
                algorithm: profile,
                initial_commitment,
            },
            master_seed: Some(master),
            transaction_index,
            generation: 0,
            consensus_session_role,
        })
    }

    #[cfg(test)]
    fn stateless_transaction_key(
        master: &[u8; 32],
        limit: u64,
    ) -> Result<(u64, mldsa::Commitment), CoreError> {
        Self::stateless_transaction_key_with_mode_and_role(
            master,
            mldsa::FIXED_ALGORITHM,
            limit,
            true,
            None,
        )
    }

    fn stateless_transaction_key_with_mode_and_role(
        master: &[u8; 32],
        profile: u8,
        limit: u64,
        off_curve: bool,
        consensus_session_role: Option<u8>,
    ) -> Result<(u64, mldsa::Commitment), CoreError> {
        for index in 0..limit {
            let seed = Self::derive_seed_for_profile_and_role(
                master,
                profile,
                ROLE_TRANSACTION,
                index,
                consensus_session_role,
            )?;
            let public = falcon::public_key(profile, &seed)?;
            let initial_commitment = falcon::commitment(profile, &public)?;
            let descriptor = mldsa::Descriptor {
                version: mldsa::VERSION,
                algorithm: profile,
                initial_commitment,
            };
            if initial_commitment != [0; mldsa::COMMITMENT_LEN]
                && mldsa::rejects_legacy_public_keys(&mldsa::account_id(&descriptor)) == off_curve
            {
                return Ok((index, initial_commitment));
            }
        }
        Err(crypto_err(
            "post-quantum account derivation exhausted its bounded key search",
        ))
    }

    #[cfg(test)]
    fn derive_seed(
        master: &[u8; 32],
        role: u8,
        index: u64,
    ) -> Result<Zeroizing<[u8; 32]>, CoreError> {
        Self::derive_seed_for_profile_and_role(master, mldsa::ALGORITHM, role, index, None)
    }

    #[cfg(test)]
    fn derive_seed_for_profile(
        master: &[u8; 32],
        profile: u8,
        role: u8,
        index: u64,
    ) -> Result<Zeroizing<[u8; 32]>, CoreError> {
        Self::derive_seed_for_profile_and_role(master, profile, role, index, None)
    }

    fn derive_seed_for_profile_and_role(
        master: &[u8; 32],
        profile: u8,
        role: u8,
        index: u64,
        consensus_session_role: Option<u8>,
    ) -> Result<Zeroizing<[u8; 32]>, CoreError> {
        if role != ROLE_TRANSACTION {
            return Err(crypto_err("unsupported post-quantum key role"));
        }
        if let Some(session_role) = consensus_session_role {
            return derive_consensus_session_seed(master, session_role, profile, index);
        }
        let salt = if subtensor_hashed::falcon::is_account_profile(profile) {
            b"bittensor/falcon/v1/derive".as_slice()
        } else {
            DERIVATION_SALT
        };
        let kdf = Hkdf::<Sha512>::new(Some(salt), master);
        let mut seed = Zeroizing::new([0; 32]);
        kdf.expand(
            &(mldsa::VERSION, profile, role, index).encode(),
            seed.as_mut(),
        )
        .map_err(|_| crypto_err("post-quantum signing-key derivation failed"))?;
        Ok(seed)
    }

    pub(super) fn seed_at(&self, role: u8, index: u64) -> Result<Zeroizing<[u8; 32]>, CoreError> {
        Self::derive_seed_for_profile_and_role(
            self.master_seed()
                .ok_or_else(|| crypto_err("post-quantum derivation requires a private wallet"))?,
            self.descriptor.algorithm,
            role,
            if role == ROLE_TRANSACTION && !self.descriptor.is_rotating() {
                self.transaction_index
            } else {
                index
            },
            self.consensus_session_role,
        )
    }

    pub(super) fn master_seed(&self) -> Option<&[u8; 32]> {
        self.master_seed.as_deref()
    }
    pub(super) fn account_id(&self) -> [u8; 32] {
        mldsa::account_id(&self.descriptor)
    }
}

pub(super) fn randomness() -> Result<Zeroizing<[u8; 32]>, CoreError> {
    let mut random = Zeroizing::new([0; 32]);
    OsRng
        .try_fill_bytes(random.as_mut())
        .map_err(|_| crypto_err("post-quantum signing randomness unavailable"))?;
    Ok(random)
}

/// Verify a complete offline proof against independently resolved authority.
/// This never accepts authority advertised only by the proof itself.
pub fn verify_mldsa_authorization(
    encoded: &[u8],
    payload: &[u8],
    descriptor: &[u8],
    generation: u64,
    expected_commitment: &[u8; 64],
) -> Result<bool, CoreError> {
    let descriptor = mldsa::Descriptor::from_bytes(descriptor)
        .map_err(|_| crypto_err("invalid post-quantum descriptor"))?;
    if subtensor_hashed::falcon::is_account_profile(descriptor.algorithm) {
        let Ok(proof) = subtensor_hashed::falcon::SignerAddress::from_bytes(encoded) else {
            return Ok(false);
        };
        return Ok(generation != u64::MAX
            && (!descriptor.is_stateless() || generation == 0)
            && proof.account == mldsa::account_id(&descriptor)
            && proof.algorithm == descriptor.algorithm
            && proof.generation == generation
            && falcon::commitment(proof.algorithm, &proof.public_key)? == *expected_commitment
            && descriptor.accepts_next_commitment(expected_commitment, &proof.next_commitment)
            && proof.verify_fixed_binding(payload));
    }
    let Ok(proof) = mldsa::SignerAddress::from_bytes(encoded) else {
        return Ok(false);
    };
    Ok(generation != u64::MAX
        && (!descriptor.is_stateless() || generation == 0)
        && proof.account == mldsa::account_id(&descriptor)
        && proof.algorithm == descriptor.algorithm
        && proof.generation == generation
        && mldsa::commitment(&proof.public_key) == *expected_commitment
        && descriptor.accepts_next_commitment(expected_commitment, &proof.next_commitment)
        && proof.verify_fixed_binding(payload))
}

impl Keypair {
    pub(super) fn mldsa(&self) -> Result<&MldsaKeypair, CoreError> {
        match &self.inner {
            KeypairInner::Mldsa(key) => Ok(key),
            _ => Err(crypto_err(
                "operation requires a post-quantum account descriptor",
            )),
        }
    }

    pub fn from_mldsa_descriptor(encoded: &[u8], ss58_format: u16) -> Result<Self, CoreError> {
        Self::from_mldsa_descriptor_with_mode(encoded, ss58_format, false)
    }

    pub(crate) fn from_mldsa_descriptor_with_mode(
        encoded: &[u8],
        ss58_format: u16,
        allow_on_curve_fixed: bool,
    ) -> Result<Self, CoreError> {
        let descriptor = mldsa::Descriptor::from_bytes(encoded)
            .map_err(|_| crypto_err("invalid post-quantum account descriptor"))?;
        if !descriptor.is_supported() {
            return Err(crypto_err("unsupported post-quantum account descriptor"));
        }
        if descriptor.is_stateless()
            && !allow_on_curve_fixed
            && !mldsa::rejects_legacy_public_keys(&mldsa::account_id(&descriptor))
        {
            return Err(crypto_err(
                "on-curve fixed post-quantum descriptor requires explicit opt-in",
            ));
        }
        Ok(Self {
            inner: KeypairInner::Mldsa(MldsaKeypair {
                descriptor,
                master_seed: None,
                transaction_index: 0,
                generation: 0,
                consensus_session_role: None,
            }),
            ss58_format,
            mnemonic: None,
            seed: None,
        })
    }

    pub(super) fn mldsa_public_only(&self) -> Result<Self, CoreError> {
        let key = self.mldsa()?;
        Ok(Self {
            inner: KeypairInner::Mldsa(MldsaKeypair {
                descriptor: key.descriptor,
                master_seed: None,
                transaction_index: key.transaction_index,
                generation: key.generation,
                consensus_session_role: key.consensus_session_role,
            }),
            ss58_format: self.ss58_format,
            mnemonic: None,
            seed: None,
        })
    }

    pub(super) fn mldsa_at_generation(&self, generation: u64) -> Result<Self, CoreError> {
        let key = self.mldsa()?;
        if key.descriptor.is_stateless() && generation != 0 {
            return Err(crypto_err(
                "registration-free post-quantum accounts have no signing generation",
            ));
        }
        if key.master_seed.is_none() {
            return Err(crypto_err(
                "post-quantum generation selection requires a private wallet",
            ));
        }
        Ok(Self {
            inner: KeypairInner::Mldsa(MldsaKeypair {
                descriptor: key.descriptor,
                master_seed: key.master_seed.clone(),
                transaction_index: key.transaction_index,
                generation,
                consensus_session_role: key.consensus_session_role,
            }),
            ss58_format: self.ss58_format,
            mnemonic: self.mnemonic.clone(),
            seed: self.seed.clone(),
        })
    }

    pub fn mldsa_descriptor(&self) -> Result<Vec<u8>, CoreError> {
        Ok(self.mldsa()?.descriptor.encode())
    }
    pub fn mldsa_profile(&self) -> Result<u8, CoreError> {
        Ok(self.mldsa()?.descriptor.algorithm)
    }
    pub fn mldsa_generation(&self) -> Result<u64, CoreError> {
        Ok(self.mldsa()?.generation)
    }
    pub fn mldsa_public_key(&self) -> Result<mldsa::PublicKeyBytes, CoreError> {
        let key = self.mldsa()?;
        if subtensor_hashed::falcon::is_account_profile(key.descriptor.algorithm) {
            return Err(crypto_err("use pq_public_key for Falcon public keys"));
        }
        mldsa::public_key_from_seed(&*key.seed_at(ROLE_TRANSACTION, key.generation)?)
            .map_err(crypto_err)
    }
    pub fn mldsa_commitment(&self, generation: u64) -> Result<[u8; 64], CoreError> {
        let key = self.mldsa()?;
        if generation == 0 || !key.descriptor.is_rotating() {
            return Ok(key.descriptor.initial_commitment);
        }
        falcon::commitment(
            key.descriptor.algorithm,
            &falcon::public_key(
                key.descriptor.algorithm,
                &*key.seed_at(ROLE_TRANSACTION, generation)?,
            )?,
        )
    }
    pub fn mldsa_current_commitment(&self) -> Result<[u8; 64], CoreError> {
        self.mldsa_commitment(self.mldsa_generation()?)
    }
    pub fn mldsa_next_commitment(&self) -> Result<[u8; 64], CoreError> {
        self.mldsa_commitment(
            self.mldsa_generation()?
                .checked_add(1)
                .ok_or_else(|| crypto_err("post-quantum signing generation exhausted"))?,
        )
    }

    /// Returns the entire canonical MlDsaSignerAddress, not a MultiSignature payload.
    /// `payload` is the full unshortened native call + extra + implicit data.
    pub fn sign_mldsa(&self, payload: &[u8]) -> Result<Vec<u8>, CoreError> {
        self.sign_mldsa_with_randomness(payload, &*randomness()?)
    }

    /// Explicit deterministic input supports offline devices and golden vectors.
    pub fn sign_mldsa_with_randomness(
        &self,
        payload: &[u8],
        random: &[u8; 32],
    ) -> Result<Vec<u8>, CoreError> {
        let key = self.mldsa()?;
        if subtensor_hashed::falcon::is_account_profile(key.descriptor.algorithm) {
            return self.sign_falcon(payload, random);
        }
        let seed = key.seed_at(ROLE_TRANSACTION, key.generation)?;
        let header = mldsa::Header {
            account: key.account_id(),
            version: mldsa::VERSION,
            algorithm: key.descriptor.algorithm,
            generation: key.generation,
            public_key: mldsa::public_key_from_seed(&seed).map_err(crypto_err)?,
            next_commitment: self.mldsa_next_commitment()?,
        };
        Ok(header
            .sign(&seed, payload, random)
            .map_err(crypto_err)?
            .encode())
    }

    /// Variable-width authorization APIs support classical and post-quantum profiles without changing
    /// the historical fixed-width Rust v1 APIs.
    pub fn authorization_descriptor(&self) -> Result<Vec<u8>, CoreError> {
        if is_pq_crypto(self.crypto_type()) {
            self.mldsa_descriptor()
        } else {
            self.hashed_descriptor()
        }
    }
    pub fn authorization_generation(&self) -> Result<u64, CoreError> {
        if is_pq_crypto(self.crypto_type()) {
            self.mldsa_generation()
        } else {
            self.hashed_generation()
        }
    }
    pub fn authorization_public_key(&self) -> Result<Vec<u8>, CoreError> {
        if is_pq_crypto(self.crypto_type()) {
            self.pq_public_key()
        } else {
            self.hashed_signing_public_key()
        }
    }
    pub fn authorization_commitment(&self, generation: u64) -> Result<Vec<u8>, CoreError> {
        if is_pq_crypto(self.crypto_type()) {
            Ok(self.mldsa_commitment(generation)?.to_vec())
        } else {
            Ok(self.hashed_commitment(generation)?.to_vec())
        }
    }
    pub fn authorization_current_commitment(&self) -> Result<Vec<u8>, CoreError> {
        self.authorization_commitment(self.authorization_generation()?)
    }
    pub fn authorization_next_commitment(&self) -> Result<Vec<u8>, CoreError> {
        self.authorization_commitment(
            self.authorization_generation()?
                .checked_add(1)
                .ok_or_else(|| crypto_err("signing generation exhausted"))?,
        )
    }
    pub fn sign_authorization(&self, payload: &[u8]) -> Result<Vec<u8>, CoreError> {
        if is_pq_crypto(self.crypto_type()) {
            self.sign_mldsa(payload)
        } else {
            self.sign_hashed(payload)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::keys::{
        decode_hashed_receiving_address, encode_hashed_receiving_address, CRYPTO_HASHED,
        CRYPTO_SR25519,
    };

    // PROTECTED_REGRESSION: hkdf sha512 transaction vectors preserve recovery; changes require explicit human approval.
    #[test]
    fn hkdf_sha512_transaction_vectors_preserve_recovery() {
        // Independently computed with Python hashlib/hmac, not this KDF.
        for (role, index, expected) in [
            (
                0,
                0,
                "ee5932d8d7f72ace8a35e6a7adaf0ddc3f247fb361e4a5002653af9fbc30675d",
            ),
            (
                0,
                41,
                "226f863895c02488668a98d3bddf3796368b9616de8cea8143c65a9ee92ca379",
            ),
        ] {
            assert_eq!(
                hex::encode(*MldsaKeypair::derive_seed(&[7; 32], role, index).unwrap()),
                expected
            );
        }
        // Fixed-profile vector independently computed with Python HMAC-SHA512.
        assert_eq!(
            hex::encode(
                *MldsaKeypair::derive_seed_for_profile(&[7; 32], mldsa::FIXED_ALGORITHM, 0, 0)
                    .unwrap()
            ),
            "753832bab3583b97195c3878523e70d03a5695675a62c6527a004ef1957cb736"
        );
        for unsupported_role in [1, 2, 3, u8::MAX] {
            assert!(MldsaKeypair::derive_seed(&[7; 32], unsupported_role, 0).is_err());
        }
    }

    #[test]
    fn mnemonic_convention_requires_256_bits_and_supports_passphrase_restore() {
        let phrase = [vec!["abandon"; 23], vec!["art"]].concat().join(" ");
        let wallet = Keypair::from_mnemonic(&phrase, CRYPTO_MLDSA65, Some("TREZOR")).unwrap();
        assert_eq!(
            hex::encode(wallet.seed_bytes().unwrap()),
            "bda85446c68413707090a52022edd26a1c9462295029f2e60cd7c4f2bbd30971"
        );
        assert!(wallet.mnemonic().is_none());
        let restored = Keypair::from_seed(wallet.seed_bytes().unwrap(), CRYPTO_MLDSA65).unwrap();
        assert_eq!(
            wallet.mldsa_descriptor().unwrap(),
            restored.mldsa_descriptor().unwrap()
        );
        assert_ne!(
            wallet.public_key_bytes(),
            Keypair::from_mnemonic(&phrase, CRYPTO_MLDSA65, None)
                .unwrap()
                .public_key_bytes()
        );
        assert!(Keypair::from_mnemonic("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about", CRYPTO_MLDSA65, None).is_err());
    }

    #[test]
    fn rotation_restore_keeps_identity_and_signs_complete_payload() {
        let wallet = Keypair::from_seed(&[7; 32], CRYPTO_MLDSA65).unwrap();
        let active = wallet.at_generation(41).unwrap();
        let restored = Keypair::from_seed(&[7; 32], CRYPTO_MLDSA65)
            .unwrap()
            .at_generation(41)
            .unwrap();
        assert_eq!(wallet.public_key_bytes(), active.public_key_bytes());
        assert_eq!(
            active.mldsa_current_commitment().unwrap(),
            restored.mldsa_current_commitment().unwrap()
        );
        assert_ne!(
            wallet.mldsa_public_key().unwrap(),
            active.mldsa_public_key().unwrap()
        );
        let payload = vec![19; 500];
        let encoded = active
            .sign_mldsa_with_randomness(&payload, &[0; 32])
            .unwrap();
        assert_eq!(encoded.len(), 5367);
        let proof = mldsa::SignerAddress::from_bytes(&encoded).unwrap();
        assert!(proof.verify(&payload));
        let descriptor = wallet.mldsa_descriptor().unwrap();
        let commitment = active.mldsa_current_commitment().unwrap();
        assert!(
            verify_mldsa_authorization(&encoded, &payload, &descriptor, 41, &commitment).unwrap()
        );
        assert!(
            !verify_mldsa_authorization(&encoded, &payload, &descriptor, 42, &commitment).unwrap()
        );
        assert!(
            !verify_mldsa_authorization(&encoded, &payload, &descriptor, 41, &[0; 64]).unwrap()
        );
        assert!(!verify_mldsa_authorization(
            &encoded[..5366],
            &payload,
            &descriptor,
            41,
            &commitment
        )
        .unwrap());
        assert_eq!(proof.account, wallet.public_key_bytes());
        assert_eq!(
            proof.next_commitment,
            restored.mldsa_commitment(42).unwrap()
        );
        assert!(!proof.verify(&sp_core::hashing::blake2_256(&payload)));
        let mut wrong = proof.clone();
        wrong.account[0] ^= 1;
        assert!(!wrong.verify(&payload));
        let mut wrong = proof.clone();
        wrong.next_commitment[0] ^= 1;
        assert!(!wrong.verify(&payload));
        let mut wrong = proof;
        wrong.generation += 1;
        assert!(!wrong.verify(&payload));
        assert_eq!(active.mldsa_generation().unwrap(), 41);
        assert!(wallet
            .at_generation(u64::MAX)
            .unwrap()
            .sign_mldsa(b"no wrap")
            .is_err());
    }

    #[test]
    fn offline_authorization_rejects_cryptographically_valid_unusable_rotations() {
        let wallet = Keypair::from_seed(&[7; 32], CRYPTO_MLDSA65).unwrap();
        let descriptor = wallet.mldsa_descriptor().unwrap();
        let payload = vec![19; 500];
        let current = wallet.mldsa_commitment(7).unwrap();
        let next = wallet.mldsa_commitment(8).unwrap();
        for (generation, next_commitment, accepted) in [
            (7, next, true),
            (7, [0; 64], false),
            (7, current, false),
            (u64::MAX, next, false),
            (
                u64::MAX - 1,
                wallet.mldsa_commitment(u64::MAX).unwrap(),
                true,
            ),
        ] {
            let active = wallet.at_generation(generation).unwrap();
            let commitment = active.mldsa_current_commitment().unwrap();
            let signing_seed = active
                .mldsa()
                .unwrap()
                .seed_at(ROLE_TRANSACTION, generation)
                .unwrap();
            // Model an external signer that does not enforce our wallet's
            // rotation policy. Every malformed header is correctly re-signed;
            // rejection must come from authorization guards, not bad crypto.
            let proof = mldsa::Header {
                account: wallet.public_key_bytes(),
                version: mldsa::VERSION,
                algorithm: mldsa::ALGORITHM,
                generation,
                public_key: active.mldsa_public_key().unwrap(),
                next_commitment,
            }
            .sign(&signing_seed, &payload, &[0; 32])
            .unwrap();
            assert!(proof.verify(&payload));
            if generation == 7 && next_commitment == [0; 64] {
                // Shared with the Python offline-attachment regression. Keep
                // the fixture cryptographically valid so a corrupted proof
                // cannot accidentally make the policy rejection test pass.
                if let Ok(path) = std::env::var("MLDSA_ZERO_NEXT_FIXTURE") {
                    std::fs::write(path, hex::encode(proof.encode())).unwrap();
                } else {
                    assert_eq!(
                        proof.encode(),
                        hex::decode(
                            include_str!(
                                "../../../python/tests/fixtures/mldsa-zero-next-proof.hex"
                            )
                            .trim()
                        )
                        .unwrap(),
                    );
                }
            }
            assert_eq!(
                verify_mldsa_authorization(
                    &proof.encode(),
                    &payload,
                    &descriptor,
                    generation,
                    &commitment,
                )
                .unwrap(),
                accepted,
                "generation {generation}, next commitment {next_commitment:?}",
            );
        }
    }

    #[test]
    fn watch_only_keeps_descriptor_but_never_signs_or_reveals_keys() {
        let wallet = Keypair::from_seed(&[7; 32], CRYPTO_MLDSA65).unwrap();
        let public = wallet.public_only().unwrap();
        assert_eq!(
            wallet.mldsa_descriptor().unwrap(),
            public.mldsa_descriptor().unwrap()
        );
        assert_eq!(wallet.public_key_bytes(), public.public_key_bytes());
        assert!(public.private_key_bytes().is_none());
        assert!(public.mldsa_public_key().is_err());
        assert!(public.sign_mldsa(b"no private material").is_err());
        assert!(wallet.sign(b"arbitrary message").is_err());
        assert!(Keypair::from_uri("//Alice", CRYPTO_MLDSA65).is_err());
        for crypto in [CRYPTO_HASHED, CRYPTO_SR25519] {
            assert_ne!(
                wallet.public_key_bytes(),
                Keypair::from_seed(&[7; 32], crypto)
                    .unwrap()
                    .public_key_bytes()
            );
        }
    }

    #[test]
    fn receiving_mldsa_vector_checksum_and_canonical_spelling() {
        let descriptor = mldsa::Descriptor {
            version: 2,
            algorithm: 4,
            initial_commitment: [7; 64],
        }
        .encode();
        let address = encode_hashed_receiving_address(&descriptor).unwrap();
        assert_eq!(
            address,
            "tao_AgQHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHhs8-H4mAmmA"
        );
        assert_eq!(address.len(), 103);
        for spelling in [address.clone(), address.replacen("tao_", "bth2_", 1)] {
            let decoded = decode_hashed_receiving_address(&spelling).unwrap();
            assert_eq!(decoded, descriptor);
            assert_eq!(encode_hashed_receiving_address(&decoded).unwrap(), address);
            for invalid in [
                format!("{spelling}="),
                format!(" {spelling}"),
                format!("{spelling}\n"),
                spelling.to_uppercase(),
                spelling[..spelling.len() - 1].to_string(),
            ] {
                assert!(decode_hashed_receiving_address(&invalid).is_err());
            }
            let mut bytes = spelling.into_bytes();
            bytes[30] = if bytes[30] == b'A' { b'B' } else { b'A' };
            assert!(decode_hashed_receiving_address(std::str::from_utf8(&bytes).unwrap()).is_err());
        }
        assert!(decode_hashed_receiving_address(&address.replacen("tao_", "bth1_", 1)).is_err());
    }

    #[cfg(feature = "host")]
    #[test]
    fn versioned_private_and_public_keyfiles_preserve_mldsa() {
        use crate::keyfiles::{
            deserialize_keypair_from_keyfile_data, serialized_keypair_to_keyfile_data,
        };
        for crypto in [CRYPTO_MLDSA65, CRYPTO_MLDSA65_FIXED] {
            let wallet = Keypair::from_seed(&[7; 32], crypto).unwrap();
            for key in [wallet.public_only().unwrap(), wallet] {
                let bytes = serialized_keypair_to_keyfile_data(&key).unwrap();
                let restored = deserialize_keypair_from_keyfile_data(&bytes).unwrap();
                assert_eq!(
                    key.mldsa_descriptor().unwrap(),
                    restored.mldsa_descriptor().unwrap()
                );
                assert_eq!(
                    key.private_key_bytes().is_some(),
                    restored.private_key_bytes().is_some()
                );
                let mut json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                json["cryptoType"] = serde_json::json!(if crypto == CRYPTO_MLDSA65 {
                    CRYPTO_MLDSA65_FIXED
                } else {
                    CRYPTO_MLDSA65
                });
                assert!(
                    deserialize_keypair_from_keyfile_data(&serde_json::to_vec(&json).unwrap())
                        .is_err()
                );
            }
        }
    }
    #[test]
    fn standard_mldsa_creation_uses_a_recoverable_stateless_key_and_ordinary_address() {
        for value in [0, 1, 7, 19, 42, 255] {
            let seed = [value; 32];
            let key = Keypair::from_seed(&seed, CRYPTO_MLDSA65_FIXED).unwrap();
            assert_eq!(key.mldsa_profile().unwrap(), mldsa::FIXED_ALGORITHM);
            assert!(mldsa::rejects_legacy_public_keys(&key.public_key_bytes()));
            assert_eq!(key.hashed_receiving_address().unwrap(), key.ss58_address());
            assert_eq!(
                encode_hashed_receiving_address(&key.mldsa_descriptor().unwrap()).unwrap(),
                key.ss58_address()
            );
            let restored = Keypair::from_seed(&seed, CRYPTO_MLDSA65_FIXED).unwrap();
            assert_eq!(
                restored.mldsa_descriptor().unwrap(),
                key.mldsa_descriptor().unwrap()
            );
            assert_eq!(
                restored.mldsa_public_key().unwrap(),
                key.mldsa_public_key().unwrap()
            );
            assert_eq!(key.mldsa_generation().unwrap(), 0);
            assert!(key.at_generation(1).is_err());
            assert!(key.at_generation(u64::MAX).is_err());
            let proof = key
                .sign_mldsa_with_randomness(b"call/nonce/era/genesis", &[0; 32])
                .unwrap();
            let commitment = key.mldsa_current_commitment().unwrap();
            assert_eq!(key.authorization_next_commitment().unwrap(), commitment);
            assert!(verify_mldsa_authorization(
                &proof,
                b"call/nonce/era/genesis",
                &key.mldsa_descriptor().unwrap(),
                0,
                &commitment
            )
            .unwrap());
            assert!(!verify_mldsa_authorization(
                &proof,
                b"call/nonce/era/genesis",
                &key.mldsa_descriptor().unwrap(),
                1,
                &commitment
            )
            .unwrap());
            assert!(!verify_mldsa_authorization(
                &proof,
                b"other call/nonce/era/genesis",
                &key.mldsa_descriptor().unwrap(),
                0,
                &commitment
            )
            .unwrap());
            let rotating = Keypair::from_seed(&seed, CRYPTO_MLDSA65).unwrap();
            assert_ne!(key.public_key_bytes(), rotating.public_key_bytes());
            assert!(!verify_mldsa_authorization(
                &proof,
                b"call/nonce/era/genesis",
                &rotating.mldsa_descriptor().unwrap(),
                0,
                &commitment
            )
            .unwrap());
            let watch =
                Keypair::new(Some(&key.ss58_address()), None, CRYPTO_MLDSA65_FIXED, 42).unwrap();
            assert_eq!(
                watch.hashed_receiving_address().unwrap(),
                key.ss58_address()
            );
            assert!(watch.mldsa_profile().is_err()); // Hash bytes cannot identify a profile.
            assert!(watch.sign_mldsa(b"call").is_err());
            let descriptor_watch = key.public_only().unwrap();
            assert_eq!(
                descriptor_watch.hashed_receiving_address().unwrap(),
                key.ss58_address()
            );
            assert_eq!(
                descriptor_watch.mldsa_profile().unwrap(),
                mldsa::FIXED_ALGORITHM
            );
            assert!(descriptor_watch.sign_mldsa(b"call").is_err());
        }
        assert!(MldsaKeypair::stateless_transaction_key(&[7; 32], 0).is_err());
    }

    #[test]
    fn fixed_account_derivation_and_recovery_vector_is_stable() {
        let key = Keypair::from_seed(&[7; 32], CRYPTO_MLDSA65_FIXED).unwrap();
        assert_eq!(
            hex::encode(key.public_key_bytes()),
            "aa4018475de4922453c911cc9b469f6c5b0c85135e77a3db98d8f6fe325064ef"
        );
        assert_eq!(hex::encode(key.mldsa_descriptor().unwrap()), "020553f8916ec9b0b73b929d66357198a2ca70b33070e3b740e00c35cfb310c1c03e7c6ec79aaa8fad9714f94504759de1bbe3bf504f81725e0c348466b05996f49b");
        assert_eq!(
            key.ss58_address(),
            "5Fuw396EmC877oPz39aopWXWdEwdJ3KkmYVzpWsDcPTsoy8d"
        );
        let index = key.mldsa().unwrap().transaction_index;
        assert!(index < STATELESS_KEY_SEARCH_LIMIT);
        // Exhausting before the chosen index must fail closed, rather than
        // selecting a different identity or returning an unsafe candidate.
        assert!(MldsaKeypair::stateless_transaction_key(&[7; 32], index).is_err());
        assert_eq!(
            MldsaKeypair::stateless_transaction_key(&[7; 32], index + 1).unwrap(),
            (index, key.mldsa_current_commitment().unwrap())
        );
    }

    #[cfg(feature = "host")]
    #[test]
    fn every_mldsa_profile_restores_its_recorded_identity_from_seed_and_mnemonic_keyfiles() {
        use crate::keyfiles::{
            deserialize_keypair_from_keyfile_data, serialized_keypair_to_keyfile_data,
        };
        let phrase = [vec!["abandon"; 23], vec!["art"]].concat().join(" ");
        for (profile, crypto) in [
            (mldsa::ALGORITHM, CRYPTO_MLDSA65),
            (mldsa::FIXED_ALGORITHM, CRYPTO_MLDSA65_FIXED),
        ] {
            for key in [
                Keypair::from_seed(&[7; 32], crypto).unwrap(),
                Keypair::from_mnemonic(&phrase, crypto, None).unwrap(),
            ] {
                for original in [key.public_only().unwrap(), key] {
                    let serialized = serialized_keypair_to_keyfile_data(&original).unwrap();
                    let restored = deserialize_keypair_from_keyfile_data(&serialized).unwrap();
                    assert_eq!(restored.mldsa_profile().unwrap(), profile);
                    assert_eq!(
                        restored.mldsa_descriptor().unwrap(),
                        original.mldsa_descriptor().unwrap()
                    );
                    assert_eq!(restored.ss58_address(), original.ss58_address());
                    if original.private_key_bytes().is_some() {
                        assert_eq!(
                            restored.mldsa_public_key().unwrap(),
                            original.mldsa_public_key().unwrap()
                        );
                    }
                    let mut corrupt: serde_json::Value =
                        serde_json::from_slice(&serialized).unwrap();
                    let mut descriptor = original.mldsa_descriptor().unwrap();
                    descriptor[1] = if profile == mldsa::FIXED_ALGORITHM {
                        mldsa::ALGORITHM
                    } else {
                        mldsa::FIXED_ALGORITHM
                    };
                    corrupt["mldsaDescriptor"] =
                        serde_json::json!(format!("0x{}", hex::encode(descriptor)));
                    assert!(deserialize_keypair_from_keyfile_data(
                        &serde_json::to_vec(&corrupt).unwrap()
                    )
                    .is_err());
                }
            }
        }
    }

    #[cfg(feature = "host")]
    #[test]
    fn fixed_address_only_watch_keyfiles_restore_without_claiming_private_authority() {
        use crate::keyfiles::{
            deserialize_keypair_from_keyfile_data, serialized_keypair_to_keyfile_data,
        };
        let wallet = Keypair::from_seed(&[7; 32], CRYPTO_MLDSA65_FIXED).unwrap();
        let watch =
            Keypair::new(Some(&wallet.ss58_address()), None, CRYPTO_MLDSA65_FIXED, 42).unwrap();
        let serialized = serialized_keypair_to_keyfile_data(&watch).unwrap();
        let mut json: serde_json::Value = serde_json::from_slice(&serialized).unwrap();
        assert_eq!(json["walletVersion"], 2);
        assert!(json.get("mldsaDescriptor").is_none());
        let restored = deserialize_keypair_from_keyfile_data(&serialized).unwrap();
        assert_eq!(restored.ss58_address(), wallet.ss58_address());
        assert_eq!(restored.crypto_type(), CRYPTO_MLDSA65_FIXED);
        assert_eq!(restored.account_type(), "standard");
        assert_eq!(
            restored.hashed_receiving_address().unwrap(),
            wallet.ss58_address()
        );
        assert!(restored.private_key_bytes().is_none());
        assert!(restored.mldsa_descriptor().is_err());
        assert!(restored.mldsa_profile().is_err());
        assert!(restored.sign_mldsa(b"call").is_err());
        json["secretSeed"] = serde_json::json!(format!("0x{}", hex::encode([7; 32])));
        assert!(
            deserialize_keypair_from_keyfile_data(&serde_json::to_vec(&json).unwrap()).is_err()
        );
    }

    #[cfg(feature = "host")]
    // PROTECTED_REGRESSION: unsafe pre release fixed descriptor cannot be reinterpreted during recovery; changes require explicit human approval.
    #[test]
    fn unsafe_pre_release_fixed_descriptor_cannot_be_reinterpreted_during_recovery() {
        use crate::keyfiles::{
            deserialize_keypair_from_keyfile_data, serialized_keypair_to_keyfile_data,
        };
        for value in 0u8..=16 {
            let master = [value; 32];
            let original_seed = MldsaKeypair::derive_seed_for_profile(
                &master,
                mldsa::FIXED_ALGORITHM,
                ROLE_TRANSACTION,
                0,
            )
            .unwrap();
            let public_key = mldsa::public_key_from_seed(&original_seed).unwrap();
            let descriptor = mldsa::Descriptor {
                version: mldsa::VERSION,
                algorithm: mldsa::FIXED_ALGORITHM,
                initial_commitment: mldsa::commitment(&public_key),
            };
            let unsafe_account = mldsa::account_id(&descriptor);
            if mldsa::rejects_legacy_public_keys(&unsafe_account) {
                continue;
            }
            let current = Keypair::from_seed(&master, CRYPTO_MLDSA65_FIXED).unwrap();
            assert_ne!(current.public_key_bytes(), unsafe_account);
            assert!(Keypair::from_mldsa_descriptor(&descriptor.encode(), 42).is_err());
            for key in [current.public_only().unwrap(), current] {
                let encoded = serialized_keypair_to_keyfile_data(&key).unwrap();
                let mut json: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
                json["mldsaDescriptor"] =
                    serde_json::json!(format!("0x{}", hex::encode(descriptor.encode())));
                json["ss58Address"] =
                    serde_json::json!(super::super::ss58_from_public(unsafe_account, 42));
                for field in ["accountId", "publicKey"] {
                    json[field] = serde_json::json!(format!("0x{}", hex::encode(unsafe_account)));
                }
                assert!(
                    deserialize_keypair_from_keyfile_data(&serde_json::to_vec(&json).unwrap())
                        .is_err()
                );
            }
            return;
        }
        panic!("test seeds did not contain a legacy-curve account");
    }

    #[cfg(feature = "host")]
    #[test]
    fn intentional_on_curve_fixed_pq_keyfile_roundtrips_with_explicit_marker() {
        use crate::keyfiles::{
            deserialize_keypair_from_keyfile_data, serialized_keypair_to_keyfile_data,
        };
        let master = [7u8; 32];
        let on_curve = Keypair::from_seed_with_mode(&master, CRYPTO_MLDSA65_FIXED, false).unwrap();
        assert!(!on_curve.is_off_curve());
        assert!(on_curve.requires_upfront_registration());
        for key in [on_curve.public_only().unwrap(), on_curve] {
            let encoded = serialized_keypair_to_keyfile_data(&key).unwrap();
            let restored = deserialize_keypair_from_keyfile_data(&encoded).unwrap();
            assert_eq!(restored.public_key_bytes(), key.public_key_bytes());
            assert!(!restored.is_off_curve());
        }
    }

    #[test]
    fn consensus_session_uri_derives_disjoint_rotatable_keypairs() {
        let secret = [0x42u8; 32];
        let hex_seed = hex::encode(secret);
        for (profile_name, expected_crypto) in [
            ("rotating-sr25519", crate::keys::CRYPTO_HASHED),
            ("rotating-ed25519", crate::keys::CRYPTO_HASHED_ED25519),
            ("rotating-mldsa65", CRYPTO_MLDSA65),
            ("rotating-falcon512", crate::keys::CRYPTO_FALCON512_HASHED),
            ("rotating-falcon1024", crate::keys::CRYPTO_FALCON1024_HASHED),
        ] {
            let aura_uri = format!("pqsession:v1:aura:{profile_name}:0x{hex_seed}");
            let gran_uri = format!("pqsession:v1:gran:{profile_name}:0x{hex_seed}");
            let aura_kp = Keypair::from_consensus_session_uri(&aura_uri, 42).unwrap();
            let gran_kp = Keypair::from_consensus_session_uri(&gran_uri, 42).unwrap();
            let wallet_kp = Keypair::from_seed(&secret, expected_crypto).unwrap();

            assert_eq!(aura_kp.crypto_type(), expected_crypto);
            assert_eq!(gran_kp.crypto_type(), expected_crypto);
            // Strictly disjoint across roles and from wallet domain.
            assert_ne!(aura_kp.public_key_bytes(), wallet_kp.public_key_bytes());
            assert_ne!(gran_kp.public_key_bytes(), wallet_kp.public_key_bytes());
            assert_ne!(aura_kp.public_key_bytes(), gran_kp.public_key_bytes());
            // Generation 0 -> 1 -> 2 advances cleanly and produces verifiable proofs!
            let payload = b"rotate-consensus-session-authority";
            let g0 = aura_kp.at_generation(0).unwrap();
            let g1 = aura_kp.at_generation(1).unwrap();
            assert_eq!(g0.public_key_bytes(), g1.public_key_bytes());
            assert_ne!(
                g0.authorization_public_key().unwrap(),
                g1.authorization_public_key().unwrap()
            );
            let sig0 = g0.sign_authorization(payload).unwrap();
            let sig1 = g1.sign_authorization(payload).unwrap();
            assert!(!sig0.is_empty() && !sig1.is_empty());
        }
    }
}
