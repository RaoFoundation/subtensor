//! Unified 11-key-type GRANDPA authority primitives implementing
//! `sp_consensus_grandpa::GrandpaAuthorityId`.
//!
//! Pluggable directly into parameterized `pallet-grandpa` and `sc-consensus-grandpa`, supporting
//! all 11 Bittensor wallet/key types:
//! - Classical (3): `Ed25519` (index 0, legacy), `Sr25519` (index 1), `Ecdsa` (index 2)
//! - Fixed PQ (3): `FixedMlDsa65` (index 3), `FixedFalcon512` (index 4), `FixedFalcon1024` (index 5)
//! - Rotating (5): `Rotating(RotatingAuthorityId)` (index 6; profiles `1, 3, 4, 6, 8`)

use crate::{
    falcon, mldsa65,
    rotating::{ConsensusKeyProfile, RotatingAuthorityId, verify_rotating_signature},
};
use alloc::{boxed::Box, format, string::String, vec::Vec};
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_consensus_grandpa::{
    AuthorityId as LegacyGrandpaId, AuthoritySignature as LegacyGrandpaSignature,
    GrandpaAuthorityId as GrandpaAuthorityIdTrait, KEY_TYPE,
};
use sp_core::{
    crypto::{CryptoTypeId, KeyTypeId, Ss58Codec},
    ecdsa, ed25519, sr25519,
};
use sp_runtime::RuntimeAppPublic;
use subtensor_hashed::falcon as hashed_falcon;

/// Unified GRANDPA authority identity supporting all 11 Bittensor wallet/key types.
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
pub enum AuthorityId {
    /// Legacy 32-byte Ed25519 GRANDPA authority key.
    Ed25519(ed25519::Public),
    /// Classical 32-byte Sr25519 GRANDPA authority key.
    Sr25519(sr25519::Public),
    /// Classical 33-byte compressed secp256k1 ECDSA GRANDPA authority key.
    Ecdsa(ecdsa::Public),
    /// Fixed post-quantum 1952-byte ML-DSA-65 (profile 5) GRANDPA authority key.
    MlDsa65(Box<mldsa65::Public>),
    /// Fixed post-quantum 897-byte Falcon-512 (profile 7) GRANDPA authority key.
    Falcon512(Box<falcon::Public512>),
    /// Fixed post-quantum 1793-byte Falcon-1024 (profile 9) GRANDPA authority key.
    Falcon1024(Box<falcon::Public1024>),
    /// Rotating GRANDPA authority key (profiles `1, 3, 4, 6, 8`).
    Rotating(Box<RotatingAuthorityId>),
}

impl AuthorityId {
    pub const fn from_ed25519(pk: ed25519::Public) -> Self {
        Self::Ed25519(pk)
    }

    pub const fn from_sr25519(pk: sr25519::Public) -> Self {
        Self::Sr25519(pk)
    }

    pub const fn from_ecdsa(pk: ecdsa::Public) -> Self {
        Self::Ecdsa(pk)
    }

    pub fn from_mldsa65(pk: mldsa65::Public) -> Self {
        Self::MlDsa65(Box::new(pk))
    }

    pub fn from_falcon512(pk: falcon::Public512) -> Self {
        Self::Falcon512(Box::new(pk))
    }

    pub fn from_falcon1024(pk: falcon::Public1024) -> Self {
        Self::Falcon1024(Box::new(pk))
    }

