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
pub const P384_TRANSITION_DOMAIN: &[u8] = b"bittensor/p384-rolling/v1/transition";
/// Runtime `SubtensorSignature::P384RollingTransition` variant index.
pub const P384_TRANSITION_SIGNATURE_VERSION: u8 = 7;

pub const DEFAULT_RECOVERY_SCAN_LIMIT: u32 = 1024;

fn error(message: impl Into<String>) -> CoreError {
    CoreError::Crypto(message.into())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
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
        let digest = Zeroizing::new(h.finalize());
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct P384TransitionSignature {
    pub pubkey: [u8; 49],
    pub sig: [u8; 96],
    pub next_alg: u8,
    pub next_hash: [u8; 32],
}

#[derive(Clone)]
pub struct P384RollingKeypair {
    seed: Zeroizing<Vec<u8>>,
    secret: SecretKey,
    index: u32,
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
            seed: Zeroizing::new(seed.to_vec()),
            secret,
            index,
            public,
        }
    }

    /// Derive a rolling keypair from an already-derived 32-byte PQ seed (as stored in
    /// encrypted PQ migration keyfiles).
    pub fn from_pq_seed(pq_seed: &[u8; 32], index: u32) -> Self {
        Self::from_seed(pq_seed, index)
    }

    /// Derive a rolling keypair from a classical 32-byte mini-secret by first deriving
    /// the canonical domain-separated PQ seed (`derive_pq_seed(mini_secret)`).
    pub fn from_mini_secret(mini_secret: &[u8; 32], index: u32) -> Self {
        let pq_seed = super::derive_pq_seed(mini_secret);
        Self::from_pq_seed(&pq_seed, index)
    }

    pub fn index(&self) -> u32 {
        self.index
    }

    pub fn public_key(&self) -> [u8; 49] {
        self.public
    }

    pub fn commitment(&self) -> [u8; 32] {
        commitment_hash(KEY_ALG_P384_ROLLING, &self.public)
    }

    pub fn next_keypair(&self) -> Result<Self, CoreError> {
        let index = self
            .index
            .checked_add(1)
            .ok_or_else(|| error("rolling key index exhausted"))?;
        Ok(Self::from_seed(self.seed.as_slice(), index))
    }

    /// Scan `max_steps` consecutive indices starting at `start_index` for a commitment match.
    pub fn recover_from(
        seed: &[u8],
        expected_commitment: [u8; 32],
        start_index: u32,
        max_steps: u32,
    ) -> Option<Self> {
        for step in 0..max_steps {
            let index = start_index.checked_add(step)?;
            let candidate = Self::from_seed(seed, index);
            if candidate.commitment() == expected_commitment {
                return Some(candidate);
            }
        }
        None
    }

    pub fn recover(
        seed: &[u8],
        expected_commitment: [u8; 32],
        scan_limit: u32,
    ) -> Result<Self, CoreError> {
        Self::recover_from(seed, expected_commitment, 0, scan_limit).ok_or_else(|| {
            error(format!(
                "P-384 commitment not found in recovery scan 0..{scan_limit}; increase the scan bound or restore the seed"
            ))
        })
    }

    /// Sign `payload` and commit to the next rolling index derived from `self`'s stored seed.
    pub fn sign_next_owned(&self, payload: &[u8]) -> Result<P384RollingSignature, CoreError> {
        let next = self.next_keypair()?;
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

    /// Sign `payload` and commit to the next rolling index, verifying that `seed`
    /// matches this keypair's stored seed so an unrelated successor cannot be committed.
    pub fn sign_next(
        &self,
        seed: &[u8],
        payload: &[u8],
    ) -> Result<P384RollingSignature, CoreError> {
        if !ct_eq(self.seed.as_slice(), seed) {
            return Err(error("seed does not match rolling keypair"));
        }
        self.sign_next_owned(payload)
    }

    /// Sign a P-384 rolling transition payload (`P384_TRANSITION_DOMAIN || payload || [next_alg] || next_hash`)
    /// to atomically transition the account commitment to `(next_alg, next_hash)`.
    pub fn sign_transition(
        &self,
        payload: &[u8],
        next_alg: u8,
        next_hash: [u8; 32],
    ) -> Result<P384TransitionSignature, CoreError> {
        if !matches!(next_alg, KEY_ALG_P384_ROLLING | KEY_ALG_ML_DSA_65) {
            return Err(error("unsupported P-384 transition commitment algorithm"));
        }
        let mut message = Vec::with_capacity(P384_TRANSITION_DOMAIN.len() + payload.len() + 1 + 32);
        message.extend_from_slice(P384_TRANSITION_DOMAIN);
        message.extend_from_slice(payload);
        message.push(next_alg);
        message.extend_from_slice(&next_hash);
        let digest = Sha384::digest(message);
        let signature: Signature = <SigningKey as PrehashSigner<Signature>>::sign_prehash(
            &SigningKey::from(&self.secret),
            &digest,
        )
        .map_err(|_| error("P-384 transition signing failed"))?;
        let signature = signature.normalize_s();
        Ok(P384TransitionSignature {
            pubkey: self.public,
            sig: signature.to_bytes().into(),
            next_alg,
            next_hash,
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

pub fn verify_transition_signature(
    public: &[u8; 49],
    signature: &[u8; 96],
    payload: &[u8],
    next_alg: u8,
    next_hash: &[u8; 32],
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
    let mut message = P384_TRANSITION_DOMAIN.to_vec();
    message.extend_from_slice(payload);
    message.push(next_alg);
    message.extend_from_slice(next_hash);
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
        assert_eq!(recovered.index(), 1);
        assert!(P384RollingKeypair::recover(&[1; 32], [9; 32], 2).is_err());

        // Offset recovery scan (#29)
        let key5 = P384RollingKeypair::from_seed(&[1; 32], 5);
        assert!(P384RollingKeypair::recover_from(&[1; 32], key5.commitment(), 0, 5).is_none());
        let recovered_from =
            P384RollingKeypair::recover_from(&[1; 32], key5.commitment(), 3, 5).unwrap();
        assert_eq!(recovered_from.index(), 5);
        assert_eq!(recovered_from.public_key(), key5.public_key());
        // Overflow near u32::MAX terminates cleanly without wrapping.
        assert!(
            P384RollingKeypair::recover_from(&[1; 32], key0.commitment(), u32::MAX, 4).is_none()
        );
    }

    #[test]
    fn from_mini_secret_matches_from_pq_seed_derivation() {
        let mini = [0x42u8; 32];
        let pq_seed = crate::keys::derive_pq_seed(&mini);
        let via_mini = P384RollingKeypair::from_mini_secret(&mini, 3);
        let via_pq_seed = P384RollingKeypair::from_pq_seed(&pq_seed, 3);
        assert_eq!(via_mini.public_key(), via_pq_seed.public_key());
        assert_eq!(via_mini.commitment(), via_pq_seed.commitment());
        assert_ne!(
            via_mini.public_key(),
            P384RollingKeypair::from_seed(&mini, 3).public_key()
        );
    }

    #[test]
    fn sign_next_rejects_mismatched_seed_and_matches_owned() {
        let seed = [7; 32];
        let other_seed = [8; 32];
        let key = P384RollingKeypair::from_seed(&seed, 0);
        assert!(key.sign_next(&other_seed, b"payload").is_err());
        let via_checked = key.sign_next(&seed, b"payload").unwrap();
        let via_owned = key.sign_next_owned(b"payload").unwrap();
        assert_eq!(via_checked.pubkey, via_owned.pubkey);
        assert_eq!(via_checked.next, via_owned.next);
        assert!(verify_signature(
            &via_owned.pubkey,
            &via_owned.sig,
            b"payload",
            &via_owned.next
        ));
    }

    #[test]
    fn transition_signature_verifies_and_is_domain_separated() {
        let seed = [9; 32];
        let key = P384RollingKeypair::from_seed(&seed, 0);
        let next_hash = [0xab; 32];
        let signed = key
            .sign_transition(b"transition payload", KEY_ALG_ML_DSA_65, next_hash)
            .unwrap();
        assert_eq!(signed.next_alg, KEY_ALG_ML_DSA_65);
        assert_eq!(signed.next_hash, next_hash);
        assert!(verify_transition_signature(
            &signed.pubkey,
            &signed.sig,
            b"transition payload",
            signed.next_alg,
            &signed.next_hash,
        ));
        // Wrong algorithm or domain separation against rolling verify fails.
        assert!(!verify_transition_signature(
            &signed.pubkey,
            &signed.sig,
            b"transition payload",
            KEY_ALG_P384_ROLLING,
            &signed.next_hash,
        ));
        assert!(!verify_signature(
            &signed.pubkey,
            &signed.sig,
            b"transition payload",
            &signed.next_hash,
        ));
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
