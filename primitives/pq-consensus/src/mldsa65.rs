//! ML-DSA-65 (FIPS 204) primitives for validator consensus session keys.
//!
//! Uses `subtensor_hashed::mldsa` so `FixedMlDsa65::to_id32()` matches the exact Bittensor wallet
//! `AccountId32` produced by `bittensor-core` and `pallet-hashed-accounts`.

use alloc::{format, string::String, vec::Vec};
use codec::{
    Compact, Decode, DecodeWithMemTracking, Encode, Error as CodecError, Input, MaxEncodedLen,
    Output,
};
use scale_info::{Path, Type, TypeInfo, build::Fields};
use sp_core::crypto::CryptoTypeId;
use subtensor_hashed::mldsa;

#[cfg(feature = "std")]
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Keystore crypto type identifier for fixed ML-DSA-65 consensus keys.
pub const CRYPTO_ID: CryptoTypeId = CryptoTypeId(*b"mlds");

/// Keystore crypto type identifier for rotating ML-DSA-65 consensus keys.
pub const ROTATING_CRYPTO_ID: CryptoTypeId = CryptoTypeId(*b"rmld");

/// ML-DSA-65 public key length in bytes (FIPS 204).
pub const PUBLIC_KEY_LEN: usize = mldsa::PUBLIC_KEY_LEN;

/// ML-DSA-65 signature length in bytes (FIPS 204).
pub const SIGNATURE_LEN: usize = mldsa::SIGNATURE_LEN;

/// ML-DSA-65 key-generation seed length in bytes (FIPS 204).
pub const SEED_LEN: usize = 32;

/// Domain-separated FIPS 204 signing context for validator consensus signatures.
/// Disjoint from transaction signing contexts (`bittensor/ms/v2/tx`).
pub const CONSENSUS_CONTEXT: &[u8] = b"bittensor/consensus/mldsa65/v1";

#[cfg(feature = "std")]
const SEED_DERIVE_DOMAIN: &[u8] = b"bittensor/consensus/mldsa65/seed/v1";
#[cfg(feature = "std")]
const JUNCTION_DERIVE_DOMAIN: &[u8] = b"bittensor/consensus/mldsa65/junction/v1";

/// ML-DSA-65 public key (1952 bytes).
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
pub struct Public(pub [u8; PUBLIC_KEY_LEN]);

impl Public {
    /// Construct from a raw 1952-byte public key.
    pub const fn from_raw(bytes: [u8; PUBLIC_KEY_LEN]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw 1952-byte public key.
    pub fn as_bytes(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.0
    }

    /// Borrow as a byte slice.
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Key commitment matching `subtensor_hashed::mldsa::commitment`.
    pub fn commitment(&self) -> mldsa::Commitment {
        mldsa::commitment(&self.0)
    }

    /// Exact Bittensor fixed-ML-DSA-65 (`profile = 5`) descriptor.
    pub fn fixed_descriptor(&self) -> mldsa::Descriptor {
        mldsa::Descriptor {
            version: mldsa::VERSION,
            algorithm: mldsa::FIXED_ALGORITHM,
            initial_commitment: self.commitment(),
        }
    }

    /// Permanent 32-byte Bittensor wallet `AccountId32` for fixed ML-DSA-65 (profile 5).
    pub fn to_id32(&self) -> [u8; 32] {
        mldsa::account_id(&self.fixed_descriptor())
    }

    /// True iff this fixed ML-DSA-65 account ID is off-curve (neither valid Ed25519 nor Sr25519).
    pub fn is_off_curve(&self) -> bool {
        mldsa::rejects_legacy_public_keys(&self.to_id32())
    }

    /// Compact hex representation for logs and telemetry.
    pub fn short_display(&self) -> String {
        let fp = self.to_id32();
        format!("mldsa65:0x{}", hex::encode(&fp[..8]))
    }

    /// Full `0x`-prefixed hex encoding of the 1952-byte public key.
    pub fn to_hex(&self) -> String {
        format!("0x{}", hex::encode(self.0))
    }

    /// Decode from a `0x`-prefixed 1952-byte hex string.
    pub fn from_hex(s: &str) -> Result<Self, &'static str> {
        let stripped = s
            .strip_prefix("0x")
            .or_else(|| s.strip_prefix("0X"))
            .ok_or("ML-DSA-65 public key hex must start with 0x")?;
        let bytes = hex::decode(stripped).map_err(|_| "invalid ML-DSA-65 hex")?;
        let arr: [u8; PUBLIC_KEY_LEN] = bytes
            .try_into()
            .map_err(|_| "ML-DSA-65 public key must be 1952 bytes")?;
        Ok(Self(arr))
    }
}

