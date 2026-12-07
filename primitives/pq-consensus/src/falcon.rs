//! Falcon-512 and Falcon-1024 primitives for validator consensus session keys.
//!
//! Built directly on `subtensor_hashed::falcon` so `Public512::to_id32()` and
//! `Public1024::to_id32()` match the exact Bittensor wallet `AccountId32` produced by
//! `bittensor-core` and `pallet-hashed-accounts`.

use alloc::{format, string::String};
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_core::crypto::CryptoTypeId;
use subtensor_hashed::{falcon, mldsa};

#[cfg(feature = "std")]
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Keystore crypto type identifier for fixed Falcon-512 consensus keys (profile 7).
pub const CRYPTO_ID_512: CryptoTypeId = CryptoTypeId(*b"fl51");

/// Keystore crypto type identifier for rotating Falcon-512 consensus keys (profile 6).
pub const ROTATING_CRYPTO_ID_512: CryptoTypeId = CryptoTypeId(*b"rfl5");

/// Keystore crypto type identifier for fixed Falcon-1024 consensus keys (profile 9).
pub const CRYPTO_ID_1024: CryptoTypeId = CryptoTypeId(*b"fl10");

/// Keystore crypto type identifier for rotating Falcon-1024 consensus keys (profile 8).
pub const ROTATING_CRYPTO_ID_1024: CryptoTypeId = CryptoTypeId(*b"rfl0");

/// Falcon-512 public key length in bytes.
pub const PUBLIC_KEY_LEN_512: usize = falcon::PUBLIC_KEY_LEN_512;

/// Falcon-512 signature length in bytes.
pub const SIGNATURE_LEN_512: usize = falcon::SIGNATURE_LEN_512;

/// Falcon-1024 public key length in bytes.
pub const PUBLIC_KEY_LEN_1024: usize = falcon::PUBLIC_KEY_LEN_1024;

/// Falcon-1024 signature length in bytes.
pub const SIGNATURE_LEN_1024: usize = falcon::SIGNATURE_LEN_1024;

/// Falcon key-generation seed length in bytes.
pub const SEED_LEN: usize = 32;

/// Domain-separated Falcon signing context for validator consensus signatures.
/// Disjoint from transaction signing contexts (`bittensor/falcon/v1/tx`).
pub const CONSENSUS_CONTEXT: &[u8] = b"bittensor/consensus/falcon/v1";

#[cfg(feature = "std")]
const SEED_DERIVE_DOMAIN_512: &[u8] = b"bittensor/consensus/falcon512/seed/v1";
#[cfg(feature = "std")]
const JUNCTION_DERIVE_DOMAIN_512: &[u8] = b"bittensor/consensus/falcon512/junction/v1";
#[cfg(feature = "std")]
const SEED_DERIVE_DOMAIN_1024: &[u8] = b"bittensor/consensus/falcon1024/seed/v1";
#[cfg(feature = "std")]
const JUNCTION_DERIVE_DOMAIN_1024: &[u8] = b"bittensor/consensus/falcon1024/junction/v1";

/// Falcon-512 public key (897 bytes).
#[derive(
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub struct Public512(pub [u8; PUBLIC_KEY_LEN_512]);

