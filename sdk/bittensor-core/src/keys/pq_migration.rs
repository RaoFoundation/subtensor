//! PQ migration keys authorize an existing classical account, not a new PQ account.
//! This deliberately reuses HashedAccounts' low-level ML-DSA-65 implementation
//! without using its rotating account descriptor or signature envelope.

use bip39::Mnemonic;
use blake2::{digest::consts::U32, Blake2b, Digest};
use rand_core::{OsRng, RngCore};
use subtensor_hashed::mldsa;
use zeroize::Zeroizing;

use crate::error::CoreError;

pub const PQ_TRANSACTION_CONTEXT: &[u8] = b"bittensor/pq-keys/v1/transaction";
/// Runtime `SubtensorSignature::PqMlDsa65` variant index.
pub const PQ_MIGRATION_SIGNATURE_VERSION: u8 = 3;
/// This is a wire-signature version, not a HashedAccounts wallet crypto type.
pub const CRYPTO_PQ_MIGRATION: u8 = PQ_MIGRATION_SIGNATURE_VERSION;
const DERIVATION_DOMAIN: &[u8] = b"bittensor/ml-dsa-65";
pub const PQ_PUBLIC_KEY_LEN: usize = mldsa::PUBLIC_KEY_LEN;
pub const PQ_SIGNATURE_LEN: usize = mldsa::SIGNATURE_LEN;

fn crypto_err(message: impl Into<String>) -> CoreError {
    CoreError::Crypto(message.into())
}

/// Derive the FIPS 204 ξ input from a Substrate mini secret or raw 32-byte seed.
pub fn derive_pq_seed(mini_secret: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Blake2b::<U32>::new();
    hasher.update(mini_secret);
    hasher.update(DERIVATION_DOMAIN);
    hasher.finalize().into()
}

/// Recover a mini secret using the runtime's exact entropy/PBKDF2 convention.
pub fn mini_secret_from_mnemonic(
    mnemonic: &str,
    password: Option<&str>,
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    let parsed = Mnemonic::parse_normalized(mnemonic)
        .map_err(|error| crypto_err(format!("invalid mnemonic: {error}")))?;
    let (entropy, len) = parsed.to_entropy_array();
    let secret = substrate_bip39::mini_secret_from_entropy(
        entropy
            .get(..len)
            .ok_or_else(|| crypto_err("invalid mnemonic entropy"))?,
        password.unwrap_or(""),
    )
    .map_err(|error| crypto_err(format!("invalid mnemonic: {error:?}")))?;
    Ok(Zeroizing::new(*secret.as_bytes()))
}

/// An ML-DSA-65 migration key. Its transaction address is the original bound
/// AccountId32, never a hash or descriptor derived from the PQ public key.
#[derive(Clone)]
pub struct PqMigrationKeypair {
    seed: Zeroizing<[u8; 32]>,
    public: mldsa::PublicKeyBytes,
}

impl PqMigrationKeypair {
    /// Generate an independent PQ secret for derived or hardware-backed EC keys.
    /// This secret is not recoverable from the source account's mnemonic.
    pub fn generate() -> Result<Self, CoreError> {
        let mut seed = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(seed.as_mut())
            .map_err(|_| crypto_err("PQ key generation randomness unavailable"))?;
        Self::from_pq_seed(*seed)
    }

    pub fn from_mini_secret(mini_secret: &[u8; 32]) -> Result<Self, CoreError> {
        let seed = Zeroizing::new(derive_pq_seed(mini_secret));
        let public = mldsa::public_key_from_seed(&seed).map_err(crypto_err)?;
        Ok(Self { seed, public })
    }

    /// Preserve ξ when moving between Rust keyfile/signer surfaces. This is
    /// not a public derivation API: callers should normally use mini secrets.
    #[doc(hidden)]
    pub fn from_pq_seed(seed: [u8; 32]) -> Result<Self, CoreError> {
        let seed = Zeroizing::new(seed);
        let public = mldsa::public_key_from_seed(&seed).map_err(crypto_err)?;
        Ok(Self { seed, public })
    }

    #[doc(hidden)]
    pub fn pq_seed_bytes(&self) -> [u8; 32] {
        *self.seed
    }

    pub fn from_mnemonic(mnemonic: &str, password: Option<&str>) -> Result<Self, CoreError> {
        Self::from_mini_secret(&mini_secret_from_mnemonic(mnemonic, password)? as &[u8; 32])
    }

    pub fn public_key(&self) -> &mldsa::PublicKeyBytes {
        &self.public
    }

