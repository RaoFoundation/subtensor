//! Pluggable post-quantum primitives for Subtensor consensus and account signatures.
#![cfg_attr(not(feature = "std"), no_std)]
#![allow(clippy::arithmetic_side_effects)]
extern crate alloc;

use alloc::{boxed::Box, vec::Vec};
#[cfg(feature = "serde")]
use alloc::{format, string::String};
use codec::{Decode, DecodeWithMemTracking, Encode, EncodeLike, MaxEncodedLen};
use fips204::traits::{KeyGen as _, SerDes as _, Signer as _, Verifier as _};
use fips205::traits::{KeyGen, SerDes, Signer as _, Verifier as _};
use rand_core::CryptoRngCore;
use scale_info::TypeInfo;
use sha3::{
    Shake256,
    digest::{ExtendableOutput, Update, XofReader},
};
#[cfg(feature = "serde")]
use sp_core::crypto::Ss58Codec;
use sp_core::crypto::{
    ByteArray, CryptoType, CryptoTypeId, Derive, DeriveError, DeriveJunction, SecretStringError,
};

pub const SLH_DSA_SHAKE_128S_SEED_LEN: usize = 48;
pub const SLH_DSA_SHAKE_128S_PUBLIC_LEN: usize = 32;
pub const SLH_DSA_SHAKE_128S_SIGNATURE_LEN: usize = 7856;
pub const SLH_DERIVATION_DOMAIN: &[u8] = b"bittensor/slh-dsa-shake-128s/v1";
pub const PQ_TRANSACTION_CONTEXT: &[u8] = b"bittensor/pq-keys/v1/transaction";
pub const AURA_CONTEXT: &[u8] = b"bittensor/consensus/aura/v1";
pub const GRANDPA_CONTEXT: &[u8] = b"bittensor/consensus/grandpa/v1";
pub const POP_CONTEXT: &[u8] = b"bittensor/consensus/pop/v1";
pub const PQ_CRYPTO_ID: CryptoTypeId = CryptoTypeId(*b"ml01");

/// Common interface for consensus schemes. All verification is portable no_std code.
pub trait PqConsensusScheme {
    const NAME: &'static str;
    const PUBLIC_LEN: usize;
    const SIGNATURE_LEN: usize;
    const SEED_LEN: usize;
    fn public_from_seed(seed: &[u8]) -> Option<Vec<u8>>;
    fn sign(
        seed: &[u8],
        message: &[u8],
        context: &[u8],
        randomness: Option<&mut dyn CryptoRngCore>,
    ) -> Option<Vec<u8>>;
    fn verify(public: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool;
}

pub struct SlhDsaShake128s;
pub struct MlDsa44;
pub struct MlDsa65;
pub struct MlDsa87;

macro_rules! ml_dsa_scheme {
    ($name:ident, $module:ident, $label:literal, $public_len:expr, $signature_len:expr) => {
        impl PqConsensusScheme for $name {
            const NAME: &'static str = $label;
            const PUBLIC_LEN: usize = $public_len;
            const SIGNATURE_LEN: usize = $signature_len;
            const SEED_LEN: usize = 32;

            fn public_from_seed(seed: &[u8]) -> Option<Vec<u8>> {
                let seed = <[u8; 32]>::try_from(seed).ok()?;
                Some(
                    fips204::$module::KG::keygen_from_seed(&seed)
                        .0
                        .into_bytes()
                        .to_vec(),
                )
            }

            fn sign(
                seed: &[u8],
                message: &[u8],
                context: &[u8],
                randomness: Option<&mut dyn CryptoRngCore>,
            ) -> Option<Vec<u8>> {
                let seed = <[u8; 32]>::try_from(seed).ok()?;
                let (_, sk) = fips204::$module::KG::keygen_from_seed(&seed);
                let signature = match randomness {
                    Some(mut rng) => sk.try_sign_with_rng(&mut rng, message, context),
                    None => sk.try_sign_with_seed(&[0; 32], message, context),
                }
                .ok()?;
                Some(signature.to_vec())
            }

            fn verify(public: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
                let Ok(public) = <[u8; $public_len]>::try_from(public) else {
                    return false;
                };
                let Ok(signature) = <[u8; $signature_len]>::try_from(signature) else {
                    return false;
                };
                let Ok(key) = fips204::$module::PublicKey::try_from_bytes(public) else {
                    return false;
                };
                key.verify(message, &signature, context)
            }
        }
    };
}

ml_dsa_scheme!(MlDsa44, ml_dsa_44, "ml-dsa-44", 1312, 2420);
ml_dsa_scheme!(MlDsa65, ml_dsa_65, "ml-dsa-65", 1952, 3309);
ml_dsa_scheme!(MlDsa87, ml_dsa_87, "ml-dsa-87", 2592, 4627);

/// Scheme tag carried by every post-quantum authority key and signature.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
#[codec(crate = codec)]
#[repr(u8)]
pub enum ConsensusSchemeId {
    SlhDsaShake128s = 1,
    MlDsa44 = 2,
    MlDsa65 = 3,
    MlDsa87 = 4,
}

impl ConsensusSchemeId {
    pub fn public_len(self) -> usize {
        match self {
            Self::SlhDsaShake128s => SlhDsaShake128s::PUBLIC_LEN,
            Self::MlDsa44 => MlDsa44::PUBLIC_LEN,
            Self::MlDsa65 => MlDsa65::PUBLIC_LEN,
            Self::MlDsa87 => MlDsa87::PUBLIC_LEN,
        }
    }