    pub fn from_rotating(rot: RotatingAuthorityId) -> Result<Self, &'static str> {
        if rot.consensus_profile().is_none() {
            return Err("invalid rotating GRANDPA authority profile or public key length");
        }
        Ok(Self::Rotating(Box::new(rot)))
    }

    pub fn as_ed25519(&self) -> Option<ed25519::Public> {
        match self {
            Self::Ed25519(pk) => Some(*pk),
            _ => None,
        }
    }

    pub fn as_sr25519(&self) -> Option<sr25519::Public> {
        match self {
            Self::Sr25519(pk) => Some(*pk),
            _ => None,
        }
    }

    pub fn as_ecdsa(&self) -> Option<ecdsa::Public> {
        match self {
            Self::Ecdsa(pk) => Some(*pk),
            _ => None,
        }
    }

    pub fn as_mldsa65(&self) -> Option<&mldsa65::Public> {
        match self {
            Self::MlDsa65(pk) => Some(pk),
            _ => None,
        }
    }

    pub fn as_falcon512(&self) -> Option<&falcon::Public512> {
        match self {
            Self::Falcon512(pk) => Some(pk),
            _ => None,
        }
    }

    pub fn as_falcon1024(&self) -> Option<&falcon::Public1024> {
        match self {
            Self::Falcon1024(pk) => Some(pk),
            _ => None,
        }
    }

    pub fn as_rotating(&self) -> Option<&RotatingAuthorityId> {
        match self {
            Self::Rotating(rot) => Some(rot),
            _ => None,
        }
    }

    /// Return the exact [`ConsensusKeyProfile`] of this GRANDPA authority.
    pub fn profile(&self) -> Option<ConsensusKeyProfile> {
        match self {
            Self::Ed25519(_) => Some(ConsensusKeyProfile::ClassicalEd25519),
            Self::Sr25519(_) => Some(ConsensusKeyProfile::ClassicalSr25519),
            Self::Ecdsa(_) => Some(ConsensusKeyProfile::ClassicalEcdsa),
            Self::MlDsa65(_) => Some(ConsensusKeyProfile::FixedMlDsa65),
            Self::Falcon512(_) => Some(ConsensusKeyProfile::FixedFalcon512),
            Self::Falcon1024(_) => Some(ConsensusKeyProfile::FixedFalcon1024),
            Self::Rotating(rot) => rot.consensus_profile(),
        }
    }

    /// Map any of the 11 GRANDPA authority key types to its exact Bittensor 32-byte `AccountId32`.
    pub fn to_id32(&self) -> [u8; 32] {
        match self {
            Self::Ed25519(pk) => pk.0,
            Self::Sr25519(pk) => pk.0,
            Self::Ecdsa(pk) => sp_crypto_hashing::blake2_256(&pk.0),
            Self::MlDsa65(pk) => pk.to_id32(),
            Self::Falcon512(pk) => pk.to_id32(),
            Self::Falcon1024(pk) => pk.to_id32(),
            Self::Rotating(rot) => rot.account,
        }
    }

    /// Canonical underlying signing credential `(base_scheme_tag, raw_public_key_bytes)`.
    /// Two authority entries with the same effective signing credential share one signing key
    /// (e.g. `FixedMlDsa65(pk)` and `RotatingMlDsa65 { public_key: pk }`).
    pub fn effective_signing_credential(&self) -> Option<(u8, &[u8])> {
        Some((
            self.profile()?.base_signing_scheme_tag(),
            self.raw_public_bytes(),
        ))
    }
}

impl core::fmt::Debug for AuthorityId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Ed25519(pk) => write!(f, "GrandpaEd25519(0x{})", hex::encode(&pk.0[..8])),
            Self::Sr25519(pk) => write!(f, "GrandpaSr25519(0x{})", hex::encode(&pk.0[..8])),
            Self::Ecdsa(pk) => write!(f, "GrandpaEcdsa(0x{})", hex::encode(&pk.0[..8])),
            Self::MlDsa65(pk) => write!(f, "Grandpa({})", pk.short_display()),
            Self::Falcon512(pk) => write!(f, "Grandpa({})", pk.short_display()),
            Self::Falcon1024(pk) => write!(f, "Grandpa({})", pk.short_display()),
            Self::Rotating(rot) => write!(f, "Grandpa({})", rot.short_display()),
        }
    }
}

#[cfg(feature = "std")]
impl core::fmt::Display for AuthorityId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Ed25519(pk) => f.write_str(&pk.to_ss58check()),
            Self::Sr25519(pk) => write!(f, "sr25519:{}", pk.to_ss58check()),
            Self::Ecdsa(pk) => write!(f, "ecdsa:0x{}", hex::encode(pk.0)),
            Self::MlDsa65(pk) => f.write_str(&pk.to_hex()),
            Self::Falcon512(pk) => f.write_str(&pk.to_hex()),
            Self::Falcon1024(pk) => f.write_str(&pk.to_hex()),
            Self::Rotating(rot) => f.write_str(&rot.to_string_repr()),
        }
    }
}

impl AsRef<[u8]> for AuthorityId {
    fn as_ref(&self) -> &[u8] {
        self.raw_public_bytes()
    }
}

impl From<ed25519::Public> for AuthorityId {
    fn from(pk: ed25519::Public) -> Self {
        Self::Ed25519(pk)
    }
}