impl Public512 {
    /// Construct from a raw 897-byte public key.
    pub const fn from_raw(bytes: [u8; PUBLIC_KEY_LEN_512]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw 897-byte public key.
    pub fn as_bytes(&self) -> &[u8; PUBLIC_KEY_LEN_512] {
        &self.0
    }

    /// Borrow as a byte slice.
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Key commitment matching `subtensor_hashed::falcon::commitment(FIXED_ALGORITHM_512, pk)`.
    pub fn fixed_commitment(&self) -> mldsa::Commitment {
        falcon::commitment(falcon::FIXED_ALGORITHM_512, &self.0).unwrap_or([0u8; 64])
    }

    /// Exact Bittensor fixed-Falcon-512 (`profile = 7`) descriptor.
    pub fn fixed_descriptor(&self) -> mldsa::Descriptor {
        mldsa::Descriptor {
            version: falcon::VERSION,
            algorithm: falcon::FIXED_ALGORITHM_512,
            initial_commitment: self.fixed_commitment(),
        }
    }

    /// Permanent 32-byte Bittensor wallet `AccountId32` for fixed Falcon-512 (profile 7).
    pub fn to_id32(&self) -> [u8; 32] {
        falcon::account_id(&self.fixed_descriptor())
    }

    /// True iff this fixed Falcon-512 account ID is off-curve.
    pub fn is_off_curve(&self) -> bool {
        mldsa::rejects_legacy_public_keys(&self.to_id32())
    }

    /// Compact hex representation for logs and telemetry.
    pub fn short_display(&self) -> String {
        let fp = self.to_id32();
        format!("falcon512:0x{}", hex::encode(&fp[..8]))
    }

    /// Full `0x`-prefixed hex encoding of the 897-byte public key.
    pub fn to_hex(&self) -> String {
        format!("0x{}", hex::encode(self.0))
    }

    /// Decode from a `0x`-prefixed 897-byte hex string.
    pub fn from_hex(s: &str) -> Result<Self, &'static str> {
        let stripped = s
            .strip_prefix("0x")
            .or_else(|| s.strip_prefix("0X"))
            .ok_or("Falcon-512 public key hex must start with 0x")?;
        let bytes = hex::decode(stripped).map_err(|_| "invalid Falcon-512 hex")?;
        let arr: [u8; PUBLIC_KEY_LEN_512] = bytes
            .try_into()
            .map_err(|_| "Falcon-512 public key must be 897 bytes")?;
        Ok(Self(arr))
    }
}

impl core::fmt::Debug for Public512 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.short_display())
    }
}

/// Falcon-512 signature (666 bytes; <= 2048 so native SCALE fixed-array encoding is metadata-safe).
#[derive(Clone, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen)]
pub struct Signature512(pub [u8; SIGNATURE_LEN_512]);

impl Signature512 {
    pub const fn from_raw(bytes: [u8; SIGNATURE_LEN_512]) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl core::fmt::Debug for Signature512 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let digest = sp_crypto_hashing::blake2_256(&self.0);
        write!(f, "Falcon512Sig(0x{})", hex::encode(&digest[..8]))
    }
}

/// Falcon-1024 public key (1793 bytes).
#[derive(
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub struct Public1024(pub [u8; PUBLIC_KEY_LEN_1024]);

impl Public1024 {
    /// Construct from a raw 1793-byte public key.
    pub const fn from_raw(bytes: [u8; PUBLIC_KEY_LEN_1024]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw 1793-byte public key.
    pub fn as_bytes(&self) -> &[u8; PUBLIC_KEY_LEN_1024] {
        &self.0
    }

    /// Borrow as a byte slice.
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Key commitment matching `subtensor_hashed::falcon::commitment(FIXED_ALGORITHM_1024, pk)`.
    pub fn fixed_commitment(&self) -> mldsa::Commitment {
        falcon::commitment(falcon::FIXED_ALGORITHM_1024, &self.0).unwrap_or([0u8; 64])
    }

    /// Exact Bittensor fixed-Falcon-1024 (`profile = 9`) descriptor.
    pub fn fixed_descriptor(&self) -> mldsa::Descriptor {
        mldsa::Descriptor {
            version: falcon::VERSION,
            algorithm: falcon::FIXED_ALGORITHM_1024,
            initial_commitment: self.fixed_commitment(),
        }
    }

    /// Permanent 32-byte Bittensor wallet `AccountId32` for fixed Falcon-1024 (profile 9).
    pub fn to_id32(&self) -> [u8; 32] {
        falcon::account_id(&self.fixed_descriptor())
    }

    /// True iff this fixed Falcon-1024 account ID is off-curve.
    pub fn is_off_curve(&self) -> bool {
        mldsa::rejects_legacy_public_keys(&self.to_id32())
    }

    /// Compact hex representation for logs and telemetry.
    pub fn short_display(&self) -> String {
        let fp = self.to_id32();
        format!("falcon1024:0x{}", hex::encode(&fp[..8]))
    }

    /// Full `0x`-prefixed hex encoding of the 1793-byte public key.
    pub fn to_hex(&self) -> String {
        format!("0x{}", hex::encode(self.0))
    }

    /// Decode from a `0x`-prefixed 1793-byte hex string.
    pub fn from_hex(s: &str) -> Result<Self, &'static str> {
        let stripped = s
            .strip_prefix("0x")
            .or_else(|| s.strip_prefix("0X"))
            .ok_or("Falcon-1024 public key hex must start with 0x")?;
        let bytes = hex::decode(stripped).map_err(|_| "invalid Falcon-1024 hex")?;
        let arr: [u8; PUBLIC_KEY_LEN_1024] = bytes
            .try_into()
            .map_err(|_| "Falcon-1024 public key must be 1793 bytes")?;
        Ok(Self(arr))
    }
}