impl core::fmt::Debug for Public {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.short_display())
    }
}

/// ML-DSA-65 signature (3309 bytes).
///
/// Encodes as a length-prefixed byte vector in SCALE / metadata so legacy clients that reject
/// fixed metadata arrays larger than 2048 bytes can decode runtime metadata without error;
/// [`Decode`] enforces exact length `SIGNATURE_LEN` (3309 bytes).
#[derive(Clone, PartialEq, Eq)]
pub struct Signature(pub [u8; SIGNATURE_LEN]);

impl Encode for Signature {
    fn size_hint(&self) -> usize {
        Compact(SIGNATURE_LEN as u32)
            .size_hint()
            .saturating_add(SIGNATURE_LEN)
    }

    fn encode_to<T: Output + ?Sized>(&self, dest: &mut T) {
        self.0.as_slice().encode_to(dest);
    }
}

impl codec::EncodeLike for Signature {}

impl Decode for Signature {
    fn decode<I: Input>(input: &mut I) -> Result<Self, CodecError> {
        let Compact(len): Compact<u32> = Decode::decode(input)?;
        if len as usize != SIGNATURE_LEN {
            return Err("Invalid ML-DSA-65 signature length (expected 3309 bytes)".into());
        }
        let mut bytes = [0u8; SIGNATURE_LEN];
        input.read(&mut bytes)?;
        Ok(Self(bytes))
    }
}

impl DecodeWithMemTracking for Signature {}

impl MaxEncodedLen for Signature {
    fn max_encoded_len() -> usize {
        Compact(SIGNATURE_LEN as u32)
            .encoded_size()
            .saturating_add(SIGNATURE_LEN)
    }
}

impl TypeInfo for Signature {
    type Identity = Self;

    fn type_info() -> Type {
        Type::builder()
            .path(Path::new("Signature", module_path!()))
            .composite(Fields::unnamed().field(|f| f.ty::<Vec<u8>>()))
    }
}

impl Signature {
    /// Construct from a raw 3309-byte signature.
    pub const fn from_raw(bytes: [u8; SIGNATURE_LEN]) -> Self {
        Self(bytes)
    }

    /// Borrow as a byte slice.
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl core::fmt::Debug for Signature {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let digest = sp_crypto_hashing::blake2_256(&self.0);
        write!(f, "MlDsa65Sig(0x{})", hex::encode(&digest[..8]))
    }
}

/// Verify an ML-DSA-65 consensus signature in pure Rust (`no_std` compatible).
pub fn verify(public: &Public, msg: &[u8], signature: &Signature) -> bool {
    mldsa::verify_message(&public.0, msg, CONSENSUS_CONTEXT, &signature.0)
}

/// Deterministic ML-DSA-65 consensus keypair (node / `std` only).
#[cfg(feature = "std")]
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Pair {
    seed: [u8; SEED_LEN],
    #[zeroize(skip)]
    public: Public,
}

#[cfg(feature = "std")]
impl Pair {
    /// Derive an ML-DSA-65 consensus keypair deterministically from a 32-byte seed.
    pub fn from_seed(seed: [u8; SEED_LEN]) -> Self {
        let pk_bytes = mldsa::public_key_from_seed(&seed).unwrap_or([0u8; PUBLIC_KEY_LEN]);
        Self {
            seed,
            public: Public(pk_bytes),
        }
    }

    /// Derive an ML-DSA-65 consensus keypair from a Substrate SURI (`//Alice`, `//Alice//aura`,
    /// `0x<64-hex>`, or mnemonic + optional `//hard` derivation paths).
    pub fn from_suri(suri: &str) -> Result<Self, &'static str> {
        let seed = derive_suri_seed(suri, SEED_DERIVE_DOMAIN, JUNCTION_DERIVE_DOMAIN)?;
        Ok(Self::from_seed(seed))
    }

    /// Return the 1952-byte public key.
    pub fn public(&self) -> Public {
        self.public.clone()
    }

    /// Return the 32-byte secret seed.
    pub fn seed(&self) -> &[u8; SEED_LEN] {
        &self.seed
    }

    /// Sign deterministically (FIPS 204 deterministic mode, `rnd = 0^32`).
    /// Determinism guarantees restart-safe GRANDPA voting with zero false equivocation.
    pub fn sign(&self, msg: &[u8]) -> Result<Signature, &'static str> {
        let sig = mldsa::sign_message(&self.seed, msg, CONSENSUS_CONTEXT, &[0u8; 32])?;
        Ok(Signature(sig))
    }
}

