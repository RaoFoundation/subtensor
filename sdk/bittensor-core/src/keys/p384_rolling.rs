//! Deterministic, rolling P-384 account keys. Only the seed and an optional cached
//! index are needed on the wallet host; every current index is recoverable on-chain.

use crate::error::CoreError;
use blake2::{
    digest::consts::{U32, U64},
    Blake2b, Digest,
};
use p384::{
    ecdsa::{signature::hazmat::PrehashSigner, Signature, SigningKey, VerifyingKey},
    elliptic_curve::{bigint::U384, scalar::IsHigh, sec1::ToSec1Point, Curve},
    SecretKey,
};
use sha2_p384::{Digest as _, Sha384};
use zeroize::{Zeroize, Zeroizing};

pub const KEY_ALG_P384_ROLLING: u8 = 0;
pub const KEY_ALG_ML_DSA_65: u8 = 1;
pub const KEY_COMMITMENT_DOMAIN: &[u8] = b"bittensor/pq-keys/commitment/v1";
pub const P384_DERIVATION_DOMAIN: &[u8] = b"bittensor/p384-rolling/v1";
pub const P384_TRANSACTION_DOMAIN: &[u8] = b"bittensor/p384-rolling/v1/transaction";

pub const DEFAULT_RECOVERY_SCAN_LIMIT: u32 = 1024;

fn error(message: impl Into<String>) -> CoreError {
    CoreError::Crypto(message.into())
}

pub fn commitment_hash(alg: u8, public: &[u8]) -> [u8; 32] {
    let mut h = Blake2b::<U32>::new();
    h.update(KEY_COMMITMENT_DOMAIN);
    h.update([alg]);
    h.update(public);
    h.finalize().into()
}