    pub fn sign_ec_binding(
        &self,
        genesis_hash: [u8; 32],
        account: [u8; 32],
    ) -> Result<mldsa::SignatureBytes, CoreError> {
        let mut randomness = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(randomness.as_mut())
            .map_err(|_| crypto_err("PQ signing randomness unavailable"))?;
        sign_ec_binding_with_randomness(self, genesis_hash, account, &randomness)
    }

    /// Sign the complete `(call, extensions, implicit)` encoding without hashing
    /// payloads over 256 bytes. The caller provides the original bound address.
    pub fn sign_for_address(
        &self,
        address: [u8; 32],
        payload: &[u8],
    ) -> Result<PqMigrationSignature, CoreError> {
        let mut random = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(random.as_mut())
            .map_err(|_| crypto_err("PQ signing randomness unavailable"))?;
        self.sign_for_address_with_randomness(address, payload, &random)
    }

    pub fn sign_for_address_with_commitment_reveal(
        &self,
        address: [u8; 32],
        payload: &[u8],
    ) -> Result<Vec<u8>, CoreError> {
        let mut random = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(random.as_mut())
            .map_err(|_| crypto_err("PQ signing randomness unavailable"))?;
        let signature = mldsa::sign_message(&self.seed, payload, PQ_TRANSACTION_CONTEXT, &random)
            .map_err(crypto_err)?;
        let mut encoded = address.to_vec();
        codec::Encode::encode_to(
            &sp_core::bounded_vec::BoundedVec::<u8, sp_core::ConstU32<1952>>::try_from(
                self.public.to_vec(),
            )
            .map_err(|_| crypto_err("ML-DSA public key length"))?,
            &mut encoded,
        );
        codec::Encode::encode_to(
            &sp_core::bounded_vec::BoundedVec::<u8, sp_core::ConstU32<3309>>::try_from(
                signature.to_vec(),
            )
            .map_err(|_| crypto_err("ML-DSA signature length"))?,
            &mut encoded,
        );
        Ok(encoded)
    }

    pub fn sign_for_address_with_randomness(
        &self,
        address: [u8; 32],
        payload: &[u8],
        randomness: &[u8; 32],
    ) -> Result<PqMigrationSignature, CoreError> {
        let sig = mldsa::sign_message(&self.seed, payload, PQ_TRANSACTION_CONTEXT, randomness)
            .map_err(crypto_err)?;
        Ok(PqMigrationSignature {
            signer: address,
            sig,
        })
    }
}

/// Exact PQ signature fields; SCALE adds variant byte 3 and the bounded-vec
/// length prefix when the runtime signature enum is encoded by the codec.
#[derive(codec::Encode)]
pub struct PqMigrationSignature {
    pub signer: [u8; 32],
    pub sig: mldsa::SignatureBytes,
}

pub fn verify_pq_transaction(
    public: &mldsa::PublicKeyBytes,
    payload: &[u8],
    signature: &mldsa::SignatureBytes,
) -> bool {
    mldsa::verify_message(public, payload, PQ_TRANSACTION_CONTEXT, signature)
}

/// Sign the pallet's exact pre-freeze EC binding payload.
pub fn sign_ec_binding_with_randomness(
    key: &PqMigrationKeypair,
    genesis_hash: [u8; 32],
    account: [u8; 32],
    randomness: &[u8; 32],
) -> Result<mldsa::SignatureBytes, CoreError> {
    use codec::Encode;
    let payload = (
        sp_core::H256(genesis_hash),
        sp_core::crypto::AccountId32::new(account),
        b"bittensor/pq-bind",
    )
        .encode();
    mldsa::sign_message(&key.seed, &payload, PQ_TRANSACTION_CONTEXT, randomness).map_err(crypto_err)
}

/// Verify the pallet's exact pre-freeze EC binding payload.
pub fn verify_ec_binding(
    public: &mldsa::PublicKeyBytes,
    genesis_hash: [u8; 32],
    account: [u8; 32],
    signature: &mldsa::SignatureBytes,
) -> bool {
    use codec::Encode;
    let payload = (
        sp_core::H256(genesis_hash),
        sp_core::crypto::AccountId32::new(account),
        b"bittensor/pq-bind",
    )
        .encode();
    mldsa::verify_message(public, &payload, PQ_TRANSACTION_CONTEXT, signature)
}