impl From<sr25519::Public> for AuthorityId {
    fn from(pk: sr25519::Public) -> Self {
        Self::Sr25519(pk)
    }
}

impl From<ecdsa::Public> for AuthorityId {
    fn from(pk: ecdsa::Public) -> Self {
        Self::Ecdsa(pk)
    }
}

impl From<LegacyGrandpaId> for AuthorityId {
    fn from(id: LegacyGrandpaId) -> Self {
        let pk: ed25519::Public = id.into();
        Self::Ed25519(pk)
    }
}

impl From<mldsa65::Public> for AuthorityId {
    fn from(pk: mldsa65::Public) -> Self {
        Self::MlDsa65(Box::new(pk))
    }
}

impl From<falcon::Public512> for AuthorityId {
    fn from(pk: falcon::Public512) -> Self {
        Self::Falcon512(Box::new(pk))
    }
}

impl From<falcon::Public1024> for AuthorityId {
    fn from(pk: falcon::Public1024) -> Self {
        Self::Falcon1024(Box::new(pk))
    }
}

impl serde::Serialize for AuthorityId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            match self {
                Self::Ed25519(pk) => serializer.serialize_str(&pk.to_ss58check()),
                Self::Sr25519(pk) => {
                    serializer.serialize_str(&format!("sr25519:{}", pk.to_ss58check()))
                }
                Self::Ecdsa(pk) => {
                    serializer.serialize_str(&format!("ecdsa:0x{}", hex::encode(pk.0)))
                }
                Self::MlDsa65(pk) => serializer.serialize_str(&pk.to_hex()),
                Self::Falcon512(pk) => serializer.serialize_str(&pk.to_hex()),
                Self::Falcon1024(pk) => serializer.serialize_str(&pk.to_hex()),
                Self::Rotating(rot) => serializer.serialize_str(&rot.to_string_repr()),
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
            if let Some(sr_rest) = s.strip_prefix("sr25519:") {
                if let Some(hex_body) = sr_rest
                    .strip_prefix("0x")
                    .or_else(|| sr_rest.strip_prefix("0X"))
                {
                    let bytes = hex::decode(hex_body).map_err(serde::de::Error::custom)?;
                    let arr: [u8; 32] = bytes
                        .try_into()
                        .map_err(|_| serde::de::Error::custom("invalid Sr25519 key length"))?;
                    return Ok(Self::Sr25519(sr25519::Public::from_raw(arr)));
                }
                let pk = sr25519::Public::from_ss58check(sr_rest).map_err(|e| {
                    serde::de::Error::custom(format!("invalid Sr25519 SS58 GRANDPA key: {e:?}"))
                })?;
                return Ok(Self::Sr25519(pk));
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
                return Ok(Self::Ecdsa(ecdsa::Public::from_raw(arr)));
            }
            if let Some(ed_rest) = s.strip_prefix("ed25519:") {
                let pk = ed25519::Public::from_ss58check(ed_rest).map_err(|e| {
                    serde::de::Error::custom(format!("invalid Ed25519 SS58 GRANDPA key: {e:?}"))
                })?;
                return Ok(Self::Ed25519(pk));
            }
            if let Some(hex_body) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                let bytes = hex::decode(hex_body).map_err(serde::de::Error::custom)?;
                return match bytes.len() {
                    32 => {
                        let arr: [u8; 32] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid Ed25519 key length"))?;
                        Ok(Self::Ed25519(ed25519::Public::from_raw(arr)))
                    }
                    33 => {
                        let arr: [u8; 33] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid ECDSA key length"))?;
                        Ok(Self::Ecdsa(ecdsa::Public::from_raw(arr)))
                    }
                    mldsa65::PUBLIC_KEY_LEN => {
                        let arr: [u8; mldsa65::PUBLIC_KEY_LEN] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid ML-DSA-65 key"))?;
                        Ok(Self::MlDsa65(Box::new(mldsa65::Public::from_raw(arr))))
                    }
                    falcon::PUBLIC_KEY_LEN_512 => {
                        let arr: [u8; falcon::PUBLIC_KEY_LEN_512] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid Falcon-512 key"))?;
                        Ok(Self::Falcon512(Box::new(falcon::Public512::from_raw(arr))))
                    }
                    falcon::PUBLIC_KEY_LEN_1024 => {
                        let arr: [u8; falcon::PUBLIC_KEY_LEN_1024] = bytes
                            .try_into()
                            .map_err(|_| serde::de::Error::custom("invalid Falcon-1024 key"))?;
                        Ok(Self::Falcon1024(Box::new(falcon::Public1024::from_raw(
                            arr,
                        ))))
                    }
                    other => Err(serde::de::Error::custom(format!(
                        "unsupported GRANDPA hex key length {other}"
                    ))),
                };
            }
            let pk = ed25519::Public::from_ss58check(&s).map_err(|e| {
                serde::de::Error::custom(format!("invalid SS58 GRANDPA key: {e:?}"))
            })?;
            Ok(Self::Ed25519(pk))
        } else {
            let bytes = Vec::<u8>::deserialize(deserializer)?;
            Self::decode(&mut &bytes[..]).map_err(serde::de::Error::custom)
        }
    }
}