    pub fn signature_len(self) -> usize {
        match self {
            Self::SlhDsaShake128s => SlhDsaShake128s::SIGNATURE_LEN,
            Self::MlDsa44 => MlDsa44::SIGNATURE_LEN,
            Self::MlDsa65 => MlDsa65::SIGNATURE_LEN,
            Self::MlDsa87 => MlDsa87::SIGNATURE_LEN,
        }
    }

    pub fn public_from_seed(self, seed: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::SlhDsaShake128s => SlhDsaShake128s::public_from_seed(seed),
            Self::MlDsa44 => MlDsa44::public_from_seed(seed),
            Self::MlDsa65 => MlDsa65::public_from_seed(seed),
            Self::MlDsa87 => MlDsa87::public_from_seed(seed),
        }
    }

    pub fn sign(
        self,
        seed: &[u8],
        message: &[u8],
        context: &[u8],
        randomness: Option<&mut dyn CryptoRngCore>,
    ) -> Option<Vec<u8>> {
        match self {
            Self::SlhDsaShake128s => SlhDsaShake128s::sign(seed, message, context, randomness),
            Self::MlDsa44 => MlDsa44::sign(seed, message, context, randomness),
            Self::MlDsa65 => MlDsa65::sign(seed, message, context, randomness),
            Self::MlDsa87 => MlDsa87::sign(seed, message, context, randomness),
        }
    }

    pub fn verify(self, public: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
        match self {
            Self::SlhDsaShake128s => SlhDsaShake128s::verify(public, message, context, signature),
            Self::MlDsa44 => MlDsa44::verify(public, message, context, signature),
            Self::MlDsa65 => MlDsa65::verify(public, message, context, signature),
            Self::MlDsa87 => MlDsa87::verify(public, message, context, signature),
        }
    }
}

/// Legacy Sr25519/Ed25519 keys whose first byte collides with a wire tag are
/// escaped with `0x80`; all other legacy keys retain their raw 32-byte encoding.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, TypeInfo)]
pub enum PqAuthorityId {
    Legacy([u8; 32]),
    Pq {
        scheme: ConsensusSchemeId,
        public: Vec<u8>,
    },
}

impl PqAuthorityId {
    pub fn new(scheme: ConsensusSchemeId, public: Vec<u8>) -> Option<Self> {
        (public.len() == scheme.public_len()).then_some(Self::Pq { scheme, public })
    }

    pub fn scheme(&self) -> Option<ConsensusSchemeId> {
        match self {
            Self::Legacy(_) => None,
            Self::Pq { scheme, .. } => Some(*scheme),
        }
    }