#[cfg(feature = "host")]
pub fn pq_keyfile_data(
    key: &PqMigrationKeypair,
    address: [u8; 32],
    ss58_format: u16,
) -> Result<Vec<u8>, CoreError> {
    // Store only the derived seed; the source mini secret is never serialized.
    let value = serde_json::json!({
        "accountId": format!("0x{}", hex::encode(address)),
        "ss58Address": super::ss58_from_public(address, ss58_format),
        "pqPublicKey": format!("0x{}", hex::encode(key.public)),
        "secretSeed": format!("0x{}", hex::encode(key.seed.as_slice())),
        "cryptoType": super::CRYPTO_SR25519,
        "keyType": "pqMigrationMlDsa65",
        "version": 1,
    });
    serde_json::to_vec(&value).map_err(|error| CoreError::Keyfile(error.to_string()))
}

#[cfg(feature = "host")]
pub fn pq_keypair_from_keyfile_data(
    data: &[u8],
    expected_address: Option<[u8; 32]>,
) -> Result<(PqMigrationKeypair, [u8; 32]), CoreError> {
    let value: serde_json::Value = serde_json::from_slice(data)
        .map_err(|error| CoreError::Keyfile(format!("invalid PQ keyfile: {error}")))?;
    let invalid = || CoreError::Keyfile("invalid PQ migration keyfile".into());
    if value.get("keyType").and_then(|v| v.as_str()) != Some("pqMigrationMlDsa65")
        || value.get("version").and_then(|v| v.as_u64()) != Some(1)
        || value.get("cryptoType").and_then(|v| v.as_u64())
            != Some(u64::from(super::CRYPTO_SR25519))
    {
        return Err(invalid());
    }
    let decode = |field: &str| -> Result<Vec<u8>, CoreError> {
        let encoded = value
            .get(field)
            .and_then(|v| v.as_str())
            .ok_or_else(invalid)?;
        hex::decode(encoded.trim_start_matches("0x")).map_err(|_| invalid())
    };
    let address: [u8; 32] = decode("accountId")?
        .as_slice()
        .try_into()
        .map_err(|_| invalid())?;
    if expected_address.is_some_and(|expected| expected != address) {
        return Err(CoreError::Keyfile(
            "PQ keyfile does not match the requested bound address".into(),
        ));
    }
    let public: mldsa::PublicKeyBytes = decode("pqPublicKey")?
        .as_slice()
        .try_into()
        .map_err(|_| invalid())?;
    let seed = Zeroizing::new(
        <[u8; 32]>::try_from(decode("secretSeed")?.as_slice()).map_err(|_| invalid())?,
    );
    if mldsa::public_key_from_seed(&seed).map_err(crypto_err)? != public {
        return Err(CoreError::Keyfile(
            "PQ keyfile public key does not match its secret seed".into(),
        ));
    }
    if value.get("ss58Address").and_then(|v| v.as_str())
        != Some(super::ss58_from_public(address, super::DEFAULT_SS58_FORMAT).as_str())
        && value.get("ss58Address").is_some()
    {
        // Address bytes are canonical; SS58 prefixes may differ by network.
        let stored = value
            .get("ss58Address")
            .and_then(|v| v.as_str())
            .ok_or_else(invalid)?;
        if super::public_key_from_ss58(stored)? != address {
            return Err(CoreError::Keyfile("PQ keyfile address mismatch".into()));
        }
    }
    Ok((PqMigrationKeypair { seed, public }, address))
}