/// Unified GRANDPA authority signature supporting all 6 concrete signature schemes.
/// Large post-quantum variants are boxed so classical votes do not inflate enum memory size.
#[derive(Clone, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub enum AuthoritySignature {
    Ed25519(ed25519::Signature),
    Sr25519(sr25519::Signature),
    Ecdsa(ecdsa::Signature),
    MlDsa65(Box<mldsa65::Signature>),
    Falcon512(Box<falcon::Signature512>),
    Falcon1024(Box<falcon::Signature1024>),
}

impl core::fmt::Debug for AuthoritySignature {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Ed25519(sig) => write!(f, "GrandpaEd25519Sig(0x{})", hex::encode(&sig.0[..8])),
            Self::Sr25519(sig) => write!(f, "GrandpaSr25519Sig(0x{})", hex::encode(&sig.0[..8])),
            Self::Ecdsa(sig) => write!(f, "GrandpaEcdsaSig(0x{})", hex::encode(&sig.0[..8])),
            Self::MlDsa65(sig) => write!(f, "Grandpa({sig:?})"),
            Self::Falcon512(sig) => write!(f, "Grandpa({sig:?})"),
            Self::Falcon1024(sig) => write!(f, "Grandpa({sig:?})"),
        }
    }
}

impl From<ed25519::Signature> for AuthoritySignature {
    fn from(sig: ed25519::Signature) -> Self {
        Self::Ed25519(sig)
    }
}

impl From<sr25519::Signature> for AuthoritySignature {
    fn from(sig: sr25519::Signature) -> Self {
        Self::Sr25519(sig)
    }
}

impl From<ecdsa::Signature> for AuthoritySignature {
    fn from(sig: ecdsa::Signature) -> Self {
        Self::Ecdsa(sig)
    }
}

impl From<LegacyGrandpaSignature> for AuthoritySignature {
    fn from(sig: LegacyGrandpaSignature) -> Self {
        let raw: ed25519::Signature = sig.into();
        Self::Ed25519(raw)
    }
}

impl From<mldsa65::Signature> for AuthoritySignature {
    fn from(sig: mldsa65::Signature) -> Self {
        Self::MlDsa65(Box::new(sig))
    }
}

impl From<falcon::Signature512> for AuthoritySignature {
    fn from(sig: falcon::Signature512) -> Self {
        Self::Falcon512(Box::new(sig))
    }
}

impl From<falcon::Signature1024> for AuthoritySignature {
    fn from(sig: falcon::Signature1024) -> Self {
        Self::Falcon1024(Box::new(sig))
    }
}

impl RuntimeAppPublic for AuthorityId {
    const ID: KeyTypeId = KEY_TYPE;
    type Signature = AuthoritySignature;

    fn all() -> Vec<Self> {
        sp_io::crypto::ed25519_public_keys(KEY_TYPE)
            .into_iter()
            .map(Self::Ed25519)
            .collect()
    }

    fn generate_pair(seed: Option<Vec<u8>>) -> Self {
        Self::Ed25519(sp_io::crypto::ed25519_generate(KEY_TYPE, seed))
    }

    fn sign<M: AsRef<[u8]>>(&self, msg: &M) -> Option<Self::Signature> {
        match self {
            Self::Ed25519(pk) => sp_io::crypto::ed25519_sign(KEY_TYPE, pk, msg.as_ref())
                .map(AuthoritySignature::Ed25519),
            Self::Sr25519(pk) => sp_io::crypto::sr25519_sign(KEY_TYPE, pk, msg.as_ref())
                .map(AuthoritySignature::Sr25519),
            Self::Ecdsa(pk) => {
                sp_io::crypto::ecdsa_sign(KEY_TYPE, pk, msg.as_ref()).map(AuthoritySignature::Ecdsa)
            }
            _ => None,
        }
    }