/// A 48-byte secret reduced modulo the P-384 order, with rejection of zero.
/// The retry counter handles the vanishingly unlikely zero scalar without a host RNG.
pub fn derive_scalar(seed: &[u8], index: u32) -> SecretKey {
    for counter in 0u32.. {
        let mut h = Blake2b::<U64>::new();
        h.update(seed);
        h.update(P384_DERIVATION_DOMAIN);
        h.update(index.to_le_bytes());
        h.update(counter.to_le_bytes());
        let digest = h.finalize();
        let scalar = U384::from_be_slice(&digest[..48]) % *p384::NistP384::ORDER;
        if bool::from(!scalar.is_zero()) {
            let mut bytes = Zeroizing::new([0u8; 48]);
            bytes.copy_from_slice(&scalar.to_be_bytes());
            // A nonzero integer reduced modulo the curve order is a valid scalar.
            if let Ok(secret) = SecretKey::from_slice(bytes.as_slice()) {
                return secret;
            }
        }
    }
    unreachable!()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct P384RollingSignature {
    pub pubkey: [u8; 49],
    pub sig: [u8; 96],
    pub next: [u8; 32],
}

#[derive(Clone)]
pub struct P384RollingKeypair {
    secret: SecretKey,
    pub index: u32,
    public: [u8; 49],
}

impl P384RollingKeypair {
    pub fn from_seed(seed: &[u8], index: u32) -> Self {
        let secret = derive_scalar(seed, index);
        let encoded = secret.public_key().to_sec1_point(true);
        let mut public = [0u8; 49];
        let compressed = encoded.as_bytes();
        debug_assert_eq!(compressed.len(), public.len());
        public.copy_from_slice(compressed);
        Self {
            secret,
            index,
            public,
        }
    }

    pub fn from_mini_secret(mini_secret: &[u8; 32], index: u32) -> Self {
        Self::from_seed(mini_secret, index)
    }

    pub fn public_key(&self) -> [u8; 49] {
        self.public
    }
    pub fn commitment(&self) -> [u8; 32] {
        commitment_hash(KEY_ALG_P384_ROLLING, &self.public)
    }

    pub fn recover(
        seed: &[u8],
        expected_commitment: [u8; 32],
        scan_limit: u32,
    ) -> Result<Self, CoreError> {
        (0..scan_limit)
            .map(|index| Self::from_seed(seed, index))
            .find(|key| key.commitment() == expected_commitment)
            .ok_or_else(|| {
                error(format!(
                    "P-384 commitment not found in recovery scan 0..{scan_limit}; increase the scan bound or restore the seed"
                ))
            })
    }

    pub fn sign_next(
        &self,
        seed: &[u8],
        payload: &[u8],
    ) -> Result<P384RollingSignature, CoreError> {
        let index = self
            .index
            .checked_add(1)
            .ok_or_else(|| error("rolling key index exhausted"))?;
        let next = Self::from_seed(seed, index);
        let mut message = Vec::with_capacity(P384_TRANSACTION_DOMAIN.len() + payload.len() + 32);
        message.extend_from_slice(P384_TRANSACTION_DOMAIN);
        message.extend_from_slice(payload);
        message.extend_from_slice(&next.commitment());
        let digest = Sha384::digest(message);
        let signature: Signature = <SigningKey as PrehashSigner<Signature>>::sign_prehash(
            &SigningKey::from(&self.secret),
            &digest,
        )
        .map_err(|_| error("P-384 signing failed"))?;
        let signature = signature.normalize_s();
        Ok(P384RollingSignature {
            pubkey: self.public,
            sig: signature.to_bytes().into(),
            next: next.commitment(),
        })
    }

    pub fn encoded_extrinsic_delta() -> usize {
        // Variant 4 + compressed key + r||s + next versus variant 1 + sr25519 signature.
        1 + 49 + 96 + 32 - (1 + 64)
    }
}

pub fn verify_signature(
    public: &[u8; 49],
    signature: &[u8; 96],
    payload: &[u8],
    next: &[u8; 32],
) -> bool {
    let Ok(signature) = Signature::from_slice(signature) else {
        return false;
    };
    if signature.s().is_high().into() {
        return false;
    }
    let Ok(key) = VerifyingKey::from_sec1_bytes(public) else {
        return false;
    };
    let mut message = P384_TRANSACTION_DOMAIN.to_vec();
    message.extend_from_slice(payload);
    message.extend_from_slice(next);
    let digest = Sha384::digest(message);
    p384::ecdsa::signature::hazmat::PrehashVerifier::verify_prehash(&key, &digest, &signature)
        .is_ok()
}

impl Drop for P384RollingKeypair {
    fn drop(&mut self) {
        self.public.zeroize();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn derivation_and_recovery_vectors() {
        let key0 = P384RollingKeypair::from_seed(&[1; 32], 0);
        let key1 = P384RollingKeypair::from_seed(&[1; 32], 1);
        assert_eq!(
            hex::encode(key0.public),
            "029102835d7ee79a96551766de087c754385acdcc917aad22b5e7ec140455a89f92570cf5449360b9c7db6f5932da93792"
        );
        assert_eq!(
            key0.commitment(),
            pallet_pq_keys::key_commitment(pallet_pq_keys::KeyAlg::P384Rolling, &key0.public)
                .hash
                .0
        );
        assert_ne!(key0.public, key1.public);
        let recovered = P384RollingKeypair::recover(&[1; 32], key1.commitment(), 16).unwrap();
        assert_eq!(recovered.index, 1);
        assert!(P384RollingKeypair::recover(&[1; 32], [9; 32], 2).is_err());
    }

    #[test]
    fn runtime_signature_and_tampering() {
        let seed = [7; 32];
        let key = P384RollingKeypair::from_seed(&seed, 0);
        let signed = key.sign_next(&seed, b"full payload").unwrap();
        assert!(pallet_pq_keys::verify_p384_rolling(
            &signed.pubkey,
            &signed.sig,
            b"full payload",
            &sp_core::H256(signed.next)
        ));
        assert!(!verify_signature(
            &signed.pubkey,
            &signed.sig,
            b"wrong",
            &signed.next
        ));
        let mut swapped = signed.next;
        swapped[0] ^= 1;
        assert!(!pallet_pq_keys::verify_p384_rolling(
            &signed.pubkey,
            &signed.sig,
            b"full payload",
            &sp_core::H256(swapped)
        ));
        assert_eq!(P384RollingKeypair::encoded_extrinsic_delta(), 113);
    }
}