/// Shared deterministic SURI -> 32-byte seed derivation (accepts `0x<64-hex>`, `//Dev//hard`,
/// or arbitrary phrase + `//hard` paths, rejecting `/soft`).
#[cfg(feature = "std")]
pub(crate) fn derive_suri_seed(
    suri: &str,
    seed_domain: &[u8],
    junction_domain: &[u8],
) -> Result<[u8; SEED_LEN], &'static str> {
    let trimmed = suri.trim();
    if trimmed.is_empty() {
        return Err("empty SURI");
    }
    if let Some(hex_seed) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        && !hex_seed.contains('/')
    {
        let bytes = hex::decode(hex_seed).map_err(|_| "invalid hex seed")?;
        return bytes
            .try_into()
            .map_err(|_| "hex seed must be exactly 32 bytes");
    }

    let (base_part, path_part) = match trimmed.find('/') {
        Some(idx) => {
            let Some(head) = trimmed.get(..idx) else {
                return Err("invalid SURI");
            };
            let Some(tail) = trimmed.get(idx..) else {
                return Err("invalid SURI");
            };
            (head, tail)
        }
        None => (trimmed, ""),
    };

    let mut seed = if base_part.is_empty() {
        let mut input = Vec::new();
        input.extend_from_slice(seed_domain);
        input.extend_from_slice(sp_core::crypto::DEV_PHRASE.as_bytes());
        sp_crypto_hashing::blake2_256(&input)
    } else if let Some(hex_seed) = base_part
        .strip_prefix("0x")
        .or_else(|| base_part.strip_prefix("0X"))
    {
        let bytes = hex::decode(hex_seed).map_err(|_| "invalid hex seed")?;
        bytes
            .try_into()
            .map_err(|_| "hex seed must be exactly 32 bytes")?
    } else {
        let mut input = Vec::new();
        input.extend_from_slice(seed_domain);
        input.extend_from_slice(base_part.as_bytes());
        sp_crypto_hashing::blake2_256(&input)
    };

    if !path_part.is_empty() {
        let mut rest = path_part;
        while !rest.is_empty() {
            let Some(after_slashes) = rest.strip_prefix("//") else {
                return Err("PQ keys support only hard derivation paths (//...)");
            };
            let next_idx = after_slashes.find('/').unwrap_or(after_slashes.len());
            let Some(segment) = after_slashes.get(..next_idx) else {
                return Err("invalid derivation path");
            };
            if segment.is_empty() {
                return Err("empty derivation segment");
            }
            let mut input = Vec::new();
            input.extend_from_slice(junction_domain);
            input.extend_from_slice(&seed);
            input.extend_from_slice(segment.as_bytes());
            seed = sp_crypto_hashing::blake2_256(&input);
            rest = after_slashes.get(next_idx..).unwrap_or("");
        }
    }

    Ok(seed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_sign_and_verify_round_trip() {
        let pair = Pair::from_suri("//Alice//grandpa").expect("valid SURI");
        let msg = b"consensus-payload";
        let sig1 = pair.sign(msg).expect("sign");
        let sig2 = pair.sign(msg).expect("sign");
        assert_eq!(sig1, sig2, "ML-DSA-65 signing must be deterministic");
        assert!(verify(&pair.public(), msg, &sig1));
        assert!(!verify(&pair.public(), b"tampered", &sig1));
    }

    #[test]
    fn hex_round_trip_and_soft_derivation_rejected() {
        let pair = Pair::from_seed([7u8; 32]);
        let hex_str = pair.public().to_hex();
        assert_eq!(
            Public::from_hex(&hex_str).expect("hex decode"),
            pair.public()
        );
        assert!(Pair::from_suri("//Alice/soft").is_err());
    }

    #[test]
    fn to_id32_matches_subtensor_hashed_fixed_mldsa65_account() {
        let pair = Pair::from_seed([42u8; 32]);
        let pk = pair.public();
        let expected = mldsa::account_id(&mldsa::Descriptor {
            version: mldsa::VERSION,
            algorithm: mldsa::FIXED_ALGORITHM,
            initial_commitment: mldsa::commitment(&pk.0),
        });
        assert_eq!(pk.to_id32(), expected);
    }
}