    fn verify<M: AsRef<[u8]>>(&self, msg: &M, signature: &Self::Signature) -> bool {
        match (self, signature) {
            (Self::Ed25519(pk), AuthoritySignature::Ed25519(sig)) => {
                sp_io::crypto::ed25519_verify(sig, msg.as_ref(), pk)
            }
            (Self::Sr25519(pk), AuthoritySignature::Sr25519(sig)) => {
                sp_io::crypto::sr25519_verify(sig, msg.as_ref(), pk)
            }
            (Self::Ecdsa(pk), AuthoritySignature::Ecdsa(sig)) => {
                sp_io::crypto::ecdsa_verify(sig, msg.as_ref(), pk)
            }
            (Self::MlDsa65(pk), AuthoritySignature::MlDsa65(sig)) => {
                mldsa65::verify(pk, msg.as_ref(), sig)
            }
            (Self::Falcon512(pk), AuthoritySignature::Falcon512(sig)) => {
                falcon::verify_512(hashed_falcon::FIXED_ALGORITHM_512, pk, msg.as_ref(), sig)
            }
            (Self::Falcon1024(pk), AuthoritySignature::Falcon1024(sig)) => {
                falcon::verify_1024(hashed_falcon::FIXED_ALGORITHM_1024, pk, msg.as_ref(), sig)
            }
            (Self::Rotating(rot), sig) => {
                let Some(profile) = rot.consensus_profile() else {
                    return false;
                };
                let raw_sig: &[u8] = match (profile, sig) {
                    (ConsensusKeyProfile::RotatingSr25519, AuthoritySignature::Sr25519(s)) => &s.0,
                    (ConsensusKeyProfile::RotatingEd25519, AuthoritySignature::Ed25519(s)) => &s.0,
                    (ConsensusKeyProfile::RotatingMlDsa65, AuthoritySignature::MlDsa65(s)) => &s.0,
                    (ConsensusKeyProfile::RotatingFalcon512, AuthoritySignature::Falcon512(s)) => {
                        &s.0
                    }
                    (
                        ConsensusKeyProfile::RotatingFalcon1024,
                        AuthoritySignature::Falcon1024(s),
                    ) => &s.0,
                    _ => return false,
                };
                verify_rotating_signature(rot, msg.as_ref(), raw_sig)
            }
            _ => false,
        }
    }

    fn generate_proof_of_possession(&mut self) -> Option<Self::Signature> {
        None
    }

    fn verify_proof_of_possession(&self, _pop: &Self::Signature) -> bool {
        false
    }

    fn to_raw_vec(&self) -> Vec<u8> {
        self.raw_public_bytes().to_vec()
    }
}

impl GrandpaAuthorityIdTrait for AuthorityId {
    type GrandpaSignature = AuthoritySignature;

    const KEY_TYPE: KeyTypeId = KEY_TYPE;
    const IS_LEGACY_ED25519: bool = false;

    fn crypto_id(&self) -> CryptoTypeId {
        match self {
            Self::Ed25519(_) => ed25519::CRYPTO_ID,
            Self::Sr25519(_) => sr25519::CRYPTO_ID,
            Self::Ecdsa(_) => ecdsa::CRYPTO_ID,
            Self::MlDsa65(_) => mldsa65::CRYPTO_ID,
            Self::Falcon512(_) => falcon::CRYPTO_ID_512,
            Self::Falcon1024(_) => falcon::CRYPTO_ID_1024,
            Self::Rotating(rot) => rot.crypto_id().unwrap_or(mldsa65::ROTATING_CRYPTO_ID),
        }
    }

    fn raw_public_bytes(&self) -> &[u8] {
        match self {
            Self::Ed25519(pk) => &pk.0,
            Self::Sr25519(pk) => &pk.0,
            Self::Ecdsa(pk) => &pk.0,
            Self::MlDsa65(pk) => pk.as_slice(),
            Self::Falcon512(pk) => pk.as_slice(),
            Self::Falcon1024(pk) => pk.as_slice(),
            Self::Rotating(rot) => rot.public_key.as_slice(),
        }
    }

