//! Unified 11-key-type Aura consensus primitives pluggable directly into unmodified
//! `pallet-aura` and `sc-consensus-aura`.
//!
//! Supports all 11 Bittensor wallet/key types:
//! - Classical (3): `Sr25519` (tag 0), `Ed25519` (tag 1), `Ecdsa` (tag 2)
//! - Fixed PQ (3): `FixedMlDsa65` (tag 3), `FixedFalcon512` (tag 4), `FixedFalcon1024` (tag 5)
//! - Rotating (5): `Rotating(RotatingAuthorityId)` (tag 6; profiles `1, 3, 4, 6, 8`)
//!
//! Wire compatibility invariants:
//! - Every `AuthorityId` SCALE-encodes to `>= 33` bytes (`33..=1996`), remaining mathematically
//!   disjoint from pre-500 32-byte `Vec<sr25519::AuthorityId>` lists under `DecodeAll`.
//! - `AuthoritySignature` encodes Sr25519 seals as raw 64 bytes (zero tag), preserving
//!   byte-for-byte pre-500 block seals, while all other 5 schemes use distinct tagged wire lengths
//!   (`65, 66, 667, 1281, 3310`).

use crate::{
    falcon, mldsa65,
    rotating::{ConsensusKeyProfile, RotatingAuthorityId, verify_rotating_signature},
};
use alloc::{format, string::String, vec::Vec};
use codec::{
    Decode, DecodeWithMemTracking, Encode, Error as CodecError, Input, MaxEncodedLen, Output,
};
use scale_info::{
    Path, Type, TypeInfo,
    build::{Fields, Variants},
};
use sp_core::{
    crypto::{CryptoTypeId, KeyTypeId, Ss58Codec},
    ecdsa, ed25519, sr25519,
};
use sp_runtime::RuntimeAppPublic;
use subtensor_hashed::falcon as hashed_falcon;

#[cfg(feature = "std")]
use sp_application_crypto::{AppCrypto, AppPair, AppPublic, AppSignature};
#[cfg(feature = "std")]
use sp_core::crypto::{
    ByteArray, CryptoType, Derive, DeriveError, DeriveJunction, IsWrappedBy, Pair, Public,
    SecretStringError, Signature,
};

/// Keystore crypto type identifier for unified Aura authority keys.
pub const CRYPTO_ID: CryptoTypeId = CryptoTypeId(*b"hyau");

/// Keystore key type identifier (`aura`).
pub const KEY_TYPE: KeyTypeId = sp_application_crypto::key_types::AURA;

const TAG_SR25519: u8 = 0;
const TAG_ED25519: u8 = 1;
const TAG_ECDSA: u8 = 2;
const TAG_FIXED_MLDSA65: u8 = 3;
const TAG_FIXED_FALCON512: u8 = 4;
const TAG_FIXED_FALCON1024: u8 = 5;
const TAG_ROTATING: u8 = 6;

const TAG_SIG_SR25519: u8 = 0;
const TAG_SIG_ED25519: u8 = 1;
const TAG_SIG_ECDSA: u8 = 2;
const TAG_SIG_MLDSA65: u8 = 3;
const TAG_SIG_FALCON512: u8 = 4;
const TAG_SIG_FALCON1024: u8 = 5;

const ROTATING_PK_OFFSET: usize = 44;

/// Fixed `ByteArray` length for [`AuthorityId`]:
/// `1 (tag) + 32 (account) + 1 (profile) + 8 (generation) + 2 (pk_len) + 1952 (max pk) = 1996`.
pub const RAW_PUBLIC_LEN: usize = 1996;

/// Fixed `ByteArray` length for [`AuthoritySignature`]: `1 (tag) + 3309 (ML-DSA-65 sig) = 3310`.
pub const RAW_SIGNATURE_LEN: usize = 3310;

/// Unified Aura authority public key supporting all 11 Bittensor wallet/key types.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AuthorityId([u8; RAW_PUBLIC_LEN]);

impl AuthorityId {
    /// Construct a classical Sr25519 Aura authority ID.
    pub fn from_sr25519(pk: sr25519::Public) -> Self {
        let mut raw = [0u8; RAW_PUBLIC_LEN];
        raw[0] = TAG_SR25519;
        if let Some(dst) = raw.get_mut(1..33) {
            dst.copy_from_slice(&pk.0);
        }
        Self(raw)
    }

    /// Construct a classical Ed25519 Aura authority ID.
    pub fn from_ed25519(pk: ed25519::Public) -> Self {
        let mut raw = [0u8; RAW_PUBLIC_LEN];
        raw[0] = TAG_ED25519;
        if let Some(dst) = raw.get_mut(1..33) {
            dst.copy_from_slice(&pk.0);
        }
        Self(raw)
    }

    /// Construct a classical compressed secp256k1 ECDSA Aura authority ID.
    pub fn from_ecdsa(pk: ecdsa::Public) -> Self {
        let mut raw = [0u8; RAW_PUBLIC_LEN];
        raw[0] = TAG_ECDSA;
        if let Some(dst) = raw.get_mut(1..34) {
            dst.copy_from_slice(&pk.0);
        }
        Self(raw)
    }

    /// Construct a fixed post-quantum ML-DSA-65 (profile 5) Aura authority ID.
    pub fn from_mldsa65(pk: mldsa65::Public) -> Self {
        let mut raw = [0u8; RAW_PUBLIC_LEN];
        raw[0] = TAG_FIXED_MLDSA65;
        if let Some(dst) = raw.get_mut(1..1953) {
            dst.copy_from_slice(&pk.0);
        }
        Self(raw)
    }

    /// Construct a fixed post-quantum Falcon-512 (profile 7) Aura authority ID.
    pub fn from_falcon512(pk: falcon::Public512) -> Self {
        let mut raw = [0u8; RAW_PUBLIC_LEN];
        raw[0] = TAG_FIXED_FALCON512;
        if let Some(dst) = raw.get_mut(1..898) {
            dst.copy_from_slice(&pk.0);
        }
        Self(raw)
    }

    /// Construct a fixed post-quantum Falcon-1024 (profile 9) Aura authority ID.
    pub fn from_falcon1024(pk: falcon::Public1024) -> Self {
        let mut raw = [0u8; RAW_PUBLIC_LEN];
        raw[0] = TAG_FIXED_FALCON1024;
        if let Some(dst) = raw.get_mut(1..1794) {
            dst.copy_from_slice(&pk.0);
        }
        Self(raw)
    }