impl core::fmt::Debug for Public1024 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.short_display())
    }
}

/// Falcon-1024 signature (1280 bytes; <= 2048 so native SCALE fixed-array encoding is metadata-safe).
#[derive(Clone, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen)]
pub struct Signature1024(pub [u8; SIGNATURE_LEN_1024]);

impl Signature1024 {
    pub const fn from_raw(bytes: [u8; SIGNATURE_LEN_1024]) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl core::fmt::Debug for Signature1024 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let digest = sp_crypto_hashing::blake2_256(&self.0);
        write!(f, "Falcon1024Sig(0x{})", hex::encode(&digest[..8]))
    }
}

/// Verify a Falcon-512 consensus signature under `profile` (`FIXED_ALGORITHM_512` or `ALGORITHM_512`).
pub fn verify_512(profile: u8, public: &Public512, msg: &[u8], signature: &Signature512) -> bool {
    matches!(profile, falcon::ALGORITHM_512 | falcon::FIXED_ALGORITHM_512)
        && falcon::verify_message(profile, &public.0, msg, CONSENSUS_CONTEXT, &signature.0)
}

/// Verify a Falcon-1024 consensus signature under `profile` (`FIXED_ALGORITHM_1024` or `ALGORITHM_1024`).
pub fn verify_1024(
    profile: u8,
    public: &Public1024,
    msg: &[u8],
    signature: &Signature1024,
) -> bool {
    matches!(
        profile,
        falcon::ALGORITHM_1024 | falcon::FIXED_ALGORITHM_1024
    ) && falcon::verify_message(profile, &public.0, msg, CONSENSUS_CONTEXT, &signature.0)
}

/// Deterministic Falcon-512 consensus keypair (node / `std` only).
#[cfg(feature = "std")]
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Pair512 {
    profile: u8,
    seed: [u8; SEED_LEN],
    #[zeroize(skip)]
    public: Public512,
}

#[cfg(feature = "std")]
impl Pair512 {
    /// Derive a Falcon-512 consensus keypair for the given Falcon-512 profile (`6` or `7`).
    pub fn from_seed_for_profile(profile: u8, seed: [u8; SEED_LEN]) -> Result<Self, &'static str> {
        if !matches!(profile, falcon::ALGORITHM_512 | falcon::FIXED_ALGORITHM_512) {
            return Err("invalid Falcon-512 profile");
        }
        let pk_vec = falcon::public_key_from_seed(profile, &seed)?;
        let pk: [u8; PUBLIC_KEY_LEN_512] = pk_vec
            .try_into()
            .map_err(|_| "unexpected Falcon-512 public key length")?;
        Ok(Self {
            profile,
            seed,
            public: Public512(pk),
        })
    }

    /// Derive a fixed Falcon-512 (`profile = 7`) keypair from a 32-byte seed.
    pub fn from_seed(seed: [u8; SEED_LEN]) -> Result<Self, &'static str> {
        Self::from_seed_for_profile(falcon::FIXED_ALGORITHM_512, seed)
    }

    /// Derive a fixed Falcon-512 keypair from a Substrate SURI.
    pub fn from_suri(suri: &str) -> Result<Self, &'static str> {
        let seed = crate::mldsa65::derive_suri_seed(
            suri,
            SEED_DERIVE_DOMAIN_512,
            JUNCTION_DERIVE_DOMAIN_512,
        )?;
        Self::from_seed(seed)
    }

    pub fn profile(&self) -> u8 {
        self.profile
    }

    pub fn public(&self) -> Public512 {
        self.public.clone()
    }

    pub fn seed(&self) -> &[u8; SEED_LEN] {
        &self.seed
    }

    /// Sign deterministically (`randomness = 0^32`; internally bound to `seed || digest || pk`).
    pub fn sign(&self, msg: &[u8]) -> Result<Signature512, &'static str> {
        let sig_vec =
            falcon::sign_message(self.profile, &self.seed, msg, CONSENSUS_CONTEXT, &[0u8; 32])?;
        let sig: [u8; SIGNATURE_LEN_512] = sig_vec
            .try_into()
            .map_err(|_| "unexpected Falcon-512 signature length")?;
        Ok(Signature512(sig))
    }
}