    fn decode_signature(&self, raw: &[u8]) -> Option<Self::GrandpaSignature> {
        match self {
            Self::Ed25519(_) => {
                let bytes: [u8; 64] = raw.try_into().ok()?;
                Some(AuthoritySignature::Ed25519(ed25519::Signature::from_raw(
                    bytes,
                )))
            }
            Self::Sr25519(_) => {
                let bytes: [u8; 64] = raw.try_into().ok()?;
                Some(AuthoritySignature::Sr25519(sr25519::Signature::from_raw(
                    bytes,
                )))
            }
            Self::Ecdsa(_) => {
                let bytes: [u8; 65] = raw.try_into().ok()?;
                Some(AuthoritySignature::Ecdsa(ecdsa::Signature::from_raw(bytes)))
            }
            Self::MlDsa65(_) => {
                let bytes: [u8; mldsa65::SIGNATURE_LEN] = raw.try_into().ok()?;
                Some(AuthoritySignature::MlDsa65(Box::new(
                    mldsa65::Signature::from_raw(bytes),
                )))
            }
            Self::Falcon512(_) => {
                let bytes: [u8; falcon::SIGNATURE_LEN_512] = raw.try_into().ok()?;
                Some(AuthoritySignature::Falcon512(Box::new(
                    falcon::Signature512::from_raw(bytes),
                )))
            }
            Self::Falcon1024(_) => {
                let bytes: [u8; falcon::SIGNATURE_LEN_1024] = raw.try_into().ok()?;
                Some(AuthoritySignature::Falcon1024(Box::new(
                    falcon::Signature1024::from_raw(bytes),
                )))
            }
            Self::Rotating(rot) => match rot.consensus_profile()? {
                ConsensusKeyProfile::RotatingSr25519 => {
                    let bytes: [u8; 64] = raw.try_into().ok()?;
                    Some(AuthoritySignature::Sr25519(sr25519::Signature::from_raw(
                        bytes,
                    )))
                }
                ConsensusKeyProfile::RotatingEd25519 => {
                    let bytes: [u8; 64] = raw.try_into().ok()?;
                    Some(AuthoritySignature::Ed25519(ed25519::Signature::from_raw(
                        bytes,
                    )))
                }
                ConsensusKeyProfile::RotatingMlDsa65 => {
                    let bytes: [u8; mldsa65::SIGNATURE_LEN] = raw.try_into().ok()?;
                    Some(AuthoritySignature::MlDsa65(Box::new(
                        mldsa65::Signature::from_raw(bytes),
                    )))
                }
                ConsensusKeyProfile::RotatingFalcon512 => {
                    let bytes: [u8; falcon::SIGNATURE_LEN_512] = raw.try_into().ok()?;
                    Some(AuthoritySignature::Falcon512(Box::new(
                        falcon::Signature512::from_raw(bytes),
                    )))
                }
                ConsensusKeyProfile::RotatingFalcon1024 => {
                    let bytes: [u8; falcon::SIGNATURE_LEN_1024] = raw.try_into().ok()?;
                    Some(AuthoritySignature::Falcon1024(Box::new(
                        falcon::Signature1024::from_raw(bytes),
                    )))
                }
                _ => None,
            },
        }
    }

    fn from_legacy_ed25519(id: LegacyGrandpaId) -> Option<Self> {
        Some(Self::from(id))
    }

    fn from_legacy_ed25519_sig(sig: LegacyGrandpaSignature) -> Option<Self::GrandpaSignature> {
        Some(AuthoritySignature::from(sig))
    }

    fn as_legacy_ed25519(&self) -> Option<LegacyGrandpaId> {
        match self {
            Self::Ed25519(pk) => Some((*pk).into()),
            _ => None,
        }
    }

    fn as_legacy_ed25519_sig(sig: &Self::GrandpaSignature) -> Option<LegacyGrandpaSignature> {
        match sig {
            AuthoritySignature::Ed25519(raw) => Some((*raw).into()),
            _ => None,
        }
    }