    /// Construct a rotating Aura authority ID (profiles `1, 3, 4, 6, 8`).
    pub fn from_rotating(rot: RotatingAuthorityId) -> Result<Self, &'static str> {
        let profile = rot
            .consensus_profile()
            .ok_or("invalid rotating authority profile or public key length")?;
        let pk_len = rot.public_key.len();
        if pk_len != profile.public_key_len() {
            return Err("rotating public key length mismatch");
        }
        let pk_len_u16 = u16::try_from(pk_len).map_err(|_| "rotating public key too large")?;
        let mut raw = [0u8; RAW_PUBLIC_LEN];
        raw[0] = TAG_ROTATING;
        if let Some(dst) = raw.get_mut(1..33) {
            dst.copy_from_slice(&rot.account);
        }
        if let Some(slot) = raw.get_mut(33) {
            *slot = rot.profile;
        }
        if let Some(dst) = raw.get_mut(34..42) {
            dst.copy_from_slice(&rot.generation.to_le_bytes());
        }
        if let Some(dst) = raw.get_mut(42..44) {
            dst.copy_from_slice(&pk_len_u16.to_le_bytes());
        }
        let end = ROTATING_PK_OFFSET
            .checked_add(pk_len)
            .ok_or("rotating public key offset overflow")?;
        if let Some(dst) = raw.get_mut(ROTATING_PK_OFFSET..end) {
            dst.copy_from_slice(rot.public_key.as_slice());
        } else {
            return Err("rotating public key exceeds RAW_PUBLIC_LEN");
        }
        Ok(Self(raw))
    }

    /// Extract the classical Sr25519 public key if present.
    pub fn as_sr25519(&self) -> Option<sr25519::Public> {
        if self.0.first().copied() != Some(TAG_SR25519) {
            return None;
        }
        let bytes: [u8; 32] = self.0.get(1..33)?.try_into().ok()?;
        Some(sr25519::Public::from_raw(bytes))
    }

    /// Extract the classical Ed25519 public key if present.
    pub fn as_ed25519(&self) -> Option<ed25519::Public> {
        if self.0.first().copied() != Some(TAG_ED25519) {
            return None;
        }
        let bytes: [u8; 32] = self.0.get(1..33)?.try_into().ok()?;
        Some(ed25519::Public::from_raw(bytes))
    }

    /// Extract the classical compressed ECDSA public key if present.
    pub fn as_ecdsa(&self) -> Option<ecdsa::Public> {
        if self.0.first().copied() != Some(TAG_ECDSA) {
            return None;
        }
        let bytes: [u8; 33] = self.0.get(1..34)?.try_into().ok()?;
        Some(ecdsa::Public::from_raw(bytes))
    }

    /// Extract the fixed ML-DSA-65 public key if present.
    pub fn as_mldsa65(&self) -> Option<mldsa65::Public> {
        if self.0.first().copied() != Some(TAG_FIXED_MLDSA65) {
            return None;
        }
        let bytes: [u8; mldsa65::PUBLIC_KEY_LEN] = self.0.get(1..1953)?.try_into().ok()?;
        Some(mldsa65::Public::from_raw(bytes))
    }

    /// Extract the fixed Falcon-512 public key if present.
    pub fn as_falcon512(&self) -> Option<falcon::Public512> {
        if self.0.first().copied() != Some(TAG_FIXED_FALCON512) {
            return None;
        }
        let bytes: [u8; falcon::PUBLIC_KEY_LEN_512] = self.0.get(1..898)?.try_into().ok()?;
        Some(falcon::Public512::from_raw(bytes))
    }

    /// Extract the fixed Falcon-1024 public key if present.
    pub fn as_falcon1024(&self) -> Option<falcon::Public1024> {
        if self.0.first().copied() != Some(TAG_FIXED_FALCON1024) {
            return None;
        }
        let bytes: [u8; falcon::PUBLIC_KEY_LEN_1024] = self.0.get(1..1794)?.try_into().ok()?;
        Some(falcon::Public1024::from_raw(bytes))
    }

    /// Extract the rotating authority ID if present.
    pub fn as_rotating(&self) -> Option<RotatingAuthorityId> {
        if self.0.first().copied() != Some(TAG_ROTATING) {
            return None;
        }
        let account: [u8; 32] = self.0.get(1..33)?.try_into().ok()?;
        let prof_u8 = self.0.get(33).copied()?;
        let profile = ConsensusKeyProfile::from_u8(prof_u8)?;
        if !profile.is_rotating() {
            return None;
        }
        let gen_bytes: [u8; 8] = self.0.get(34..42)?.try_into().ok()?;
        let generation = u64::from_le_bytes(gen_bytes);
        let len_bytes: [u8; 2] = self.0.get(42..44)?.try_into().ok()?;
        let pk_len = usize::from(u16::from_le_bytes(len_bytes));
        if pk_len != profile.public_key_len() {
            return None;
        }
        let end = ROTATING_PK_OFFSET.checked_add(pk_len)?;
        let pk_slice = self.0.get(ROTATING_PK_OFFSET..end)?;
        RotatingAuthorityId::new(account, profile, generation, pk_slice.to_vec()).ok()
    }

    /// Return the exact [`ConsensusKeyProfile`] of this Aura authority.
    pub fn profile(&self) -> Option<ConsensusKeyProfile> {
        match self.0.first().copied()? {
            TAG_SR25519 => Some(ConsensusKeyProfile::ClassicalSr25519),
            TAG_ED25519 => Some(ConsensusKeyProfile::ClassicalEd25519),
            TAG_ECDSA => Some(ConsensusKeyProfile::ClassicalEcdsa),
            TAG_FIXED_MLDSA65 => Some(ConsensusKeyProfile::FixedMlDsa65),
            TAG_FIXED_FALCON512 => Some(ConsensusKeyProfile::FixedFalcon512),
            TAG_FIXED_FALCON1024 => Some(ConsensusKeyProfile::FixedFalcon1024),
            TAG_ROTATING => self.as_rotating()?.consensus_profile(),
            _ => None,
        }
    }

    /// Map any of the 11 Aura authority key types to its exact Bittensor 32-byte `AccountId32`.
    pub fn to_id32(&self) -> [u8; 32] {
        if let Some(sr) = self.as_sr25519() {
            sr.0
        } else if let Some(ed) = self.as_ed25519() {
            ed.0
        } else if let Some(ec) = self.as_ecdsa() {
            sp_crypto_hashing::blake2_256(&ec.0)
        } else if let Some(pq) = self.as_mldsa65() {
            pq.to_id32()
        } else if let Some(f512) = self.as_falcon512() {
            f512.to_id32()
        } else if let Some(f1024) = self.as_falcon1024() {
            f1024.to_id32()
        } else if let Some(rot) = self.as_rotating() {
            rot.account
        } else {
            sp_crypto_hashing::blake2_256(&self.0)
        }
    }

    /// Borrow the fixed 1996-byte canonical `ByteArray` representation.
    pub fn raw_bytes(&self) -> &[u8; RAW_PUBLIC_LEN] {
        &self.0
    }

    /// Validate a fixed 1996-byte raw representation (enforcing zero trailing padding).
    pub fn from_raw_bytes(data: &[u8]) -> Result<Self, &'static str> {
        let arr: [u8; RAW_PUBLIC_LEN] = data
            .try_into()
            .map_err(|_| "expected 1996-byte unified Aura public key")?;
        let used_len = match arr.first().copied() {
            Some(TAG_SR25519 | TAG_ED25519) => 33,
            Some(TAG_ECDSA) => 34,
            Some(TAG_FIXED_MLDSA65) => 1953,
            Some(TAG_FIXED_FALCON512) => 898,
            Some(TAG_FIXED_FALCON1024) => 1794,
            Some(TAG_ROTATING) => {
                let prof_u8 = arr.get(33).copied().ok_or("missing rotating profile")?;
                let profile = ConsensusKeyProfile::from_u8(prof_u8)
                    .filter(|p| p.is_rotating())
                    .ok_or("invalid rotating Aura profile")?;
                let len_bytes: [u8; 2] = arr
                    .get(42..44)
                    .ok_or("missing rotating key length")?
                    .try_into()
                    .map_err(|_| "invalid rotating key length")?;
                let pk_len = usize::from(u16::from_le_bytes(len_bytes));
                if pk_len != profile.public_key_len() {
                    return Err("rotating Aura key length mismatch");
                }
                ROTATING_PK_OFFSET
                    .checked_add(pk_len)
                    .ok_or("rotating key length overflow")?
            }
            _ => return Err("invalid unified Aura key tag"),
        };
        let tail = arr
            .get(used_len..)
            .ok_or("invalid Aura key padding slice")?;
        if tail.iter().all(|b| *b == 0) {
            Ok(Self(arr))
        } else {
            Err("non-zero padding in unified Aura key")
        }
    }
}

impl Default for AuthorityId {
    fn default() -> Self {
        Self::from_sr25519(sr25519::Public::from_raw([0u8; 32]))
    }
}

impl core::fmt::Debug for AuthorityId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if let Some(sr) = self.as_sr25519() {
            write!(f, "AuraSr25519(0x{})", hex::encode(&sr.0[..8]))
        } else if let Some(ed) = self.as_ed25519() {
            write!(f, "AuraEd25519(0x{})", hex::encode(&ed.0[..8]))
        } else if let Some(ec) = self.as_ecdsa() {
            write!(f, "AuraEcdsa(0x{})", hex::encode(&ec.0[..8]))
        } else if let Some(pq) = self.as_mldsa65() {
            write!(f, "Aura({})", pq.short_display())
        } else if let Some(f512) = self.as_falcon512() {
            write!(f, "Aura({})", f512.short_display())
        } else if let Some(f1024) = self.as_falcon1024() {
            write!(f, "Aura({})", f1024.short_display())
        } else if let Some(rot) = self.as_rotating() {
            write!(f, "Aura({})", rot.short_display())
        } else {
            write!(f, "AuraInvalid")
        }
    }
}