    pub fn legacy_bytes(&self) -> Option<&[u8; 32]> {
        match self {
            Self::Legacy(bytes) => Some(bytes),
            Self::Pq { .. } => None,
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        self.as_ref()
    }

    /// Decode authorities returned by a runtime predating `PqConsensusApi`.
    /// Such responses are always an exact list of untagged 32-byte keys.
    pub fn decode_legacy_authorities(bytes: &[u8]) -> Option<Vec<Self>> {
        let mut input = bytes;
        let count = codec::Compact::<u32>::decode(&mut input).ok()?;
        let count = usize::try_from(count.0).ok()?;
        (input.len() == count.checked_mul(32)?).then_some(())?;
        let mut authorities = Vec::with_capacity(count);
        for _ in 0..count {
            let mut key = [0; 32];
            codec::Input::read(&mut input, &mut key).ok()?;
            authorities.push(Self::Legacy(key));
        }
        Some(authorities)
    }

    /// Decode weighted authorities returned by a runtime predating
    /// `PqGrandpaConsensusApi` without interpreting key bytes as scheme tags.
    pub fn decode_legacy_weighted_authorities(bytes: &[u8]) -> Option<Vec<(Self, u64)>> {
        let mut input = bytes;
        let result = Self::decode_legacy_weighted_authorities_from(&mut input)?;
        input.is_empty().then_some(result)
    }

    /// Consume an exact legacy weighted list from a larger digest payload,
    /// leaving subsequent digest fields in `input`.
    pub fn decode_legacy_weighted_authorities_from(input: &mut &[u8]) -> Option<Vec<(Self, u64)>> {
        let count = codec::Compact::<u32>::decode(input).ok()?;
        let count = usize::try_from(count.0).ok()?;
        (input.len() >= count.checked_mul(40)?).then_some(())?;
        let mut authorities = Vec::with_capacity(count);
        for _ in 0..count {
            let mut key = [0; 32];
            let mut weight = [0; 8];
            codec::Input::read(input, &mut key).ok()?;
            codec::Input::read(input, &mut weight).ok()?;
            authorities.push((Self::Legacy(key), u64::from_le_bytes(weight)));
        }
        Some(authorities)
    }

    pub fn to_raw_vec(&self) -> Vec<u8> {
        self.encode()
    }

    /// Decode a full encoded authority, rejecting trailing bytes.
    pub fn from_raw_vec(bytes: &[u8]) -> Option<Self> {
        if bytes.len() == 32 {
            Some(Self::Legacy(bytes.try_into().ok()?))
        } else {
            codec::DecodeAll::decode_all(&mut &bytes[..]).ok()
        }
    }
}

impl sp_core::crypto::CryptoType for PqAuthorityId {
    type Pair = slh_dsa::Pair;
}

// PQ authority signing dispatches through `Keystore::sign_with` directly:
// the stock `AppCrypto` interface cannot represent these variable-size pairs.
impl sp_core::crypto::Derive for PqAuthorityId {}

impl ByteArray for PqAuthorityId {
    const LEN: usize = 1 + MlDsa87::PUBLIC_LEN;

    fn from_slice(data: &[u8]) -> Result<Self, ()> {
        Self::from_raw_vec(data).ok_or(())
    }
}

impl AsMut<[u8]> for PqAuthorityId {
    fn as_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Legacy(bytes) => bytes,
            Self::Pq { public, .. } => public,
        }
    }
}

impl sp_core::crypto::Public for PqAuthorityId {}

impl AsRef<[u8]> for PqAuthorityId {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Legacy(bytes) => bytes,
            Self::Pq { public, .. } => public,
        }
    }
}

#[cfg(feature = "std")]
impl std::fmt::Display for PqAuthorityId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use sp_core::crypto::Ss58Codec;
        match self {
            // Raw 32-byte authorities keep the SS58 text they always had.
            Self::Legacy(bytes) => write!(
                formatter,
                "{}",
                sp_core::crypto::AccountId32::new(*bytes).to_ss58check()
            ),
            Self::Pq { .. } => write!(formatter, "0x{}", hex::encode(self.encode())),
        }
    }
}

impl From<[u8; 32]> for PqAuthorityId {
    fn from(value: [u8; 32]) -> Self {
        Self::Legacy(value)
    }
}

/// Legacy session/benchmark fixtures retain their original 32-byte encoding.
impl From<sp_core::sr25519::Public> for PqAuthorityId {
    fn from(value: sp_core::sr25519::Public) -> Self {
        Self::Legacy(value.into())
    }
}

/// Legacy GRANDPA fixtures likewise retain their original 32-byte encoding.
impl From<sp_core::ed25519::Public> for PqAuthorityId {
    fn from(value: sp_core::ed25519::Public) -> Self {
        Self::Legacy(value.into())
    }
}

impl TryFrom<&[u8]> for PqAuthorityId {
    type Error = ();
    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        if bytes.len() == 32 {
            Ok(Self::Legacy(bytes.try_into().map_err(|_| ())?))
        } else {
            <Self as codec::DecodeAll>::decode_all(&mut &bytes[..]).map_err(|_| ())
        }
    }
}