    #[cfg(feature = "std")]
    fn display_id(&self) -> String {
        match self {
            Self::Ed25519(pk) => pk.to_ss58check(),
            Self::Sr25519(pk) => format!("sr25519:{}", pk.to_ss58check()),
            Self::Ecdsa(pk) => format!("ecdsa:0x{}", hex::encode(&pk.0[..8])),
            Self::MlDsa65(pk) => pk.short_display(),
            Self::Falcon512(pk) => pk.short_display(),
            Self::Falcon1024(pk) => pk.short_display(),
            Self::Rotating(rot) => rot.short_display(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::rotating::{descriptor_account_id, wallet};
    use sp_core::Pair as _;

    #[test]
    fn all_eleven_key_types_verify_decode_and_serde_in_grandpa() {
        let msg = b"grandpa-localized-payload";
        let master = [0x88u8; 32];

        let ed_pair = ed25519::Pair::from_seed(&[1u8; 32]);
        let sr_pair = sr25519::Pair::from_seed(&[2u8; 32]);
        let ec_pair = ecdsa::Pair::from_seed(&[3u8; 32]);
        let pq_pair = mldsa65::Pair::from_seed([4u8; 32]);
        let f512_pair = falcon::Pair512::from_seed([5u8; 32]).expect("falcon512");
        let f1024_pair = falcon::Pair1024::from_seed([6u8; 32]).expect("falcon1024");

        let mut cases: Vec<(ConsensusKeyProfile, AuthorityId, Vec<u8>)> = vec![
            (
                ConsensusKeyProfile::ClassicalEd25519,
                AuthorityId::from_ed25519(ed_pair.public()),
                ed_pair.sign(msg).0.to_vec(),
            ),
            (
                ConsensusKeyProfile::ClassicalSr25519,
                AuthorityId::from_sr25519(sr_pair.public()),
                sr_pair.sign(msg).0.to_vec(),
            ),
            (
                ConsensusKeyProfile::ClassicalEcdsa,
                AuthorityId::from_ecdsa(ec_pair.public()),
                ec_pair.sign(msg).0.to_vec(),
            ),
            (
                ConsensusKeyProfile::FixedMlDsa65,
                AuthorityId::from_mldsa65(pq_pair.public()),
                pq_pair.sign(msg).expect("mldsa sign").0.to_vec(),
            ),
            (
                ConsensusKeyProfile::FixedFalcon512,
                AuthorityId::from_falcon512(f512_pair.public()),
                f512_pair.sign(msg).expect("f512 sign").0.to_vec(),
            ),
            (
                ConsensusKeyProfile::FixedFalcon1024,
                AuthorityId::from_falcon1024(f1024_pair.public()),
                f1024_pair.sign(msg).expect("f1024 sign").0.to_vec(),
            ),
        ];

        for profile in [
            ConsensusKeyProfile::RotatingSr25519,
            ConsensusKeyProfile::RotatingEd25519,
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::RotatingFalcon512,
            ConsensusKeyProfile::RotatingFalcon1024,
        ] {
            let (_idx, desc, pk0) =
                wallet::resolve_wallet_identity_with_mode(&master, profile, true)
                    .expect("resolve rotating");
            let seed0 = wallet::derive_wallet_seed(&master, profile, 0).expect("seed0");
            let rot = RotatingAuthorityId::new(descriptor_account_id(&desc), profile, 0, pk0)
                .expect("rot");
            let sig = wallet::sign_consensus_with_key_seed(profile, &seed0, msg).expect("sign");
            cases.push((
                profile,
                AuthorityId::from_rotating(rot).expect("from_rotating"),
                sig,
            ));
        }

        assert_eq!(cases.len(), 11);

        for (profile, id, raw_sig) in cases {
            assert_eq!(id.profile(), Some(profile));
            let sig = id.decode_signature(&raw_sig).expect("decode sig");
            assert!(id.verify_signature(msg, &sig), "verify {profile:?}");
            assert!(
                !id.verify_signature(b"tampered", &sig),
                "tamper {profile:?}"
            );

            // SCALE roundtrip (>= 33B, disjoint from legacy 32B)
            let encoded = id.encode();
            assert!(encoded.len() >= 33);
            assert_eq!(AuthorityId::decode(&mut &encoded[..]).expect("decode"), id);

            // JSON serde roundtrip
            let json = serde_json::to_string(&id).expect("json ser");
            assert_eq!(
                serde_json::from_str::<AuthorityId>(&json).expect("json de"),
                id
            );

            // Legacy conversion only for Ed25519
            if profile == ConsensusKeyProfile::ClassicalEd25519 {
                let leg = id.as_legacy_ed25519().expect("legacy ed25519");
                assert_eq!(AuthorityId::from_legacy_ed25519(leg), Some(id));
            } else {
                assert!(id.as_legacy_ed25519().is_none());
            }
        }
    }
}