#[cfg(feature = "std")]
impl core::fmt::Display for AuthorityId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if let Some(sr) = self.as_sr25519() {
            f.write_str(&sr.to_ss58check())
        } else if let Some(ed) = self.as_ed25519() {
            write!(f, "ed25519:{}", ed.to_ss58check())
        } else if let Some(ec) = self.as_ecdsa() {
            write!(f, "ecdsa:0x{}", hex::encode(ec.0))
        } else if let Some(pq) = self.as_mldsa65() {
            f.write_str(&pq.to_hex())
        } else if let Some(f512) = self.as_falcon512() {
            f.write_str(&f512.to_hex())
        } else if let Some(f1024) = self.as_falcon1024() {
            f.write_str(&f1024.to_hex())
        } else if let Some(rot) = self.as_rotating() {
            f.write_str(&rot.to_string_repr())
        } else {
            f.write_str("AuraInvalid")
        }
    }
}

impl AuthorityId {
    /// Canonical underlying signing credential `(base_scheme_tag, raw_public_key_bytes)`.
    /// Two Aura authority entries sharing the same credential use the exact same signing key.
    pub fn effective_signing_credential(&self) -> Option<(u8, Vec<u8>)> {
        if let Some(sr) = self.as_sr25519() {
            Some((
                ConsensusKeyProfile::ClassicalSr25519.base_signing_scheme_tag(),
                sr.0.to_vec(),
            ))
        } else if let Some(ed) = self.as_ed25519() {
            Some((
                ConsensusKeyProfile::ClassicalEd25519.base_signing_scheme_tag(),
                ed.0.to_vec(),
            ))
        } else if let Some(ec) = self.as_ecdsa() {
            Some((
                ConsensusKeyProfile::ClassicalEcdsa.base_signing_scheme_tag(),
                ec.0.to_vec(),
            ))
        } else if let Some(pq) = self.as_mldsa65() {
            Some((
                ConsensusKeyProfile::FixedMlDsa65.base_signing_scheme_tag(),
                pq.as_slice().to_vec(),
            ))
        } else if let Some(f512) = self.as_falcon512() {
            Some((
                ConsensusKeyProfile::FixedFalcon512.base_signing_scheme_tag(),
                f512.as_slice().to_vec(),
            ))
        } else if let Some(f1024) = self.as_falcon1024() {
            Some((
                ConsensusKeyProfile::FixedFalcon1024.base_signing_scheme_tag(),
                f1024.as_slice().to_vec(),
            ))
        } else if let Some(rot) = self.as_rotating() {
            Some((
                rot.consensus_profile()?.base_signing_scheme_tag(),
                rot.public_key.into_inner(),
            ))
        } else {
            None
        }
    }
}

impl From<sr25519::Public> for AuthorityId {
    fn from(pk: sr25519::Public) -> Self {
        Self::from_sr25519(pk)
    }
}

impl From<ed25519::Public> for AuthorityId {
    fn from(pk: ed25519::Public) -> Self {
        Self::from_ed25519(pk)
    }
}

impl From<ecdsa::Public> for AuthorityId {
    fn from(pk: ecdsa::Public) -> Self {
        Self::from_ecdsa(pk)
    }
}

impl From<sp_consensus_aura::sr25519::AuthorityId> for AuthorityId {
    fn from(id: sp_consensus_aura::sr25519::AuthorityId) -> Self {
        let pk: sr25519::Public = id.into();
        Self::from_sr25519(pk)
    }
}

impl From<mldsa65::Public> for AuthorityId {
    fn from(pk: mldsa65::Public) -> Self {
        Self::from_mldsa65(pk)
    }
}

impl From<falcon::Public512> for AuthorityId {
    fn from(pk: falcon::Public512) -> Self {
        Self::from_falcon512(pk)
    }
}

impl From<falcon::Public1024> for AuthorityId {
    fn from(pk: falcon::Public1024) -> Self {
        Self::from_falcon1024(pk)
    }
}

impl Encode for AuthorityId {
    fn size_hint(&self) -> usize {
        match self.0.first().copied() {
            Some(TAG_SR25519 | TAG_ED25519) => 33,
            Some(TAG_ECDSA) => 34,
            Some(TAG_FIXED_MLDSA65) => 1953,
            Some(TAG_FIXED_FALCON512) => 898,
            Some(TAG_FIXED_FALCON1024) => 1794,
            _ => RAW_PUBLIC_LEN,
        }
    }

    fn encode_to<T: Output + ?Sized>(&self, dest: &mut T) {
        if let Some(sr) = self.as_sr25519() {
            dest.push_byte(TAG_SR25519);
            dest.write(&sr.0);
        } else if let Some(ed) = self.as_ed25519() {
            dest.push_byte(TAG_ED25519);
            dest.write(&ed.0);
        } else if let Some(ec) = self.as_ecdsa() {
            dest.push_byte(TAG_ECDSA);
            dest.write(&ec.0);
        } else if let Some(pq) = self.as_mldsa65() {
            dest.push_byte(TAG_FIXED_MLDSA65);
            dest.write(&pq.0);
        } else if let Some(f512) = self.as_falcon512() {
            dest.push_byte(TAG_FIXED_FALCON512);
            dest.write(&f512.0);
        } else if let Some(f1024) = self.as_falcon1024() {
            dest.push_byte(TAG_FIXED_FALCON1024);
            dest.write(&f1024.0);
        } else if let Some(rot) = self.as_rotating() {
            dest.push_byte(TAG_ROTATING);
            rot.encode_to(dest);
        } else {
            dest.write(&self.0);
        }
    }
}

impl Decode for AuthorityId {
    fn decode<I: Input>(input: &mut I) -> Result<Self, CodecError> {
        let tag = input.read_byte()?;
        match tag {
            TAG_SR25519 => {
                let mut pk = [0u8; 32];
                input.read(&mut pk)?;
                Ok(Self::from_sr25519(sr25519::Public::from_raw(pk)))
            }
            TAG_ED25519 => {
                let mut pk = [0u8; 32];
                input.read(&mut pk)?;
                Ok(Self::from_ed25519(ed25519::Public::from_raw(pk)))
            }
            TAG_ECDSA => {
                let mut pk = [0u8; 33];
                input.read(&mut pk)?;
                Ok(Self::from_ecdsa(ecdsa::Public::from_raw(pk)))
            }
            TAG_FIXED_MLDSA65 => {
                let mut pk = [0u8; mldsa65::PUBLIC_KEY_LEN];
                input.read(&mut pk)?;
                Ok(Self::from_mldsa65(mldsa65::Public::from_raw(pk)))
            }
            TAG_FIXED_FALCON512 => {
                let mut pk = [0u8; falcon::PUBLIC_KEY_LEN_512];
                input.read(&mut pk)?;
                Ok(Self::from_falcon512(falcon::Public512::from_raw(pk)))
            }
            TAG_FIXED_FALCON1024 => {
                let mut pk = [0u8; falcon::PUBLIC_KEY_LEN_1024];
                input.read(&mut pk)?;
                Ok(Self::from_falcon1024(falcon::Public1024::from_raw(pk)))
            }
            TAG_ROTATING => {
                let rot = RotatingAuthorityId::decode(input)?;
                Self::from_rotating(rot).map_err(CodecError::from)
            }
            _ => Err("Invalid Aura AuthorityId variant tag".into()),
        }
    }
}

impl codec::EncodeLike for AuthorityId {}

impl DecodeWithMemTracking for AuthorityId {}

impl MaxEncodedLen for AuthorityId {
    fn max_encoded_len() -> usize {
        1usize.saturating_add(RotatingAuthorityId::max_encoded_len())
    }
}

impl TypeInfo for AuthorityId {
    type Identity = Self;