/// Deterministic Falcon-1024 consensus keypair (node / `std` only).
#[cfg(feature = "std")]
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Pair1024 {
    profile: u8,
    seed: [u8; SEED_LEN],
    #[zeroize(skip)]
    public: Public1024,
}

#[cfg(feature = "std")]
impl Pair1024 {
    /// Derive a Falcon-1024 consensus keypair for the given Falcon-1024 profile (`8` or `9`).
    pub fn from_seed_for_profile(profile: u8, seed: [u8; SEED_LEN]) -> Result<Self, &'static str> {
        if !matches!(
            profile,
            falcon::ALGORITHM_1024 | falcon::FIXED_ALGORITHM_1024
        ) {
            return Err("invalid Falcon-1024 profile");
        }
        let pk_vec = falcon::public_key_from_seed(profile, &seed)?;
        let pk: [u8; PUBLIC_KEY_LEN_1024] = pk_vec
            .try_into()
            .map_err(|_| "unexpected Falcon-1024 public key length")?;
        Ok(Self {
            profile,
            seed,
            public: Public1024(pk),
        })
    }

    /// Derive a fixed Falcon-1024 (`profile = 9`) keypair from a 32-byte seed.
    pub fn from_seed(seed: [u8; SEED_LEN]) -> Result<Self, &'static str> {
        Self::from_seed_for_profile(falcon::FIXED_ALGORITHM_1024, seed)
    }

    /// Derive a fixed Falcon-1024 keypair from a Substrate SURI.
    pub fn from_suri(suri: &str) -> Result<Self, &'static str> {
        let seed = crate::mldsa65::derive_suri_seed(
            suri,
            SEED_DERIVE_DOMAIN_1024,
            JUNCTION_DERIVE_DOMAIN_1024,
        )?;
        Self::from_seed(seed)
    }

    pub fn profile(&self) -> u8 {
        self.profile
    }

    pub fn public(&self) -> Public1024 {
        self.public.clone()
    }

    pub fn seed(&self) -> &[u8; SEED_LEN] {
        &self.seed
    }

    /// Sign deterministically (`randomness = 0^32`; internally bound to `seed || digest || pk`).
    pub fn sign(&self, msg: &[u8]) -> Result<Signature1024, &'static str> {
        let sig_vec =
            falcon::sign_message(self.profile, &self.seed, msg, CONSENSUS_CONTEXT, &[0u8; 32])?;
        let sig: [u8; SIGNATURE_LEN_1024] = sig_vec
            .try_into()
            .map_err(|_| "unexpected Falcon-1024 signature length")?;
        Ok(Signature1024(sig))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn falcon512_and_falcon1024_deterministic_sign_verify() {
        let p512 = Pair512::from_suri("//Alice//aura").expect("falcon512 pair");
        let msg = b"falcon-consensus-payload";
        let s1 = p512.sign(msg).expect("sign 512");
        let s2 = p512.sign(msg).expect("sign 512 again");
        assert_eq!(s1, s2);
        assert!(verify_512(
            falcon::FIXED_ALGORITHM_512,
            &p512.public(),
            msg,
            &s1
        ));
        assert!(!verify_512(falcon::ALGORITHM_512, &p512.public(), msg, &s1));
        assert!(!verify_512(
            falcon::FIXED_ALGORITHM_512,
            &p512.public(),
            b"tampered",
            &s1
        ));

        let p1024 = Pair1024::from_suri("//Alice//grandpa").expect("falcon1024 pair");
        let t1 = p1024.sign(msg).expect("sign 1024");
        let t2 = p1024.sign(msg).expect("sign 1024 again");
        assert_eq!(t1, t2);
        assert!(verify_1024(
            falcon::FIXED_ALGORITHM_1024,
            &p1024.public(),
            msg,
            &t1
        ));
        assert!(!verify_1024(
            falcon::ALGORITHM_1024,
            &p1024.public(),
            msg,
            &t1
        ));
    }
}