impl Encode for PqAuthorityId {
    fn size_hint(&self) -> usize {
        match self {
            Self::Legacy(bytes) => 32 + usize::from((0x80..=0x84).contains(&bytes[0])),
            Self::Pq { public, .. } => 1 + public.len(),
        }
    }

    fn encode_to<T: codec::Output + ?Sized>(&self, dest: &mut T) {
        match self {
            Self::Legacy(bytes) => {
                if (0x80..=0x84).contains(&bytes[0]) {
                    dest.push_byte(0x80);
                }
                dest.write(bytes);
            }
            Self::Pq { scheme, public } => {
                dest.push_byte((*scheme as u8).saturating_add(0x80));
                dest.write(public);
            }
        }
    }
}

impl Decode for PqAuthorityId {
    fn decode<I: codec::Input>(input: &mut I) -> Result<Self, codec::Error> {
        let tag = input.read_byte()?;
        // 0x80 escapes legacy keys whose first byte is in the tag range. All
        // other legacy keys retain their original raw 32-byte representation.
        if tag == 0x80 {
            let mut bytes = [0; 32];
            input.read(&mut bytes)?;
            if !(0x80..=0x84).contains(&bytes[0]) {
                return Err("non-canonical escaped legacy authority key".into());
            }
            return Ok(Self::Legacy(bytes));
        }
        let Some(scheme) = (match tag {
            0x81 => Some(ConsensusSchemeId::SlhDsaShake128s),
            0x82 => Some(ConsensusSchemeId::MlDsa44),
            0x83 => Some(ConsensusSchemeId::MlDsa65),
            0x84 => Some(ConsensusSchemeId::MlDsa87),
            _ => None,
        }) else {
            let mut bytes = [tag; 32];
            input.read(&mut bytes[1..])?;
            return Ok(Self::Legacy(bytes));
        };
        let mut public = alloc::vec![0; scheme.public_len()];
        input.read(&mut public)?;
        Ok(Self::Pq { scheme, public })
    }
}
impl EncodeLike for PqAuthorityId {}
impl DecodeWithMemTracking for PqAuthorityId {}
impl MaxEncodedLen for PqAuthorityId {
    fn max_encoded_len() -> usize {
        1 + MlDsa87::PUBLIC_LEN
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for PqAuthorityId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("0x{}", hex::encode(self.encode())))
    }
}
#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for PqAuthorityId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AuthorityVisitor;

        impl<'de> serde::de::Visitor<'de> for AuthorityVisitor {
            type Value = PqAuthorityId;

            fn expecting(&self, formatter: &mut core::fmt::Formatter) -> core::fmt::Result {
                formatter.write_str(
                    "a hex string, legacy SS58 address, or byte sequence containing a consensus authority",
                )
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if let Some(encoded) = value.strip_prefix("0x") {
                    let bytes = hex::decode(encoded).map_err(E::custom)?;
                    return PqAuthorityId::from_raw_vec(&bytes)
                        .ok_or_else(|| E::custom("invalid consensus authority"));
                }
                // FRAME benchmark presets retain legacy SS58 authorities. The
                // generic Ss58Codec implementation assumes a fixed-size public
                // key, so use its conventional 32-byte implementation only for
                // this legacy representation. PQ strings remain strict hex.
                sp_core::sr25519::Public::from_ss58check(value)
                    .map(PqAuthorityId::from)
                    .map_err(|_| E::custom("invalid legacy SS58 authority"))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }

            fn visit_bytes<E: serde::de::Error>(self, value: &[u8]) -> Result<Self::Value, E> {
                PqAuthorityId::from_raw_vec(value)
                    .ok_or_else(|| E::custom("invalid consensus authority"))
            }

            fn visit_byte_buf<E: serde::de::Error>(self, value: Vec<u8>) -> Result<Self::Value, E> {
                self.visit_bytes(&value)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> Result<Self::Value, A::Error> {
                let mut bytes = Vec::with_capacity(sequence.size_hint().unwrap_or(0));
                while let Some(byte) = sequence.next_element::<u8>()? {
                    bytes.push(byte);
                }
                self.visit_bytes(&bytes)
            }
        }

        deserializer.deserialize_any(AuthorityVisitor)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
#[codec(crate = codec)]
pub struct PqAuthoritySignature {
    pub scheme: ConsensusSchemeId,
    pub signature: Vec<u8>,
}
impl PqAuthoritySignature {
    pub fn new(scheme: ConsensusSchemeId, signature: Vec<u8>) -> Option<Self> {
        (signature.len() == scheme.signature_len()).then_some(Self { scheme, signature })
    }
}
impl AsRef<[u8]> for PqAuthoritySignature {
    fn as_ref(&self) -> &[u8] {
        &self.signature
    }
}

// The stock runtime-offchain interface cannot express the required Aura and
// GRANDPA signing contexts. PQ authority signing is deliberately restricted to
// the explicit `Keystore::sign_with` node paths and author RPC.

impl PqConsensusScheme for SlhDsaShake128s {
    const NAME: &'static str = "slh-dsa-shake-128s";
    const PUBLIC_LEN: usize = 32;
    const SIGNATURE_LEN: usize = 7856;
    const SEED_LEN: usize = 48;

    fn public_from_seed(seed: &[u8]) -> Option<Vec<u8>> {
        Some(slh_keygen(seed).ok()?.0.into_bytes().to_vec())
    }

    fn sign(
        seed: &[u8],
        message: &[u8],
        context: &[u8],
        randomness: Option<&mut dyn CryptoRngCore>,
    ) -> Option<Vec<u8>> {
        let (_, sk) = slh_keygen(seed).ok()?;
        let signature = match randomness {
            Some(mut rng) => sk.try_sign_with_rng(&mut rng, message, context, true),
            None => sk.try_sign_deterministic(message, context),
        }
        .ok()?;
        Some(signature.to_vec())
    }

    fn verify(public: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
        let Ok(public) = <[u8; 32]>::try_from(public) else {
            return false;
        };
        let Ok(signature) = <[u8; 7856]>::try_from(signature) else {
            return false;
        };
        let Ok(key) = fips205::slh_dsa_shake_128s::PublicKey::try_from_bytes(public) else {
            return false;
        };
        key.verify(message, &signature, context)
    }
}

/// New consensus authorities default to ML-DSA-44. Sudo/account keys may still use SLH-DSA.
pub type ConsensusScheme = MlDsa44;

pub fn derive_seed(mini_secret: &[u8; 32]) -> [u8; 48] {
    let mut shake = Shake256::default();
    shake.update(SLH_DERIVATION_DOMAIN);
    shake.update(mini_secret);
    let mut result = [0; 48];
    shake.finalize_xof().read(&mut result);
    result
}

pub fn slh_keygen(
    seed: &[u8],
) -> Result<
    (
        fips205::slh_dsa_shake_128s::PublicKey,
        fips205::slh_dsa_shake_128s::PrivateKey,
    ),
    SecretStringError,
> {
    let seed = <[u8; 48]>::try_from(seed).map_err(|_| SecretStringError::InvalidSeedLength)?;
    let (a, b, c) = {
        let mut a = [0; 16];
        let mut b = [0; 16];
        let mut c = [0; 16];
        a.copy_from_slice(seed.get(..16).ok_or(SecretStringError::InvalidSeedLength)?);
        b.copy_from_slice(
            seed.get(16..32)
                .ok_or(SecretStringError::InvalidSeedLength)?,
        );
        c.copy_from_slice(
            seed.get(32..48)
                .ok_or(SecretStringError::InvalidSeedLength)?,
        );
        (a, b, c)
    };
    Ok(fips205::slh_dsa_shake_128s::KG::keygen_from_seed(
        &a, &b, &c,
    ))
}

pub mod slh_dsa {
    use super::*;
    pub const CRYPTO_ID: CryptoTypeId = CryptoTypeId(*b"slh1");

    #[derive(
        Clone,
        Copy,
        Eq,
        PartialEq,
        Ord,
        PartialOrd,
        Hash,
        Encode,
        Decode,
        DecodeWithMemTracking,
        MaxEncodedLen,
        TypeInfo,
    )]
    #[codec(crate = codec)]
    pub struct Public(pub [u8; 32]);

    #[derive(Clone)]
    pub struct Seed(pub [u8; 48]);
    impl Default for Seed {
        fn default() -> Self {
            Self([0; 48])
        }
    }
    impl AsRef<[u8]> for Seed {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }
    impl AsMut<[u8]> for Seed {
        fn as_mut(&mut self) -> &mut [u8] {
            &mut self.0
        }
    }
    impl From<[u8; 48]> for Seed {
        fn from(value: [u8; 48]) -> Self {
            Self(value)
        }
    }

    #[derive(Clone, Eq, PartialEq, Hash, Encode, Decode, DecodeWithMemTracking)]
    #[codec(crate = codec)]
    pub struct Signature(pub Box<[u8; 7856]>);

    // Metadata-only representation. Consensus signatures retain their raw,
    // fixed-length SCALE encoding; legacy clients cannot index a 7,856-byte
    // fixed array even when constructing an unrelated call decoder.
    impl TypeInfo for Signature {
        type Identity = Self;

        fn type_info() -> scale_info::Type {
            use scale_info::{Path, Type, TypeDefSequence, meta_type};
            Type::new(
                Path::new("Signature", module_path!()),
                [],
                TypeDefSequence::new(meta_type::<u8>()),
                Default::default(),
            )
        }
    }

    #[derive(Clone)]
    pub struct Pair {
        seed: [u8; 48],
        public: Public,
    }

    impl core::fmt::Debug for Public {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "{:?}", sp_core::hexdisplay::HexDisplay::from(&self.0))
        }
    }
    impl core::fmt::Debug for Signature {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "SlhSignature({} bytes)", self.0.len())
        }
    }
    impl core::fmt::Display for Public {
        #[cfg(feature = "serde")]
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "{}", self.to_ss58check())
        }
        #[cfg(not(feature = "serde"))]
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            core::fmt::Debug::fmt(self, f)
        }
    }
    impl Default for Signature {
        fn default() -> Self {
            Self(Box::new([0; 7856]))
        }
    }
    impl AsRef<[u8]> for Public {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }
    impl AsMut<[u8]> for Public {
        fn as_mut(&mut self) -> &mut [u8] {
            &mut self.0
        }
    }
    impl AsRef<[u8]> for Signature {
        fn as_ref(&self) -> &[u8] {
            self.0.as_slice()
        }
    }
    impl AsMut<[u8]> for Signature {
        fn as_mut(&mut self) -> &mut [u8] {
            self.0.as_mut_slice()
        }
    }
    impl From<[u8; 32]> for Public {
        fn from(value: [u8; 32]) -> Self {
            Self(value)
        }
    }
    impl From<[u8; 7856]> for Signature {
        fn from(value: [u8; 7856]) -> Self {
            Self(Box::new(value))
        }
    }
    impl<'a> TryFrom<&'a [u8]> for Public {
        type Error = ();
        fn try_from(data: &'a [u8]) -> Result<Self, ()> {
            Ok(Self(data.try_into().map_err(|_| ())?))
        }
    }
    impl<'a> TryFrom<&'a [u8]> for Signature {
        type Error = ();
        fn try_from(data: &'a [u8]) -> Result<Self, ()> {
            Ok(Self(Box::new(data.try_into().map_err(|_| ())?)))
        }
    }
    impl ByteArray for Public {
        const LEN: usize = 32;
    }
    impl ByteArray for Signature {
        const LEN: usize = 7856;
    }
    impl MaxEncodedLen for Signature {
        fn max_encoded_len() -> usize {
            7856
        }
    }
    impl CryptoType for Public {
        type Pair = Pair;
    }
    impl CryptoType for Signature {
        type Pair = Pair;
    }
    impl CryptoType for Pair {
        type Pair = Pair;
    }
    impl sp_core::crypto::Public for Public {}
    impl sp_core::crypto::Signature for Signature {}
    impl Derive for Pair {}
    impl Derive for Public {}
    impl Derive for Signature {}
    impl sp_core::proof_of_possession::NonAggregatable for Pair {}
    #[cfg(any(feature = "std", feature = "full_crypto"))]
    impl Pair {
        #[allow(clippy::expect_used)]
        #[cfg(any(feature = "std", feature = "full_crypto"))]
        pub fn sign_with_context(&self, message: &[u8], context: &[u8]) -> Signature {
            let (_, sk) = slh_keygen(&self.seed).expect("48-byte seed validated by constructor");
            #[cfg(feature = "std")]
            let sig = sk
                .try_sign(message, context, true)
                .expect("OS RNG and a valid FIPS context");
            #[cfg(all(not(feature = "std"), feature = "full_crypto"))]
            let sig = sk
                .try_sign_deterministic(message, context)
                .expect("valid FIPS context");
            sig.into()
        }
    }

    impl sp_core::crypto::Pair for Pair {
        type Public = Public;
        type Seed = Seed;
        type Signature = Signature;
        fn from_phrase(
            phrase: &str,
            password: Option<&str>,
        ) -> Result<(Self, Self::Seed), SecretStringError> {
            let (_, seed) = sp_core::sr25519::Pair::from_phrase(phrase, password)?;
            let derived = Seed(derive_seed(&seed));
            Ok((Self::from_seed(&derived), derived))
        }
        fn derive<Iter: Iterator<Item = DeriveJunction>>(
            &self,
            path: Iter,
            seed: Option<Self::Seed>,
        ) -> Result<(Self, Option<Self::Seed>), DeriveError> {
            let mut seed = seed.map_or(self.seed, |seed| seed.0);
            for junction in path {
                if junction.is_soft() {
                    return Err(DeriveError::SoftKeyInPath);
                }
                seed = derive_seed(&derive_junction_seed(&seed, &junction.unwrap_inner()));
            }
            Ok((Self::from_seed(&Seed(seed)), Some(Seed(seed))))
        }
        fn from_seed_slice(seed: &[u8]) -> Result<Self, SecretStringError> {
            let seed =
                <[u8; 48]>::try_from(seed).map_err(|_| SecretStringError::InvalidSeedLength)?;
            let public = Public(slh_keygen(&seed)?.0.into_bytes());
            Ok(Self { seed, public })
        }
        #[cfg(any(feature = "std", feature = "full_crypto"))]
        fn sign(&self, message: &[u8]) -> Signature {
            self.sign_with_context(message, &[])
        }
        fn verify<M: AsRef<[u8]>>(sig: &Signature, message: M, public: &Public) -> bool {
            SlhDsaShake128s::verify(public.as_ref(), message.as_ref(), &[], sig.as_ref())
        }
        fn public(&self) -> Public {
            self.public
        }
        fn to_raw_vec(&self) -> Vec<u8> {
            self.seed.to_vec()
        }
    }

    impl sp_application_crypto::RuntimePublic for Public {
        type Signature = Signature;
        fn all(_key_type: sp_core::crypto::KeyTypeId) -> Vec<Self> {
            // SLH secrets are served by the node-side PqKeystore wrapper. Exposing a
            // fabricated empty key set here would let session generation lose validators.
            Vec::new()
        }
        fn generate_pair(_key_type: sp_core::crypto::KeyTypeId, _seed: Option<Vec<u8>>) -> Self {
            panic!("SLH keys must be generated through the node-side PqKeystore")
        }
        fn sign<M: AsRef<[u8]>>(
            &self,
            _key_type: sp_core::crypto::KeyTypeId,
            _msg: &M,
        ) -> Option<Signature> {
            None
        }
        fn verify<M: AsRef<[u8]>>(&self, msg: &M, signature: &Signature) -> bool {
            <Pair as sp_core::crypto::Pair>::verify(signature, msg, self)
        }
        fn generate_proof_of_possession(
            &mut self,
            _key_type: sp_core::crypto::KeyTypeId,
        ) -> Option<Signature> {
            None
        }
        fn verify_proof_of_possession(&self, pop: &Signature) -> bool {
            let message = <Pair as sp_core::proof_of_possession::NonAggregatable>::proof_of_possession_statement(self);
            SlhDsaShake128s::verify(self.as_ref(), &message, POP_CONTEXT, pop.as_ref())
        }
        fn to_raw_vec(&self) -> Vec<u8> {
            self.0.to_vec()
        }
    }
}

fn derive_junction_seed(seed: &[u8; 48], junction: &[u8; 32]) -> [u8; 32] {
    let mut shake = Shake256::default();
    shake.update(b"bittensor/slh-dsa-shake-128s/hdkd/v1");
    shake.update(seed);
    shake.update(junction);
    let mut out = [0; 32];
    shake.finalize_xof().read(&mut out);
    out
}

pub mod aura {
    use super::slh_dsa;
    sp_application_crypto::app_crypto!(slh_dsa, sp_application_crypto::key_types::AURA);
}
pub mod grandpa {
    use super::slh_dsa;
    sp_application_crypto::app_crypto!(slh_dsa, sp_application_crypto::key_types::GRANDPA);
}

#[cfg(test)]
mod tests;