    fn type_info() -> Type {
        Type::builder()
            .path(Path::new("AuthorityId", module_path!()))
            .variant(
                Variants::new()
                    .variant("Sr25519", |v| {
                        v.index(TAG_SR25519)
                            .fields(Fields::unnamed().field(|f| f.ty::<sr25519::Public>()))
                    })
                    .variant("Ed25519", |v| {
                        v.index(TAG_ED25519)
                            .fields(Fields::unnamed().field(|f| f.ty::<ed25519::Public>()))
                    })
                    .variant("Ecdsa", |v| {
                        v.index(TAG_ECDSA)
                            .fields(Fields::unnamed().field(|f| f.ty::<ecdsa::Public>()))
                    })
                    .variant("MlDsa65", |v| {
                        v.index(TAG_FIXED_MLDSA65)
                            .fields(Fields::unnamed().field(|f| f.ty::<mldsa65::Public>()))
                    })
                    .variant("Falcon512", |v| {
                        v.index(TAG_FIXED_FALCON512)
                            .fields(Fields::unnamed().field(|f| f.ty::<falcon::Public512>()))
                    })
                    .variant("Falcon1024", |v| {
                        v.index(TAG_FIXED_FALCON1024)
                            .fields(Fields::unnamed().field(|f| f.ty::<falcon::Public1024>()))
                    })
                    .variant("Rotating", |v| {
                        v.index(TAG_ROTATING)
                            .fields(Fields::unnamed().field(|f| f.ty::<RotatingAuthorityId>()))
                    }),
            )
    }
}

impl serde::Serialize for AuthorityId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            if let Some(sr) = self.as_sr25519() {
                serializer.serialize_str(&sr.to_ss58check())
            } else if let Some(ed) = self.as_ed25519() {
                serializer.serialize_str(&format!("ed25519:{}", ed.to_ss58check()))
            } else if let Some(ec) = self.as_ecdsa() {
                serializer.serialize_str(&format!("ecdsa:0x{}", hex::encode(ec.0)))
            } else if let Some(pq) = self.as_mldsa65() {
                serializer.serialize_str(&pq.to_hex())
            } else if let Some(f512) = self.as_falcon512() {
                serializer.serialize_str(&f512.to_hex())
            } else if let Some(f1024) = self.as_falcon1024() {
                serializer.serialize_str(&f1024.to_hex())
            } else if let Some(rot) = self.as_rotating() {
                serializer.serialize_str(&rot.to_string_repr())
            } else {
                Err(serde::ser::Error::custom("invalid Aura AuthorityId"))
            }
        } else {
            serializer.serialize_bytes(&self.encode())
        }
    }
}

impl<'de> serde::Deserialize<'de> for AuthorityId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            let s = String::deserialize(deserializer)?;
            if s.starts_with("rotating:") {
                let rot =
                    RotatingAuthorityId::from_string_repr(&s).map_err(serde::de::Error::custom)?;
                return Self::from_rotating(rot).map_err(serde::de::Error::custom);
            }
            if let Some(ed_rest) = s.strip_prefix("ed25519:") {
                if let Some(hex_body) = ed_rest
                    .strip_prefix("0x")
                    .or_else(|| ed_rest.strip_prefix("0X"))
                {
                    let bytes = hex::decode(hex_body).map_err(serde::de::Error::custom)?;
                    let arr: [u8; 32] = bytes
                        .try_into()
                        .map_err(|_| serde::de::Error::custom("invalid Ed25519 key length"))?;
                    return Ok(Self::from_ed25519(ed25519::Public::from_raw(arr)));
                }
                let pk = ed25519::Public::from_ss58check(ed_rest).map_err(|e| {
                    serde::de::Error::custom(format!("invalid Ed25519 SS58 Aura key: {e:?}"))
                })?;
                return Ok(Self::from_ed25519(pk));
            }
            if let Some(ec_rest) = s.strip_prefix("ecdsa:") {
                let hex_body = ec_rest
                    .strip_prefix("0x")
                    .or_else(|| ec_rest.strip_prefix("0X"))
                    .unwrap_or(ec_rest);
                let bytes = hex::decode(hex_body).map_err(serde::de::Error::custom)?;
                let arr: [u8; 33] = bytes
                    .try_into()
                    .map_err(|_| serde::de::Error::custom("invalid ECDSA 33-byte key length"))?;
                return Ok(Self::from_ecdsa(ecdsa::Public::from_raw(arr)));
            }
            if let Some(sr_rest) = s.strip_prefix("sr25519:") {
                let pk = sr25519::Public::from_ss58check(sr_rest).map_err(|e| {
                    serde::de::Error::custom(format!("invalid Sr25519 SS58 Aura key: {e:?}"))
                })?;
                return Ok(Self::from_sr25519(pk));
            }
            if let Some(hex_body) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                let bytes = hex::decode(hex_body).map_err(serde::de::Error::custom)?;
                return match bytes.len() {
                    32 => {
                        let arr: [u8; 32] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid Sr25519 key length"))?;
                        Ok(Self::from_sr25519(sr25519::Public::from_raw(arr)))
                    }
                    33 => {
                        let arr: [u8; 33] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid ECDSA key length"))?;
                        Ok(Self::from_ecdsa(ecdsa::Public::from_raw(arr)))
                    }
                    mldsa65::PUBLIC_KEY_LEN => {
                        let arr: [u8; mldsa65::PUBLIC_KEY_LEN] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid ML-DSA-65 key"))?;
                        Ok(Self::from_mldsa65(mldsa65::Public::from_raw(arr)))
                    }
                    falcon::PUBLIC_KEY_LEN_512 => {
                        let arr: [u8; falcon::PUBLIC_KEY_LEN_512] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid Falcon-512 key"))?;
                        Ok(Self::from_falcon512(falcon::Public512::from_raw(arr)))
                    }
                    falcon::PUBLIC_KEY_LEN_1024 => {
                        let arr: [u8; falcon::PUBLIC_KEY_LEN_1024] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid Falcon-1024 key"))?;
                        Ok(Self::from_falcon1024(falcon::Public1024::from_raw(arr)))
                    }
                    other => Err(serde::de::Error::custom(format!(
                        "unsupported Aura hex key length {other}"
                    ))),
                };
            }
            let pk = sr25519::Public::from_ss58check(&s)
                .map_err(|e| serde::de::Error::custom(format!("invalid SS58 Aura key: {e:?}")))?;
            Ok(Self::from_sr25519(pk))
        } else {
            let bytes = Vec::<u8>::deserialize(deserializer)?;
            Self::decode(&mut &bytes[..]).map_err(serde::de::Error::custom)
        }
    }
}

/// Unified Aura seal signature supporting raw 64-byte Sr25519 seals plus tagged seals for Ed25519,
/// ECDSA, ML-DSA-65, Falcon-512, and Falcon-1024.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthoritySignature([u8; RAW_SIGNATURE_LEN]);

impl AuthoritySignature {
    pub fn from_sr25519(sig: sr25519::Signature) -> Self {
        let mut raw = [0u8; RAW_SIGNATURE_LEN];
        raw[0] = TAG_SIG_SR25519;
        if let Some(dst) = raw.get_mut(1..65) {
            dst.copy_from_slice(&sig.0);
        }
        Self(raw)
    }

    pub fn from_ed25519(sig: ed25519::Signature) -> Self {
        let mut raw = [0u8; RAW_SIGNATURE_LEN];
        raw[0] = TAG_SIG_ED25519;
        if let Some(dst) = raw.get_mut(1..65) {
            dst.copy_from_slice(&sig.0);
        }
        Self(raw)
    }

    pub fn from_ecdsa(sig: ecdsa::Signature) -> Self {
        let mut raw = [0u8; RAW_SIGNATURE_LEN];
        raw[0] = TAG_SIG_ECDSA;
        if let Some(dst) = raw.get_mut(1..66) {
            dst.copy_from_slice(&sig.0);
        }
        Self(raw)
    }

    pub fn from_mldsa65(sig: mldsa65::Signature) -> Self {
        let mut raw = [0u8; RAW_SIGNATURE_LEN];
        raw[0] = TAG_SIG_MLDSA65;
        if let Some(dst) = raw.get_mut(1..RAW_SIGNATURE_LEN) {
            dst.copy_from_slice(&sig.0);
        }
        Self(raw)
    }

    pub fn from_falcon512(sig: falcon::Signature512) -> Self {
        let mut raw = [0u8; RAW_SIGNATURE_LEN];
        raw[0] = TAG_SIG_FALCON512;
        if let Some(dst) = raw.get_mut(1..667) {
            dst.copy_from_slice(&sig.0);
        }
        Self(raw)
    }