#[cfg(all(test, feature = "host"))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::keyfiles::{decrypt_keyfile_data, encrypt_keyfile_data};

    const MNEMONIC: &str = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";

    #[test]
    fn derivation_matches_pallet_vectors() {
        let mini: [u8; 32] =
            hex::decode("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e")
                .unwrap()
                .try_into()
                .unwrap();
        assert_eq!(
            derive_pq_seed(&mini),
            hex::decode("4e479e6b37baf3ef10b1aa20a92969d1bbbd7a9f6de022fbbbc1af1a3ae2bdb4")
                .unwrap()
                .as_slice()
        );
        let mnemonic = PqMigrationKeypair::from_mnemonic(MNEMONIC, None).unwrap();
        let direct = PqMigrationKeypair::from_mini_secret(&mini).unwrap();
        assert_eq!(mnemonic.public_key(), direct.public_key());
        assert_eq!(
            derive_pq_seed(&[1; 32]),
            hex::decode("72a36dd3269a2d5ffe33788402856b70f747a7ee15ec22f718d460221e2f9c6b")
                .unwrap()
                .as_slice()
        );
    }

    #[test]
    fn transaction_signs_original_address_and_full_payload() {
        let key = PqMigrationKeypair::from_mini_secret(&[1; 32]).unwrap();
        let payload = vec![7; 1024];
        let signed = key
            .sign_for_address_with_randomness([9; 32], &payload, &[4; 32])
            .unwrap();
        let signer = crate::signers::PqMigrationSigner::new(key, [9; 32]);
        assert_eq!(signed.signer, signer.address());
        assert!(verify_pq_transaction(
            signer.public_key(),
            &payload,
            &signed.sig
        ));
        assert!(!verify_pq_transaction(
            signer.public_key(),
            b"shortened",
            &signed.sig
        ));
        let encoded = codec::Encode::encode(&signed);
        assert_eq!(encoded.len(), 32 + PQ_SIGNATURE_LEN);
        let reference = mldsa::sign_message(
            &derive_pq_seed(&[1; 32]),
            &payload,
            PQ_TRANSACTION_CONTEXT,
            &[4; 32],
        )
        .unwrap();
        assert_eq!(signed.sig, reference);
        let runtime_signature = subtensor_runtime_common::SubtensorSignature::PqMlDsa65 {
            signer: sp_core::crypto::AccountId32::new(signed.signer),
            sig: signed.sig.to_vec().try_into().unwrap(),
        };
        let mut expected = vec![PQ_MIGRATION_SIGNATURE_VERSION];
        expected.extend_from_slice(&signed.signer);
        expected.extend_from_slice(&codec::Encode::encode(&codec::Compact(
            PQ_SIGNATURE_LEN as u32,
        )));
        expected.extend_from_slice(&signed.sig);
        assert_eq!(codec::Encode::encode(&runtime_signature), expected);
    }

    #[test]
    fn ec_binding_matches_pallet_verification() {
        let key = PqMigrationKeypair::from_mini_secret(&[1; 32]).unwrap();
        let signature = sign_ec_binding_with_randomness(&key, [8; 32], [9; 32], &[4; 32]).unwrap();
        let payload = codec::Encode::encode(&(
            sp_core::H256([8; 32]),
            sp_core::crypto::AccountId32::new([9; 32]),
            b"bittensor/pq-bind",
        ));
        assert_eq!(payload.len(), 81);
        let mut expected = [8; 32].to_vec();
        expected.extend_from_slice(&[9; 32]);
        expected.extend_from_slice(b"bittensor/pq-bind");
        assert_eq!(payload, expected);
        assert!(pallet_pq_keys::verify_pq_signature(
            pallet_pq_keys::PqScheme::MlDsa65,
            key.public_key(),
            &signature,
            &payload
        ));
        assert!(!pallet_pq_keys::verify_pq_signature(
            pallet_pq_keys::PqScheme::MlDsa65,
            key.public_key(),
            &signature,
            b"bittensor/pq-bind".as_slice()
        ));
        assert!(verify_ec_binding(
            key.public_key(),
            [8; 32],
            [9; 32],
            &signature
        ));
        assert!(!verify_ec_binding(
            key.public_key(),
            [8; 32],
            [10; 32],
            &signature
        ));
        assert!(!verify_pq_transaction(
            key.public_key(),
            b"bittensor/pq-bind",
            &signature
        ));
    }

    #[test]
    fn generated_key_produces_pallet_verified_binding() {
        let key = PqMigrationKeypair::generate().unwrap();
        let signature = sign_ec_binding_with_randomness(&key, [8; 32], [9; 32], &[4; 32]).unwrap();
        let payload = codec::Encode::encode(&(
            sp_core::H256([8; 32]),
            sp_core::crypto::AccountId32::new([9; 32]),
            b"bittensor/pq-bind",
        ));
        assert_eq!(payload.len(), 81);
        assert!(pallet_pq_keys::verify_pq_signature(
            pallet_pq_keys::PqScheme::MlDsa65,
            key.public_key(),
            &signature,
            &payload
        ));
    }

    #[test]
    fn encrypted_pq_keyfile_round_trip() {
        let key = PqMigrationKeypair::from_mini_secret(&[2; 32]).unwrap();
        let plain = pq_keyfile_data(&key, [3; 32], 42).unwrap();
        let public: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(public["cryptoType"], crate::keys::CRYPTO_SR25519);
        let encrypted = encrypt_keyfile_data(&plain, "test password").unwrap();
        let decrypted = decrypt_keyfile_data(&encrypted, Some("test password")).unwrap();
        let (restored, address) = pq_keypair_from_keyfile_data(&decrypted, Some([3; 32])).unwrap();
        assert_eq!(address, [3; 32]);
        assert_eq!(restored.public_key(), key.public_key());
        assert!(pq_keypair_from_keyfile_data(&decrypted, Some([4; 32])).is_err());
    }
}