    pub fn from_falcon1024(sig: falcon::Signature1024) -> Self {
        let mut raw = [0u8; RAW_SIGNATURE_LEN];
        raw[0] = TAG_SIG_FALCON1024;
        if let Some(dst) = raw.get_mut(1..1281) {
            dst.copy_from_slice(&sig.0);
        }
        Self(raw)
    }

    pub fn as_sr25519(&self) -> Option<sr25519::Signature> {
        if self.0.first().copied() != Some(TAG_SIG_SR25519) {
            return None;
        }
        let bytes: [u8; 64] = self.0.get(1..65)?.try_into().ok()?;
        Some(sr25519::Signature::from_raw(bytes))
    }

    pub fn as_ed25519(&self) -> Option<ed25519::Signature> {
        if self.0.first().copied() != Some(TAG_SIG_ED25519) {
            return None;
        }
        let bytes: [u8; 64] = self.0.get(1..65)?.try_into().ok()?;
        Some(ed25519::Signature::from_raw(bytes))
    }

    pub fn as_ecdsa(&self) -> Option<ecdsa::Signature> {
        if self.0.first().copied() != Some(TAG_SIG_ECDSA) {
            return None;
        }
        let bytes: [u8; 65] = self.0.get(1..66)?.try_into().ok()?;
        Some(ecdsa::Signature::from_raw(bytes))
    }

    pub fn as_mldsa65(&self) -> Option<mldsa65::Signature> {
        if self.0.first().copied() != Some(TAG_SIG_MLDSA65) {
            return None;
        }
        let bytes: [u8; mldsa65::SIGNATURE_LEN] =
            self.0.get(1..RAW_SIGNATURE_LEN)?.try_into().ok()?;
        Some(mldsa65::Signature::from_raw(bytes))
    }

    pub fn as_falcon512(&self) -> Option<falcon::Signature512> {
        if self.0.first().copied() != Some(TAG_SIG_FALCON512) {
            return None;
        }
        let bytes: [u8; falcon::SIGNATURE_LEN_512] = self.0.get(1..667)?.try_into().ok()?;
        Some(falcon::Signature512::from_raw(bytes))
    }

    pub fn as_falcon1024(&self) -> Option<falcon::Signature1024> {
        if self.0.first().copied() != Some(TAG_SIG_FALCON1024) {
            return None;
        }
        let bytes: [u8; falcon::SIGNATURE_LEN_1024] = self.0.get(1..1281)?.try_into().ok()?;
        Some(falcon::Signature1024::from_raw(bytes))
    }

    /// Borrow the raw signature bytes (without the leading tag byte).
    pub fn raw_sig_slice(&self) -> Option<&[u8]> {
        match self.0.first().copied()? {
            TAG_SIG_SR25519 | TAG_SIG_ED25519 => self.0.get(1..65),
            TAG_SIG_ECDSA => self.0.get(1..66),
            TAG_SIG_MLDSA65 => self.0.get(1..RAW_SIGNATURE_LEN),
            TAG_SIG_FALCON512 => self.0.get(1..667),
            TAG_SIG_FALCON1024 => self.0.get(1..1281),
            _ => None,
        }
    }

    /// Construct an [`AuthoritySignature`] from a concrete [`ConsensusKeyProfile`] and raw
    /// signature bytes (`64`, `65`, `666`, `1280`, or `3309` bytes).
    pub fn from_profile_and_raw(
        profile: ConsensusKeyProfile,
        raw_sig: &[u8],
    ) -> Result<Self, &'static str> {
        match profile {
            ConsensusKeyProfile::ClassicalSr25519 | ConsensusKeyProfile::RotatingSr25519 => {
                let bytes: [u8; 64] = raw_sig
                    .try_into()
                    .map_err(|_| "expected 64-byte Sr25519 signature")?;
                Ok(Self::from_sr25519(sr25519::Signature::from_raw(bytes)))
            }
            ConsensusKeyProfile::ClassicalEd25519 | ConsensusKeyProfile::RotatingEd25519 => {
                let bytes: [u8; 64] = raw_sig
                    .try_into()
                    .map_err(|_| "expected 64-byte Ed25519 signature")?;
                Ok(Self::from_ed25519(ed25519::Signature::from_raw(bytes)))
            }
            ConsensusKeyProfile::ClassicalEcdsa => {
                let bytes: [u8; 65] = raw_sig
                    .try_into()
                    .map_err(|_| "expected 65-byte ECDSA signature")?;
                Ok(Self::from_ecdsa(ecdsa::Signature::from_raw(bytes)))
            }
            ConsensusKeyProfile::FixedMlDsa65 | ConsensusKeyProfile::RotatingMlDsa65 => {
                let bytes: [u8; mldsa65::SIGNATURE_LEN] = raw_sig
                    .try_into()
                    .map_err(|_| "expected 3309-byte ML-DSA-65 signature")?;
                Ok(Self::from_mldsa65(mldsa65::Signature::from_raw(bytes)))
            }
            ConsensusKeyProfile::FixedFalcon512 | ConsensusKeyProfile::RotatingFalcon512 => {
                let bytes: [u8; falcon::SIGNATURE_LEN_512] = raw_sig
                    .try_into()
                    .map_err(|_| "expected 666-byte Falcon-512 signature")?;
                Ok(Self::from_falcon512(falcon::Signature512::from_raw(bytes)))
            }
            ConsensusKeyProfile::FixedFalcon1024 | ConsensusKeyProfile::RotatingFalcon1024 => {
                let bytes: [u8; falcon::SIGNATURE_LEN_1024] = raw_sig
                    .try_into()
                    .map_err(|_| "expected 1280-byte Falcon-1024 signature")?;
                Ok(Self::from_falcon1024(falcon::Signature1024::from_raw(
                    bytes,
                )))
            }
        }
    }
}

impl core::fmt::Debug for AuthoritySignature {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if let Some(sr) = self.as_sr25519() {
            write!(f, "AuraSr25519Sig(0x{})", hex::encode(&sr.0[..8]))
        } else if let Some(ed) = self.as_ed25519() {
            write!(f, "AuraEd25519Sig(0x{})", hex::encode(&ed.0[..8]))
        } else if let Some(ec) = self.as_ecdsa() {
            write!(f, "AuraEcdsaSig(0x{})", hex::encode(&ec.0[..8]))
        } else if let Some(pq) = self.as_mldsa65() {
            write!(f, "Aura({pq:?})")
        } else if let Some(f512) = self.as_falcon512() {
            write!(f, "Aura({f512:?})")
        } else if let Some(f1024) = self.as_falcon1024() {
            write!(f, "Aura({f1024:?})")
        } else {
            write!(f, "AuraInvalidSig")
        }
    }
}

impl TryFrom<&[u8]> for AuthoritySignature {
    type Error = ();

    fn try_from(data: &[u8]) -> Result<Self, ()> {
        match data.len() {
            64 => {
                let bytes: [u8; 64] = data.try_into().map_err(|_| ())?;
                Ok(Self::from_sr25519(sr25519::Signature::from_raw(bytes)))
            }
            65 if data.first().copied() == Some(TAG_SIG_ED25519) => {
                let bytes: [u8; 64] = data.get(1..65).ok_or(())?.try_into().map_err(|_| ())?;
                Ok(Self::from_ed25519(ed25519::Signature::from_raw(bytes)))
            }
            66 if data.first().copied() == Some(TAG_SIG_ECDSA) => {
                let bytes: [u8; 65] = data.get(1..66).ok_or(())?.try_into().map_err(|_| ())?;
                Ok(Self::from_ecdsa(ecdsa::Signature::from_raw(bytes)))
            }
            667 if data.first().copied() == Some(TAG_SIG_FALCON512) => {
                let bytes: [u8; falcon::SIGNATURE_LEN_512] =
                    data.get(1..667).ok_or(())?.try_into().map_err(|_| ())?;
                Ok(Self::from_falcon512(falcon::Signature512::from_raw(bytes)))
            }
            1281 if data.first().copied() == Some(TAG_SIG_FALCON1024) => {
                let bytes: [u8; falcon::SIGNATURE_LEN_1024] =
                    data.get(1..1281).ok_or(())?.try_into().map_err(|_| ())?;
                Ok(Self::from_falcon1024(falcon::Signature1024::from_raw(
                    bytes,
                )))
            }
            RAW_SIGNATURE_LEN => {
                let arr: [u8; RAW_SIGNATURE_LEN] = data.try_into().map_err(|_| ())?;
                let used = match arr.first().copied() {
                    Some(TAG_SIG_SR25519 | TAG_SIG_ED25519) => 65,
                    Some(TAG_SIG_ECDSA) => 66,
                    Some(TAG_SIG_MLDSA65) => RAW_SIGNATURE_LEN,
                    Some(TAG_SIG_FALCON512) => 667,
                    Some(TAG_SIG_FALCON1024) => 1281,
                    _ => return Err(()),
                };
                if arr.get(used..).ok_or(())?.iter().all(|b| *b == 0) {
                    Ok(Self(arr))
                } else {
                    Err(())
                }
            }
            _ => Err(()),
        }
    }
}

impl TryFrom<Vec<u8>> for AuthoritySignature {
    type Error = ();

    fn try_from(data: Vec<u8>) -> Result<Self, ()> {
        Self::try_from(data.as_slice())
    }
}

impl Encode for AuthoritySignature {
    fn size_hint(&self) -> usize {
        match self.0.first().copied() {
            Some(TAG_SIG_SR25519) => 64,
            Some(TAG_SIG_ED25519) => 65,
            Some(TAG_SIG_ECDSA) => 66,
            Some(TAG_SIG_MLDSA65) => RAW_SIGNATURE_LEN,
            Some(TAG_SIG_FALCON512) => 667,
            Some(TAG_SIG_FALCON1024) => 1281,
            _ => RAW_SIGNATURE_LEN,
        }
    }

    fn encode_to<T: Output + ?Sized>(&self, dest: &mut T) {
        if let Some(sr) = self.as_sr25519() {
            dest.write(&sr.0);
        } else if let Some(ed) = self.as_ed25519() {
            dest.push_byte(TAG_SIG_ED25519);
            dest.write(&ed.0);
        } else if let Some(ec) = self.as_ecdsa() {
            dest.push_byte(TAG_SIG_ECDSA);
            dest.write(&ec.0);
        } else if let Some(pq) = self.as_mldsa65() {
            dest.push_byte(TAG_SIG_MLDSA65);
            dest.write(&pq.0);
        } else if let Some(f512) = self.as_falcon512() {
            dest.push_byte(TAG_SIG_FALCON512);
            dest.write(&f512.0);
        } else if let Some(f1024) = self.as_falcon1024() {
            dest.push_byte(TAG_SIG_FALCON1024);
            dest.write(&f1024.0);
        } else {
            dest.write(&self.0);
        }
    }
}

impl Decode for AuthoritySignature {
    fn decode<I: Input>(input: &mut I) -> Result<Self, CodecError> {
        match input.remaining_len()? {
            Some(64) => {
                let mut sig = [0u8; 64];
                input.read(&mut sig)?;
                Ok(Self::from_sr25519(sr25519::Signature::from_raw(sig)))
            }
            Some(65) => {
                if input.read_byte()? != TAG_SIG_ED25519 {
                    return Err("Invalid Ed25519 Aura seal signature tag".into());
                }
                let mut sig = [0u8; 64];
                input.read(&mut sig)?;
                Ok(Self::from_ed25519(ed25519::Signature::from_raw(sig)))
            }
            Some(66) => {
                if input.read_byte()? != TAG_SIG_ECDSA {
                    return Err("Invalid ECDSA Aura seal signature tag".into());
                }
                let mut sig = [0u8; 65];
                input.read(&mut sig)?;
                Ok(Self::from_ecdsa(ecdsa::Signature::from_raw(sig)))
            }
            Some(667) => {
                if input.read_byte()? != TAG_SIG_FALCON512 {
                    return Err("Invalid Falcon-512 Aura seal signature tag".into());
                }
                let mut sig = [0u8; falcon::SIGNATURE_LEN_512];
                input.read(&mut sig)?;
                Ok(Self::from_falcon512(falcon::Signature512::from_raw(sig)))
            }
            Some(1281) => {
                if input.read_byte()? != TAG_SIG_FALCON1024 {
                    return Err("Invalid Falcon-1024 Aura seal signature tag".into());
                }
                let mut sig = [0u8; falcon::SIGNATURE_LEN_1024];
                input.read(&mut sig)?;
                Ok(Self::from_falcon1024(falcon::Signature1024::from_raw(sig)))
            }
            Some(RAW_SIGNATURE_LEN) => {
                if input.read_byte()? != TAG_SIG_MLDSA65 {
                    return Err("Invalid ML-DSA-65 Aura seal signature tag".into());
                }
                let mut sig = [0u8; mldsa65::SIGNATURE_LEN];
                input.read(&mut sig)?;
                Ok(Self::from_mldsa65(mldsa65::Signature::from_raw(sig)))
            }
            _ => Err("Invalid Aura seal signature length".into()),
        }
    }
}

impl codec::EncodeLike for AuthoritySignature {}

impl DecodeWithMemTracking for AuthoritySignature {}

impl TypeInfo for AuthoritySignature {
    type Identity = Self;

    fn type_info() -> Type {
        Type::builder()
            .path(Path::new("AuthoritySignature", module_path!()))
            .variant(
                Variants::new()
                    .variant("Sr25519", |v| {
                        v.index(TAG_SIG_SR25519)
                            .fields(Fields::unnamed().field(|f| f.ty::<sr25519::Signature>()))
                    })
                    .variant("Ed25519", |v| {
                        v.index(TAG_SIG_ED25519)
                            .fields(Fields::unnamed().field(|f| f.ty::<ed25519::Signature>()))
                    })
                    .variant("Ecdsa", |v| {
                        v.index(TAG_SIG_ECDSA)
                            .fields(Fields::unnamed().field(|f| f.ty::<ecdsa::Signature>()))
                    })
                    .variant("MlDsa65", |v| {
                        v.index(TAG_SIG_MLDSA65)
                            .fields(Fields::unnamed().field(|f| f.ty::<mldsa65::Signature>()))
                    })
                    .variant("Falcon512", |v| {
                        v.index(TAG_SIG_FALCON512)
                            .fields(Fields::unnamed().field(|f| f.ty::<falcon::Signature512>()))
                    })
                    .variant("Falcon1024", |v| {
                        v.index(TAG_SIG_FALCON1024)
                            .fields(Fields::unnamed().field(|f| f.ty::<falcon::Signature1024>()))
                    }),
            )
    }
}

fn verify_aura(id: &AuthorityId, msg: &[u8], signature: &AuthoritySignature) -> bool {
    if let (Some(pk), Some(sig)) = (id.as_sr25519(), signature.as_sr25519()) {
        return sp_io::crypto::sr25519_verify(&sig, msg, &pk);
    }
    if let (Some(pk), Some(sig)) = (id.as_ed25519(), signature.as_ed25519()) {
        return sp_io::crypto::ed25519_verify(&sig, msg, &pk);
    }
    if let (Some(pk), Some(sig)) = (id.as_ecdsa(), signature.as_ecdsa()) {
        return sp_io::crypto::ecdsa_verify(&sig, msg, &pk);
    }
    if let (Some(pk), Some(sig)) = (id.as_mldsa65(), signature.as_mldsa65()) {
        return mldsa65::verify(&pk, msg, &sig);
    }
    if let (Some(pk), Some(sig)) = (id.as_falcon512(), signature.as_falcon512()) {
        return falcon::verify_512(hashed_falcon::FIXED_ALGORITHM_512, &pk, msg, &sig);
    }
    if let (Some(pk), Some(sig)) = (id.as_falcon1024(), signature.as_falcon1024()) {
        return falcon::verify_1024(hashed_falcon::FIXED_ALGORITHM_1024, &pk, msg, &sig);
    }
    if let Some(rot) = id.as_rotating() {
        let Some(profile) = rot.consensus_profile() else {
            return false;
        };
        let expected_tag = match profile {
            ConsensusKeyProfile::RotatingSr25519 => TAG_SIG_SR25519,
            ConsensusKeyProfile::RotatingEd25519 => TAG_SIG_ED25519,
            ConsensusKeyProfile::RotatingMlDsa65 => TAG_SIG_MLDSA65,
            ConsensusKeyProfile::RotatingFalcon512 => TAG_SIG_FALCON512,
            ConsensusKeyProfile::RotatingFalcon1024 => TAG_SIG_FALCON1024,
            _ => return false,
        };
        if signature.0.first().copied() != Some(expected_tag) {
            return false;
        }
        let Some(raw_sig) = signature.raw_sig_slice() else {
            return false;
        };
        return verify_rotating_signature(&rot, msg, raw_sig);
    }
    false
}

impl RuntimeAppPublic for AuthorityId {
    const ID: KeyTypeId = KEY_TYPE;
    type Signature = AuthoritySignature;

    fn all() -> Vec<Self> {
        sp_io::crypto::sr25519_public_keys(KEY_TYPE)
            .into_iter()
            .map(Self::from_sr25519)
            .collect()
    }

    fn generate_pair(seed: Option<Vec<u8>>) -> Self {
        Self::from_sr25519(sp_io::crypto::sr25519_generate(KEY_TYPE, seed))
    }

    fn sign<M: AsRef<[u8]>>(&self, msg: &M) -> Option<Self::Signature> {
        if let Some(pk) = self.as_sr25519() {
            return sp_io::crypto::sr25519_sign(KEY_TYPE, &pk, msg.as_ref())
                .map(AuthoritySignature::from_sr25519);
        }
        if let Some(pk) = self.as_ed25519() {
            return sp_io::crypto::ed25519_sign(KEY_TYPE, &pk, msg.as_ref())
                .map(AuthoritySignature::from_ed25519);
        }
        if let Some(pk) = self.as_ecdsa() {
            return sp_io::crypto::ecdsa_sign(KEY_TYPE, &pk, msg.as_ref())
                .map(AuthoritySignature::from_ecdsa);
        }
        None
    }

    fn verify<M: AsRef<[u8]>>(&self, msg: &M, signature: &Self::Signature) -> bool {
        verify_aura(self, msg.as_ref(), signature)
    }

    fn generate_proof_of_possession(&mut self) -> Option<Self::Signature> {
        None
    }

    fn verify_proof_of_possession(&self, _pop: &Self::Signature) -> bool {
        false
    }

    fn to_raw_vec(&self) -> Vec<u8> {
        self.0.to_vec()
    }
}

// ============================================================================
// Client (`std`) `sc-consensus-aura` `Pair` / `AppPublic` / `AppSignature` wiring
// ============================================================================

impl AsRef<[u8]> for AuthorityId {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(feature = "std")]
impl AsMut<[u8]> for AuthorityId {
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

#[cfg(feature = "std")]
impl TryFrom<&[u8]> for AuthorityId {
    type Error = ();

    fn try_from(data: &[u8]) -> Result<Self, ()> {
        Self::from_raw_bytes(data).map_err(|_| ())
    }
}

#[cfg(feature = "std")]
impl ByteArray for AuthorityId {
    const LEN: usize = RAW_PUBLIC_LEN;
}

#[cfg(feature = "std")]
impl CryptoType for AuthorityId {
    type Pair = AuthorityPair;
}

#[cfg(feature = "std")]
impl Derive for AuthorityId {
    fn derive<Iter: Iterator<Item = DeriveJunction>>(&self, _path: Iter) -> Option<Self> {
        None
    }
}

#[cfg(feature = "std")]
impl Public for AuthorityId {}

#[cfg(feature = "std")]
impl IsWrappedBy<AuthorityId> for AuthorityId {
    fn from_ref(r: &Self) -> &Self {
        r
    }

    fn from_mut(m: &mut Self) -> &mut Self {
        m
    }
}

#[cfg(feature = "std")]
impl AppCrypto for AuthorityId {
    const ID: KeyTypeId = KEY_TYPE;
    const CRYPTO_ID: CryptoTypeId = CRYPTO_ID;
    type Public = AuthorityId;
    type Signature = AuthoritySignature;
    type Pair = AuthorityPair;
}

#[cfg(feature = "std")]
impl AppPublic for AuthorityId {
    type Generic = AuthorityId;
}

#[cfg(feature = "std")]
impl AsRef<[u8]> for AuthoritySignature {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(feature = "std")]
impl AsMut<[u8]> for AuthoritySignature {
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

#[cfg(feature = "std")]
impl ByteArray for AuthoritySignature {
    const LEN: usize = RAW_SIGNATURE_LEN;
}

#[cfg(feature = "std")]
impl CryptoType for AuthoritySignature {
    type Pair = AuthorityPair;
}

#[cfg(feature = "std")]
impl Signature for AuthoritySignature {}

#[cfg(feature = "std")]
impl IsWrappedBy<AuthoritySignature> for AuthoritySignature {
    fn from_ref(r: &Self) -> &Self {
        r
    }

    fn from_mut(m: &mut Self) -> &mut Self {
        m
    }
}

#[cfg(feature = "std")]
impl AppCrypto for AuthoritySignature {
    const ID: KeyTypeId = KEY_TYPE;
    const CRYPTO_ID: CryptoTypeId = CRYPTO_ID;
    type Public = AuthorityId;
    type Signature = AuthoritySignature;
    type Pair = AuthorityPair;
}

#[cfg(feature = "std")]
impl AppSignature for AuthoritySignature {
    type Generic = AuthoritySignature;
}

/// Unified Aura authority keypair for `sc-consensus-aura` (`start_aura` / `AuraVerifier`).
#[cfg(feature = "std")]
#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub enum AuthorityPair {
    Sr25519(sr25519::Pair),
    Ed25519(ed25519::Pair),
    Ecdsa(ecdsa::Pair),
    MlDsa65(mldsa65::Pair),
    Falcon512(falcon::Pair512),
    Falcon1024(falcon::Pair1024),
    Rotating {
        id: RotatingAuthorityId,
        key_seed: [u8; 32],
    },
}

#[cfg(feature = "std")]
impl AuthorityPair {
    pub fn from_sr25519(pair: sr25519::Pair) -> Self {
        Self::Sr25519(pair)
    }

    pub fn from_ed25519(pair: ed25519::Pair) -> Self {
        Self::Ed25519(pair)
    }

    pub fn from_ecdsa(pair: ecdsa::Pair) -> Self {
        Self::Ecdsa(pair)
    }

    pub fn from_mldsa65(pair: mldsa65::Pair) -> Self {
        Self::MlDsa65(pair)
    }

    pub fn from_falcon512(pair: falcon::Pair512) -> Self {
        Self::Falcon512(pair)
    }

    pub fn from_falcon1024(pair: falcon::Pair1024) -> Self {
        Self::Falcon1024(pair)
    }

    pub fn from_rotating(id: RotatingAuthorityId, key_seed: [u8; 32]) -> Self {
        Self::Rotating { id, key_seed }
    }
}

#[cfg(feature = "std")]
impl CryptoType for AuthorityPair {
    type Pair = AuthorityPair;
}

#[cfg(feature = "std")]
impl IsWrappedBy<AuthorityPair> for AuthorityPair {
    fn from_ref(r: &Self) -> &Self {
        r
    }

    fn from_mut(m: &mut Self) -> &mut Self {
        m
    }
}

#[cfg(feature = "std")]
impl Pair for AuthorityPair {
    type Public = AuthorityId;
    type Seed = [u8; 32];
    type Signature = AuthoritySignature;

    fn from_seed_slice(seed: &[u8]) -> Result<Self, SecretStringError> {
        let seed_arr: [u8; 32] = seed
            .try_into()
            .map_err(|_| SecretStringError::InvalidSeedLength)?;
        Ok(Self::MlDsa65(mldsa65::Pair::from_seed(seed_arr)))
    }

    fn derive<Iter: Iterator<Item = DeriveJunction>>(
        &self,
        path: Iter,
        seed: Option<Self::Seed>,
    ) -> Result<(Self, Option<Self::Seed>), DeriveError> {
        match self {
            Self::Sr25519(pair) => {
                let (derived, out_seed) = pair.derive(path, seed)?;
                Ok((Self::Sr25519(derived), out_seed))
            }
            Self::Ed25519(pair) => {
                let (derived, out_seed) = pair.derive(path, seed)?;
                Ok((Self::Ed25519(derived), out_seed))
            }
            Self::Ecdsa(pair) => {
                let (derived, out_seed) = pair.derive(path, seed)?;
                Ok((Self::Ecdsa(derived), out_seed))
            }
            _ => Err(DeriveError::SoftKeyInPath),
        }
    }

    fn public(&self) -> Self::Public {
        match self {
            Self::Sr25519(pair) => AuthorityId::from_sr25519(pair.public()),
            Self::Ed25519(pair) => AuthorityId::from_ed25519(pair.public()),
            Self::Ecdsa(pair) => AuthorityId::from_ecdsa(pair.public()),
            Self::MlDsa65(pair) => AuthorityId::from_mldsa65(pair.public()),
            Self::Falcon512(pair) => AuthorityId::from_falcon512(pair.public()),
            Self::Falcon1024(pair) => AuthorityId::from_falcon1024(pair.public()),
            Self::Rotating { id, .. } => AuthorityId::from_rotating(id.clone()).unwrap_or_default(),
        }
    }

    fn sign(&self, message: &[u8]) -> Self::Signature {
        match self {
            Self::Sr25519(pair) => AuthoritySignature::from_sr25519(pair.sign(message)),
            Self::Ed25519(pair) => AuthoritySignature::from_ed25519(pair.sign(message)),
            Self::Ecdsa(pair) => AuthoritySignature::from_ecdsa(pair.sign(message)),
            Self::MlDsa65(pair) => pair
                .sign(message)
                .map(AuthoritySignature::from_mldsa65)
                .unwrap_or(AuthoritySignature([0u8; RAW_SIGNATURE_LEN])),
            Self::Falcon512(pair) => pair
                .sign(message)
                .map(AuthoritySignature::from_falcon512)
                .unwrap_or(AuthoritySignature([0u8; RAW_SIGNATURE_LEN])),
            Self::Falcon1024(pair) => pair
                .sign(message)
                .map(AuthoritySignature::from_falcon1024)
                .unwrap_or(AuthoritySignature([0u8; RAW_SIGNATURE_LEN])),
            Self::Rotating { id, key_seed } => {
                let Some(profile) = id.consensus_profile() else {
                    return AuthoritySignature([0u8; RAW_SIGNATURE_LEN]);
                };
                crate::rotating::wallet::sign_consensus_with_key_seed(profile, key_seed, message)
                    .and_then(|raw| AuthoritySignature::from_profile_and_raw(profile, &raw))
                    .unwrap_or(AuthoritySignature([0u8; RAW_SIGNATURE_LEN]))
            }
        }
    }

    fn verify<M: AsRef<[u8]>>(sig: &Self::Signature, message: M, pubkey: &Self::Public) -> bool {
        verify_aura(pubkey, message.as_ref(), sig)
    }

    fn to_raw_vec(&self) -> Vec<u8> {
        match self {
            Self::Sr25519(pair) => pair.to_raw_vec(),
            Self::Ed25519(pair) => pair.to_raw_vec(),
            Self::Ecdsa(pair) => pair.to_raw_vec(),
            Self::MlDsa65(pair) => pair.seed().to_vec(),
            Self::Falcon512(pair) => pair.seed().to_vec(),
            Self::Falcon1024(pair) => pair.seed().to_vec(),
            Self::Rotating { key_seed, .. } => key_seed.to_vec(),
        }
    }
}

#[cfg(feature = "std")]
impl AppCrypto for AuthorityPair {
    const ID: KeyTypeId = KEY_TYPE;
    const CRYPTO_ID: CryptoTypeId = CRYPTO_ID;
    type Public = AuthorityId;
    type Signature = AuthoritySignature;
    type Pair = AuthorityPair;
}

#[cfg(feature = "std")]
impl AppPair for AuthorityPair {
    type Generic = AuthorityPair;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::rotating::{descriptor_account_id, wallet};
    use sp_consensus_aura::digests::CompatibleDigestItem;
    use sp_runtime::DigestItem;

    #[test]
    fn all_eleven_key_types_seal_decode_verify_and_serde_in_aura() {
        let msg = [0x42u8; 32];
        let master = [0x77u8; 32];

        let mut pairs: Vec<(ConsensusKeyProfile, AuthorityPair, usize)> = vec![
            (
                ConsensusKeyProfile::ClassicalSr25519,
                AuthorityPair::from_sr25519(sr25519::Pair::from_seed(&[1u8; 32])),
                64,
            ),
            (
                ConsensusKeyProfile::ClassicalEd25519,
                AuthorityPair::from_ed25519(ed25519::Pair::from_seed(&[2u8; 32])),
                65,
            ),
            (
                ConsensusKeyProfile::ClassicalEcdsa,
                AuthorityPair::from_ecdsa(ecdsa::Pair::from_seed(&[3u8; 32])),
                66,
            ),
            (
                ConsensusKeyProfile::FixedMlDsa65,
                AuthorityPair::from_mldsa65(mldsa65::Pair::from_seed([4u8; 32])),
                3310,
            ),
            (
                ConsensusKeyProfile::FixedFalcon512,
                AuthorityPair::from_falcon512(
                    falcon::Pair512::from_seed([5u8; 32]).expect("falcon512"),
                ),
                667,
            ),
            (
                ConsensusKeyProfile::FixedFalcon1024,
                AuthorityPair::from_falcon1024(
                    falcon::Pair1024::from_seed([6u8; 32]).expect("falcon1024"),
                ),
                1281,
            ),
        ];

        for (profile, wire_len) in [
            (ConsensusKeyProfile::RotatingSr25519, 64),
            (ConsensusKeyProfile::RotatingEd25519, 65),
            (ConsensusKeyProfile::RotatingMlDsa65, 3310),
            (ConsensusKeyProfile::RotatingFalcon512, 667),
            (ConsensusKeyProfile::RotatingFalcon1024, 1281),
        ] {
            let (_idx, desc, pk0) =
                wallet::resolve_wallet_identity_with_mode(&master, profile, true)
                    .expect("resolve rotating");
            let seed0 = wallet::derive_wallet_seed(&master, profile, 0).expect("seed0");
            let rot = RotatingAuthorityId::new(descriptor_account_id(&desc), profile, 0, pk0)
                .expect("rot");
            pairs.push((profile, AuthorityPair::from_rotating(rot, *seed0), wire_len));
        }

        assert_eq!(pairs.len(), 11);

        for (profile, pair, expected_wire_len) in pairs {
            let id = pair.public();
            assert_eq!(id.profile(), Some(profile));

            // Raw 1996-byte roundtrip
            assert_eq!(
                AuthorityId::from_raw_bytes(id.raw_bytes()).expect("from_raw_bytes"),
                id
            );
            // Compact SCALE roundtrip (every variant >= 33B so disjoint from legacy 32B)
            let encoded = id.encode();
            assert!(encoded.len() >= 33);
            assert_eq!(AuthorityId::decode(&mut &encoded[..]).expect("decode"), id);
            // JSON serde roundtrip
            let json = serde_json::to_string(&id).expect("json ser");
            assert_eq!(
                serde_json::from_str::<AuthorityId>(&json).expect("json de"),
                id
            );

            // Seal encode / DigestItem roundtrip / verify
            let sig = pair.sign(&msg);
            assert_eq!(sig.encode().len(), expected_wire_len, "profile {profile:?}");
            let seal =
                <DigestItem as CompatibleDigestItem<AuthoritySignature>>::aura_seal(sig.clone());
            let decoded =
                <DigestItem as CompatibleDigestItem<AuthoritySignature>>::as_aura_seal(&seal)
                    .expect("decode aura seal");
            assert_eq!(decoded, sig);
            assert!(
                AuthorityPair::verify(&decoded, msg, &id),
                "verify {profile:?}"
            );
            assert!(
                !AuthorityPair::verify(&decoded, [0x00u8; 32], &id),
                "tamper reject {profile:?}"
            );
        }
    }
}
