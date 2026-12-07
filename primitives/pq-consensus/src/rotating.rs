//! Unified 11-profile key taxonomy, rotating consensus authority IDs, and exact Bittensor
//! wallet HKDF derivation matching `sdk/bittensor-core` and `pallet-hashed-accounts`.

use crate::{falcon, mldsa65};
use alloc::{format, string::String, vec::Vec};
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_core::{ConstU32, crypto::CryptoTypeId};
use sp_runtime::BoundedVec;
use subtensor_hashed::{
    Descriptor as HashedV1Descriptor, RegistrationDescriptor, Scheme as HashedV1Scheme,
    falcon as hashed_falcon, mldsa as hashed_mldsa,
};

/// Keystore crypto type identifier for rotating Sr25519 consensus keys (profile 1).
pub const ROTATING_SR25519_CRYPTO_ID: CryptoTypeId = CryptoTypeId(*b"rsr2");

/// Keystore crypto type identifier for rotating Ed25519 consensus keys (profile 3).
pub const ROTATING_ED25519_CRYPTO_ID: CryptoTypeId = CryptoTypeId(*b"red2");

/// Maximum active public-key length across all rotating profiles (ML-DSA-65 = 1952 bytes).
pub const MAX_ROTATING_PK_LEN: u32 = 1952;

/// Domain prefix for rotating classical (`RotatingSr25519` / `RotatingEd25519`) consensus
/// signatures — strictly disjoint from `bittensor/hashed/v1/transaction`.
pub const ROTATING_CLASSICAL_DOMAIN: &[u8] = b"bittensor/consensus/rotating/v1";

/// Exact stateless key search bound matching `bittensor-core`'s `STATELESS_KEY_SEARCH_LIMIT`.
pub const STATELESS_KEY_SEARCH_LIMIT: u64 = 256;

/// Exact wallet key role byte matching `bittensor-core`'s `ROLE_TRANSACTION`.
pub const WALLET_ROLE_TRANSACTION: u8 = 0;

/// Exact existing HKDF derivation salts from `sdk/bittensor-core`.
pub const HASHED_V1_DERIVATION_SALT: &[u8] = b"bittensor/hashed/v1/derive";
pub const MLDSA_V2_DERIVATION_SALT: &[u8] = b"bittensor/ms/v2/derive";
pub const FALCON_V1_DERIVATION_SALT: &[u8] = b"bittensor/falcon/v1/derive";

/// Compute the domain-separated 32-byte digest signed by rotating classical consensus keys.
pub fn rotating_classical_signing_digest(msg: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(ROTATING_CLASSICAL_DOMAIN.len().saturating_add(msg.len()));
    buf.extend_from_slice(ROTATING_CLASSICAL_DOMAIN);
    buf.extend_from_slice(msg);
    sp_crypto_hashing::blake2_256(&buf)
}

/// All 11 Bittensor key profiles supported in both Aura and GRANDPA consensus.
#[derive(
    Clone,
    Copy,
    Debug,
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
    serde::Serialize,
    serde::Deserialize,
)]
pub enum ConsensusKeyProfile {
    #[codec(index = 1)]
    RotatingSr25519 = 1,
    #[codec(index = 3)]
    RotatingEd25519 = 3,
    #[codec(index = 4)]
    RotatingMlDsa65 = 4,
    #[codec(index = 5)]
    FixedMlDsa65 = 5,
    #[codec(index = 6)]
    RotatingFalcon512 = 6,
    #[codec(index = 7)]
    FixedFalcon512 = 7,
    #[codec(index = 8)]
    RotatingFalcon1024 = 8,
    #[codec(index = 9)]
    FixedFalcon1024 = 9,
    #[codec(index = 10)]
    ClassicalEd25519 = 10,
    #[codec(index = 11)]
    ClassicalSr25519 = 11,
    #[codec(index = 12)]
    ClassicalEcdsa = 12,
}

/// All 3 classical non-rotating profiles.
pub const CLASSICAL_PROFILES: [ConsensusKeyProfile; 3] = [
    ConsensusKeyProfile::ClassicalSr25519,
    ConsensusKeyProfile::ClassicalEd25519,
    ConsensusKeyProfile::ClassicalEcdsa,
];

/// All 8 post-quantum and rotating profiles (3 fixed PQ + 5 rotating).
pub const PQ_AND_ROTATING_PROFILES: [ConsensusKeyProfile; 8] = [
    ConsensusKeyProfile::RotatingSr25519,
    ConsensusKeyProfile::RotatingEd25519,
    ConsensusKeyProfile::RotatingMlDsa65,
    ConsensusKeyProfile::FixedMlDsa65,
    ConsensusKeyProfile::RotatingFalcon512,
    ConsensusKeyProfile::FixedFalcon512,
    ConsensusKeyProfile::RotatingFalcon1024,
    ConsensusKeyProfile::FixedFalcon1024,
];

/// All 11 Bittensor key profiles.
pub const ALL_PROFILES: [ConsensusKeyProfile; 11] = [
    ConsensusKeyProfile::ClassicalSr25519,
    ConsensusKeyProfile::ClassicalEd25519,
    ConsensusKeyProfile::ClassicalEcdsa,
    ConsensusKeyProfile::FixedMlDsa65,
    ConsensusKeyProfile::FixedFalcon512,
    ConsensusKeyProfile::FixedFalcon1024,
    ConsensusKeyProfile::RotatingSr25519,
    ConsensusKeyProfile::RotatingEd25519,
    ConsensusKeyProfile::RotatingMlDsa65,
    ConsensusKeyProfile::RotatingFalcon512,
    ConsensusKeyProfile::RotatingFalcon1024,
];

impl ConsensusKeyProfile {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Canonical underlying signing scheme tag independent of fixed/classical vs rotating wrapper
    /// mode, used to reject duplicate effective signing credentials in authority sets.
    pub const fn base_signing_scheme_tag(self) -> u8 {
        match self {
            Self::ClassicalSr25519 | Self::RotatingSr25519 => 1,
            Self::ClassicalEd25519 | Self::RotatingEd25519 => 2,
            Self::ClassicalEcdsa => 3,
            Self::FixedMlDsa65 | Self::RotatingMlDsa65 => 4,
            Self::FixedFalcon512 | Self::RotatingFalcon512 => 5,
            Self::FixedFalcon1024 | Self::RotatingFalcon1024 => 6,
        }
    }

    pub const fn from_u8(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(Self::RotatingSr25519),
            3 => Some(Self::RotatingEd25519),
            4 => Some(Self::RotatingMlDsa65),
            5 => Some(Self::FixedMlDsa65),
            6 => Some(Self::RotatingFalcon512),
            7 => Some(Self::FixedFalcon512),
            8 => Some(Self::RotatingFalcon1024),
            9 => Some(Self::FixedFalcon1024),
            10 => Some(Self::ClassicalEd25519),
            11 => Some(Self::ClassicalSr25519),
            12 => Some(Self::ClassicalEcdsa),
            _ => None,
        }
    }

    pub const fn is_classical(self) -> bool {
        matches!(
            self,
            Self::ClassicalSr25519 | Self::ClassicalEd25519 | Self::ClassicalEcdsa
        )
    }

    pub const fn is_hashed_v1(self) -> bool {
        matches!(self, Self::RotatingSr25519 | Self::RotatingEd25519)
    }

    pub const fn is_rotating(self) -> bool {
        matches!(
            self,
            Self::RotatingSr25519
                | Self::RotatingEd25519
                | Self::RotatingMlDsa65
                | Self::RotatingFalcon512
                | Self::RotatingFalcon1024
        )
    }

    pub const fn is_fixed_quantum(self) -> bool {
        matches!(
            self,
            Self::FixedMlDsa65 | Self::FixedFalcon512 | Self::FixedFalcon1024
        )
    }

    pub const fn public_key_len(self) -> usize {
        match self {
            Self::RotatingSr25519
            | Self::RotatingEd25519
            | Self::ClassicalSr25519
            | Self::ClassicalEd25519 => 32,
            Self::ClassicalEcdsa => 33,
            Self::RotatingMlDsa65 | Self::FixedMlDsa65 => mldsa65::PUBLIC_KEY_LEN,
            Self::RotatingFalcon512 | Self::FixedFalcon512 => falcon::PUBLIC_KEY_LEN_512,
            Self::RotatingFalcon1024 | Self::FixedFalcon1024 => falcon::PUBLIC_KEY_LEN_1024,
        }
    }

    pub const fn signature_len(self) -> usize {
        match self {
            Self::RotatingSr25519
            | Self::RotatingEd25519
            | Self::ClassicalSr25519
            | Self::ClassicalEd25519 => 64,
            Self::ClassicalEcdsa => 65,
            Self::RotatingMlDsa65 | Self::FixedMlDsa65 => mldsa65::SIGNATURE_LEN,
            Self::RotatingFalcon512 | Self::FixedFalcon512 => falcon::SIGNATURE_LEN_512,
            Self::RotatingFalcon1024 | Self::FixedFalcon1024 => falcon::SIGNATURE_LEN_1024,
        }
    }

    pub const fn falcon_profile(self) -> Option<u8> {
        match self {
            Self::RotatingFalcon512 => Some(hashed_falcon::ALGORITHM_512),
            Self::FixedFalcon512 => Some(hashed_falcon::FIXED_ALGORITHM_512),
            Self::RotatingFalcon1024 => Some(hashed_falcon::ALGORITHM_1024),
            Self::FixedFalcon1024 => Some(hashed_falcon::FIXED_ALGORITHM_1024),
            _ => None,
        }
    }

    pub const fn crypto_id(self) -> CryptoTypeId {
        match self {
            Self::ClassicalSr25519 => sp_core::sr25519::CRYPTO_ID,
            Self::ClassicalEd25519 => sp_core::ed25519::CRYPTO_ID,
            Self::ClassicalEcdsa => sp_core::ecdsa::CRYPTO_ID,
            Self::FixedMlDsa65 => mldsa65::CRYPTO_ID,
            Self::FixedFalcon512 => falcon::CRYPTO_ID_512,
            Self::FixedFalcon1024 => falcon::CRYPTO_ID_1024,
            Self::RotatingSr25519 => ROTATING_SR25519_CRYPTO_ID,
            Self::RotatingEd25519 => ROTATING_ED25519_CRYPTO_ID,
            Self::RotatingMlDsa65 => mldsa65::ROTATING_CRYPTO_ID,
            Self::RotatingFalcon512 => falcon::ROTATING_CRYPTO_ID_512,
            Self::RotatingFalcon1024 => falcon::ROTATING_CRYPTO_ID_1024,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "rotating-sr25519" | "hashed-sr25519" => Some(Self::RotatingSr25519),
            "rotating-ed25519" | "hashed-ed25519" => Some(Self::RotatingEd25519),
            "rotating-mldsa65" | "rotating-ml-dsa-65" | "mldsa65-hashed" => {
                Some(Self::RotatingMlDsa65)
            }
            "mldsa65" | "ml-dsa-65" | "fixed-mldsa65" | "fixed-ml-dsa-65" | "ms" => {
                Some(Self::FixedMlDsa65)
            }
            "rotating-falcon512" | "rotating-falcon-512" | "falcon512-hashed" => {
                Some(Self::RotatingFalcon512)
            }
            "falcon512" | "falcon-512" | "fixed-falcon512" | "fixed-falcon-512" => {
                Some(Self::FixedFalcon512)
            }
            "rotating-falcon1024" | "rotating-falcon-1024" | "falcon1024-hashed" => {
                Some(Self::RotatingFalcon1024)
            }
            "falcon1024" | "falcon-1024" | "fixed-falcon1024" | "fixed-falcon-1024" => {
                Some(Self::FixedFalcon1024)
            }
            "classical-sr25519" | "sr25519" | "sr" => Some(Self::ClassicalSr25519),
            "classical-ed25519" | "ed25519" | "ed" => Some(Self::ClassicalEd25519),
            "classical-ecdsa" | "ecdsa" => Some(Self::ClassicalEcdsa),
            _ => None,
        }
    }

    pub const fn as_name(self) -> &'static str {
        match self {
            Self::RotatingSr25519 => "rotating-sr25519",
            Self::RotatingEd25519 => "rotating-ed25519",
            Self::RotatingMlDsa65 => "rotating-mldsa65",
            Self::FixedMlDsa65 => "mldsa65",
            Self::RotatingFalcon512 => "rotating-falcon512",
            Self::FixedFalcon512 => "falcon512",
            Self::RotatingFalcon1024 => "rotating-falcon1024",
            Self::FixedFalcon1024 => "falcon1024",
            Self::ClassicalEd25519 => "ed25519",
            Self::ClassicalSr25519 => "sr25519",
            Self::ClassicalEcdsa => "ecdsa",
        }
    }
}

/// Self-describing rotating consensus authority identity (profiles `1, 3, 4, 6, 8`).
///
/// Carries the permanent 32-byte Bittensor wallet `account`, the rotating `profile` tag, the
/// active `generation`, and the active generation's `public_key` so Aura and GRANDPA verify
/// seals and finality votes statelessly without querying runtime storage.
#[derive(
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub struct RotatingAuthorityId {
    /// Permanent 32-byte Bittensor `AccountId32`.
    pub account: [u8; 32],
    /// Rotating profile tag (`1`, `3`, `4`, `6`, or `8`).
    pub profile: u8,
    /// Active key generation (verified against `HashedAccounts` on authority swap/schedule).
    pub generation: u64,
    /// Active public key bytes (`32`, `32`, `1952`, `897`, or `1793` bytes).
    pub public_key: BoundedVec<u8, ConstU32<MAX_ROTATING_PK_LEN>>,
}

impl core::hash::Hash for RotatingAuthorityId {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.account.hash(state);
        self.profile.hash(state);
        self.generation.hash(state);
        self.public_key.as_slice().hash(state);
    }
}

impl RotatingAuthorityId {
    /// Construct and validate a rotating authority ID.
    pub fn new(
        account: [u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        public_key: Vec<u8>,
    ) -> Result<Self, &'static str> {
        if !profile.is_rotating() {
            return Err("RotatingAuthorityId requires a rotating profile (1, 3, 4, 6, or 8)");
        }
        if public_key.len() != profile.public_key_len() {
            return Err("invalid public key length for rotating profile");
        }
        let bounded = BoundedVec::try_from(public_key)
            .map_err(|_| "rotating public key exceeds max length")?;
        Ok(Self {
            account,
            profile: profile.as_u8(),
            generation,
            public_key: bounded,
        })
    }

    /// Construct a validated generation-0 rotating authority ID directly from `(profile, pk0)`.
    pub fn from_gen0_public_key(
        profile: ConsensusKeyProfile,
        public_key: Vec<u8>,
    ) -> Result<Self, &'static str> {
        if !profile.is_rotating() {
            return Err("RotatingAuthorityId requires a rotating profile");
        }
        let comm = key_commitment(profile, &public_key)?;
        let desc = registration_descriptor_from_parts(profile, comm)
            .ok_or("failed to build registration descriptor")?;
        let account = descriptor_account_id(&desc);
        Self::new(account, profile, 0, public_key)
    }

    /// Return the validated rotating [`ConsensusKeyProfile`], or `None` if malformed.
    pub fn consensus_profile(&self) -> Option<ConsensusKeyProfile> {
        let profile = ConsensusKeyProfile::from_u8(self.profile)?;
        if !profile.is_rotating() || self.public_key.len() != profile.public_key_len() {
            return None;
        }
        Some(profile)
    }

    /// Keystore crypto ID matching this rotating profile.
    pub fn crypto_id(&self) -> Option<CryptoTypeId> {
        Some(self.consensus_profile()?.crypto_id())
    }

    /// Compute the 64-byte key commitment (v1 commitments zero-padded in trailing 32 bytes).
    pub fn commitment(&self) -> Result<[u8; 64], &'static str> {
        let profile = self
            .consensus_profile()
            .ok_or("invalid rotating authority profile or key length")?;
        key_commitment(profile, self.public_key.as_slice())
    }

    /// Compute the 32-byte v1 hashed-account commitment (`RotatingSr25519` / `RotatingEd25519`).
    pub fn v1_commitment(&self) -> Result<[u8; 32], &'static str> {
        let comm = self.commitment()?;
        v1_commitment_from_key_commitment(&comm).ok_or("non-v1 or invalid v1 rotating commitment")
    }

    /// Build the exact `subtensor_hashed::RegistrationDescriptor` when `self.generation == 0`.
    pub fn gen0_descriptor(&self) -> Result<RegistrationDescriptor, &'static str> {
        if self.generation != 0 {
            return Err("gen0_descriptor requires generation == 0");
        }
        let profile = self
            .consensus_profile()
            .ok_or("invalid rotating authority profile or key length")?;
        let comm = key_commitment(profile, self.public_key.as_slice())?;
        registration_descriptor_from_parts(profile, comm)
            .ok_or("invalid rotating registration descriptor")
    }

    /// True iff `generation == 0` and `self.account` matches the exact derived wallet ID of `self.public_key`.
    pub fn is_valid_gen0_binding(&self) -> bool {
        self.gen0_descriptor()
            .is_ok_and(|desc| descriptor_account_id(&desc) == self.account)
    }

    /// True iff `self.account` is off-curve (neither valid Ed25519 nor Ristretto255/Sr25519).
    pub fn is_off_curve(&self) -> bool {
        hashed_mldsa::rejects_legacy_public_keys(&self.account)
    }

    /// Compact display string for logs and telemetry.
    pub fn short_display(&self) -> String {
        let name = self
            .consensus_profile()
            .map(ConsensusKeyProfile::as_name)
            .unwrap_or("rotating-invalid");
        format!(
            "{name}@g{}:0x{}",
            self.generation,
            hex::encode(&self.account[..8])
        )
    }

    /// Human-readable canonical string encoding:
    /// `rotating:<profile_u8>:<generation>:<0xaccount64>:<0xpk>`
    pub fn to_string_repr(&self) -> String {
        format!(
            "rotating:{}:{}:0x{}:0x{}",
            self.profile,
            self.generation,
            hex::encode(self.account),
            hex::encode(self.public_key.as_slice())
        )
    }

    /// Parse from `rotating:<profile_u8>:<generation>:<0xaccount64>:<0xpk>`.
    pub fn from_string_repr(s: &str) -> Result<Self, &'static str> {
        let rest = s
            .strip_prefix("rotating:")
            .ok_or("missing rotating: prefix")?;
        let mut parts = rest.split(':');
        let prof_str = parts.next().ok_or("missing rotating profile")?;
        let gen_str = parts.next().ok_or("missing rotating generation")?;
        let acct_str = parts.next().ok_or("missing rotating account")?;
        let pk_str = parts.next().ok_or("missing rotating public key")?;
        if parts.next().is_some() {
            return Err("unexpected extra colon segment in rotating authority ID");
        }
        let prof_u8: u8 = prof_str
            .parse()
            .map_err(|_| "invalid rotating profile integer")?;
        let profile =
            ConsensusKeyProfile::from_u8(prof_u8).ok_or("unknown rotating profile tag")?;
        let generation: u64 = gen_str
            .parse()
            .map_err(|_| "invalid rotating generation integer")?;
        let acct_hex = acct_str
            .strip_prefix("0x")
            .or_else(|| acct_str.strip_prefix("0X"))
            .ok_or("rotating account must start with 0x")?;
        let acct_bytes = hex::decode(acct_hex).map_err(|_| "invalid rotating account hex")?;
        let account: [u8; 32] = acct_bytes
            .try_into()
            .map_err(|_| "rotating account must be 32 bytes")?;
        let pk_hex = pk_str
            .strip_prefix("0x")
            .or_else(|| pk_str.strip_prefix("0X"))
            .ok_or("rotating public key must start with 0x")?;
        let pk_bytes = hex::decode(pk_hex).map_err(|_| "invalid rotating public key hex")?;
        Self::new(account, profile, generation, pk_bytes)
    }
}

impl core::fmt::Debug for RotatingAuthorityId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.short_display())
    }
}

/// Convert a 32-byte v1 commitment into a 64-byte commitment (zero-padded in trailing 32 bytes).
pub fn v1_commitment_to_key_commitment(comm32: [u8; 32]) -> [u8; 64] {
    let mut out = [0u8; 64];
    if let Some(head) = out.get_mut(..32) {
        head.copy_from_slice(&comm32);
    }
    out
}

/// Extract a 32-byte v1 commitment from a 64-byte commitment (verifying zero trailing pad and non-zero head).
pub fn v1_commitment_from_key_commitment(comm: &[u8; 64]) -> Option<[u8; 32]> {
    let tail = comm.get(32..)?;
    if !tail.iter().all(|b| *b == 0) {
        return None;
    }
    let head: [u8; 32] = comm.get(..32)?.try_into().ok()?;
    if head == [0u8; 32] {
        return None;
    }
    Some(head)
}

/// Compute the 64-byte key commitment for any non-classical Bittensor profile.
pub fn key_commitment(
    profile: ConsensusKeyProfile,
    public_key: &[u8],
) -> Result<[u8; 64], &'static str> {
    if profile.is_classical() {
        return Err("classical profiles do not use hashed commitments");
    }
    if public_key.len() != profile.public_key_len() {
        return Err("invalid public key length for profile");
    }
    match profile {
        ConsensusKeyProfile::RotatingSr25519 => {
            let pk: [u8; 32] = public_key
                .try_into()
                .map_err(|_| "invalid Sr25519 public key")?;
            Ok(v1_commitment_to_key_commitment(
                subtensor_hashed::key_commitment(HashedV1Scheme::Sr25519, &pk),
            ))
        }
        ConsensusKeyProfile::RotatingEd25519 => {
            let pk: [u8; 32] = public_key
                .try_into()
                .map_err(|_| "invalid Ed25519 public key")?;
            Ok(v1_commitment_to_key_commitment(
                subtensor_hashed::key_commitment(HashedV1Scheme::Ed25519, &pk),
            ))
        }
        ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
            let pk: &[u8; mldsa65::PUBLIC_KEY_LEN] = public_key
                .try_into()
                .map_err(|_| "invalid ML-DSA-65 public key")?;
            Ok(hashed_mldsa::commitment(pk))
        }
        ConsensusKeyProfile::RotatingFalcon512
        | ConsensusKeyProfile::FixedFalcon512
        | ConsensusKeyProfile::RotatingFalcon1024
        | ConsensusKeyProfile::FixedFalcon1024 => {
            let fp = profile
                .falcon_profile()
                .ok_or("missing Falcon profile tag")?;
            hashed_falcon::commitment(fp, public_key)
        }
        ConsensusKeyProfile::ClassicalSr25519
        | ConsensusKeyProfile::ClassicalEd25519
        | ConsensusKeyProfile::ClassicalEcdsa => {
            Err("classical profiles do not use hashed commitments")
        }
    }
}

/// Build an exact `subtensor_hashed::RegistrationDescriptor` from `(profile, commitment)`.
pub fn registration_descriptor_from_parts(
    profile: ConsensusKeyProfile,
    initial_commitment: [u8; 64],
) -> Option<RegistrationDescriptor> {
    match profile {
        ConsensusKeyProfile::RotatingSr25519 => {
            let comm32 = v1_commitment_from_key_commitment(&initial_commitment)?;
            Some(RegistrationDescriptor::Classical(HashedV1Descriptor {
                version: subtensor_hashed::VERSION,
                scheme: HashedV1Scheme::Sr25519,
                initial_commitment: comm32,
            }))
        }
        ConsensusKeyProfile::RotatingEd25519 => {
            let comm32 = v1_commitment_from_key_commitment(&initial_commitment)?;
            Some(RegistrationDescriptor::Classical(HashedV1Descriptor {
                version: subtensor_hashed::VERSION,
                scheme: HashedV1Scheme::Ed25519,
                initial_commitment: comm32,
            }))
        }
        ConsensusKeyProfile::RotatingMlDsa65 => {
            Some(RegistrationDescriptor::MlDsa65(hashed_mldsa::Descriptor {
                version: hashed_mldsa::VERSION,
                algorithm: hashed_mldsa::ALGORITHM,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::FixedMlDsa65 => {
            Some(RegistrationDescriptor::MlDsa65(hashed_mldsa::Descriptor {
                version: hashed_mldsa::VERSION,
                algorithm: hashed_mldsa::FIXED_ALGORITHM,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::RotatingFalcon512 => {
            Some(RegistrationDescriptor::Falcon(hashed_mldsa::Descriptor {
                version: hashed_falcon::VERSION,
                algorithm: hashed_falcon::ALGORITHM_512,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::FixedFalcon512 => {
            Some(RegistrationDescriptor::Falcon(hashed_mldsa::Descriptor {
                version: hashed_falcon::VERSION,
                algorithm: hashed_falcon::FIXED_ALGORITHM_512,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::RotatingFalcon1024 => {
            Some(RegistrationDescriptor::Falcon(hashed_mldsa::Descriptor {
                version: hashed_falcon::VERSION,
                algorithm: hashed_falcon::ALGORITHM_1024,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::FixedFalcon1024 => {
            Some(RegistrationDescriptor::Falcon(hashed_mldsa::Descriptor {
                version: hashed_falcon::VERSION,
                algorithm: hashed_falcon::FIXED_ALGORITHM_1024,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::ClassicalSr25519
        | ConsensusKeyProfile::ClassicalEd25519
        | ConsensusKeyProfile::ClassicalEcdsa => None,
    }
}

/// Extract the permanent 32-byte `AccountId32` from a `subtensor_hashed::RegistrationDescriptor`.
pub fn descriptor_account_id(desc: &RegistrationDescriptor) -> [u8; 32] {
    match desc {
        RegistrationDescriptor::Classical(d) => subtensor_hashed::account_id(d),
        RegistrationDescriptor::MlDsa65(d) | RegistrationDescriptor::Falcon(d) => {
            hashed_mldsa::account_id(d)
        }
    }
}

/// Extract the [`ConsensusKeyProfile`] represented by a `subtensor_hashed::RegistrationDescriptor`.
pub fn descriptor_profile(desc: &RegistrationDescriptor) -> Option<ConsensusKeyProfile> {
    match desc {
        RegistrationDescriptor::Classical(d) if d.version == subtensor_hashed::VERSION => {
            match d.scheme {
                HashedV1Scheme::Sr25519 => Some(ConsensusKeyProfile::RotatingSr25519),
                HashedV1Scheme::Ed25519 => Some(ConsensusKeyProfile::RotatingEd25519),
            }
        }
        RegistrationDescriptor::MlDsa65(d) if d.version == hashed_mldsa::VERSION => {
            match d.algorithm {
                hashed_mldsa::ALGORITHM => Some(ConsensusKeyProfile::RotatingMlDsa65),
                hashed_mldsa::FIXED_ALGORITHM => Some(ConsensusKeyProfile::FixedMlDsa65),
                _ => None,
            }
        }
        RegistrationDescriptor::Falcon(d) if d.version == hashed_falcon::VERSION => {
            match d.algorithm {
                hashed_falcon::ALGORITHM_512 => Some(ConsensusKeyProfile::RotatingFalcon512),
                hashed_falcon::FIXED_ALGORITHM_512 => Some(ConsensusKeyProfile::FixedFalcon512),
                hashed_falcon::ALGORITHM_1024 => Some(ConsensusKeyProfile::RotatingFalcon1024),
                hashed_falcon::FIXED_ALGORITHM_1024 => Some(ConsensusKeyProfile::FixedFalcon1024),
                _ => None,
            }
        }
        _ => None,
    }
}

/// True iff `desc` is supported and its derived account ID is off-curve.
pub fn descriptor_is_off_curve(desc: &RegistrationDescriptor) -> bool {
    hashed_mldsa::rejects_legacy_public_keys(&descriptor_account_id(desc))
}

/// Verify a rotating authority's consensus signature (`no_std` compatible).
pub fn verify_rotating_signature(rot: &RotatingAuthorityId, msg: &[u8], sig_bytes: &[u8]) -> bool {
    let Some(profile) = rot.consensus_profile() else {
        return false;
    };
    if sig_bytes.len() != profile.signature_len() {
        return false;
    }
    match profile {
        ConsensusKeyProfile::RotatingSr25519 => {
            let Ok(pk_arr): Result<[u8; 32], _> = rot.public_key.as_slice().try_into() else {
                return false;
            };
            let Ok(sig_arr): Result<[u8; 64], _> = sig_bytes.try_into() else {
                return false;
            };
            let digest = rotating_classical_signing_digest(msg);
            let pk = sp_core::sr25519::Public::from_raw(pk_arr);
            let sig = sp_core::sr25519::Signature::from_raw(sig_arr);
            sp_io::crypto::sr25519_verify(&sig, &digest, &pk)
        }
        ConsensusKeyProfile::RotatingEd25519 => {
            let Ok(pk_arr): Result<[u8; 32], _> = rot.public_key.as_slice().try_into() else {
                return false;
            };
            let Ok(sig_arr): Result<[u8; 64], _> = sig_bytes.try_into() else {
                return false;
            };
            let digest = rotating_classical_signing_digest(msg);
            let pk = sp_core::ed25519::Public::from_raw(pk_arr);
            let sig = sp_core::ed25519::Signature::from_raw(sig_arr);
            sp_io::crypto::ed25519_verify(&sig, &digest, &pk)
        }
        ConsensusKeyProfile::RotatingMlDsa65 => {
            let Ok(pk_arr): Result<[u8; mldsa65::PUBLIC_KEY_LEN], _> =
                rot.public_key.as_slice().try_into()
            else {
                return false;
            };
            let Ok(sig_arr): Result<[u8; mldsa65::SIGNATURE_LEN], _> = sig_bytes.try_into() else {
                return false;
            };
            mldsa65::verify(
                &mldsa65::Public::from_raw(pk_arr),
                msg,
                &mldsa65::Signature::from_raw(sig_arr),
            )
        }
        ConsensusKeyProfile::RotatingFalcon512 => {
            let Ok(pk_arr): Result<[u8; falcon::PUBLIC_KEY_LEN_512], _> =
                rot.public_key.as_slice().try_into()
            else {
                return false;
            };
            let Ok(sig_arr): Result<[u8; falcon::SIGNATURE_LEN_512], _> = sig_bytes.try_into()
            else {
                return false;
            };
            falcon::verify_512(
                hashed_falcon::ALGORITHM_512,
                &falcon::Public512::from_raw(pk_arr),
                msg,
                &falcon::Signature512::from_raw(sig_arr),
            )
        }
        ConsensusKeyProfile::RotatingFalcon1024 => {
            let Ok(pk_arr): Result<[u8; falcon::PUBLIC_KEY_LEN_1024], _> =
                rot.public_key.as_slice().try_into()
            else {
                return false;
            };
            let Ok(sig_arr): Result<[u8; falcon::SIGNATURE_LEN_1024], _> = sig_bytes.try_into()
            else {
                return false;
            };
            falcon::verify_1024(
                hashed_falcon::ALGORITHM_1024,
                &falcon::Public1024::from_raw(pk_arr),
                msg,
                &falcon::Signature1024::from_raw(sig_arr),
            )
        }
        _ => false,
    }
}

/// Host (`std`) wallet derivation and deterministic signing helpers matching `sdk/bittensor-core`
/// byte-for-byte across all 8 non-classical profiles.
#[cfg(feature = "std")]
pub mod wallet {
    use super::*;
    use hkdf::Hkdf;
    use sha2::{Sha256, Sha512};
    use sp_core::{Pair as _, ed25519, sr25519};
    use zeroize::Zeroizing;

    /// Derive the exact per-index / per-generation 32-byte signing seed from a Bittensor wallet
    /// `master_seed`, byte-for-byte identical to `sdk/bittensor-core`.
    pub fn derive_wallet_seed(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        index: u64,
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        let mut out = Zeroizing::new([0u8; 32]);
        match profile {
            ConsensusKeyProfile::RotatingSr25519 => {
                let kdf = Hkdf::<Sha256>::new(Some(HASHED_V1_DERIVATION_SALT), master_seed);
                let info = (subtensor_hashed::VERSION, HashedV1Scheme::Sr25519, index).encode();
                kdf.expand(&info, out.as_mut())
                    .map_err(|_| "HKDF expansion failed for rotating Sr25519")?;
            }
            ConsensusKeyProfile::RotatingEd25519 => {
                let kdf = Hkdf::<Sha256>::new(Some(HASHED_V1_DERIVATION_SALT), master_seed);
                let info = (subtensor_hashed::VERSION, HashedV1Scheme::Ed25519, index).encode();
                kdf.expand(&info, out.as_mut())
                    .map_err(|_| "HKDF expansion failed for rotating Ed25519")?;
            }
            ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
                let kdf = Hkdf::<Sha512>::new(Some(MLDSA_V2_DERIVATION_SALT), master_seed);
                let info = (
                    hashed_mldsa::VERSION,
                    profile.as_u8(),
                    WALLET_ROLE_TRANSACTION,
                    index,
                )
                    .encode();
                kdf.expand(&info, out.as_mut())
                    .map_err(|_| "HKDF expansion failed for ML-DSA-65")?;
            }
            ConsensusKeyProfile::RotatingFalcon512
            | ConsensusKeyProfile::FixedFalcon512
            | ConsensusKeyProfile::RotatingFalcon1024
            | ConsensusKeyProfile::FixedFalcon1024 => {
                let kdf = Hkdf::<Sha512>::new(Some(FALCON_V1_DERIVATION_SALT), master_seed);
                let info = (
                    hashed_falcon::VERSION,
                    profile.as_u8(),
                    WALLET_ROLE_TRANSACTION,
                    index,
                )
                    .encode();
                kdf.expand(&info, out.as_mut())
                    .map_err(|_| "HKDF expansion failed for Falcon")?;
            }
            ConsensusKeyProfile::ClassicalSr25519
            | ConsensusKeyProfile::ClassicalEd25519
            | ConsensusKeyProfile::ClassicalEcdsa => {
                return Err("classical profiles do not use HKDF wallet seed derivation");
            }
        }
        Ok(out)
    }

    /// Derive the canonical public key bytes for `(profile, key_seed)` across all 8 non-classical profiles.
    pub fn derive_public_key_from_seed(
        profile: ConsensusKeyProfile,
        key_seed: &[u8; 32],
    ) -> Result<Vec<u8>, &'static str> {
        match profile {
            ConsensusKeyProfile::RotatingSr25519 => {
                Ok(sr25519::Pair::from_seed(key_seed).public().0.to_vec())
            }
            ConsensusKeyProfile::RotatingEd25519 => {
                Ok(ed25519::Pair::from_seed(key_seed).public().0.to_vec())
            }
            ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
                Ok(hashed_mldsa::public_key_from_seed(key_seed)?.to_vec())
            }
            ConsensusKeyProfile::RotatingFalcon512
            | ConsensusKeyProfile::FixedFalcon512
            | ConsensusKeyProfile::RotatingFalcon1024
            | ConsensusKeyProfile::FixedFalcon1024 => {
                let fp = profile
                    .falcon_profile()
                    .ok_or("missing Falcon profile tag")?;
                hashed_falcon::public_key_from_seed(fp, key_seed)
            }
            ConsensusKeyProfile::ClassicalSr25519
            | ConsensusKeyProfile::ClassicalEd25519
            | ConsensusKeyProfile::ClassicalEcdsa => {
                Err("classical profiles do not use hashed public key derivation")
            }
        }
    }

    /// Resolve a Bittensor wallet identity `(index, descriptor, pk0)` matching `bittensor-core`.
    ///
    /// - Fixed PQ (`5, 7, 9`): searches `0..256` for the first index matching `off_curve`.
    /// - Rotating (`1, 3, 4, 6, 8`): derives `generation = 0` (`index = 0`).
    pub fn resolve_wallet_identity_with_mode(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        off_curve: bool,
    ) -> Result<(u64, RegistrationDescriptor, Vec<u8>), &'static str> {
        if profile.is_classical() {
            return Err("classical profiles do not use RegistrationDescriptor");
        }
        if profile.is_fixed_quantum() {
            for index in 0..STATELESS_KEY_SEARCH_LIMIT {
                let seed = derive_wallet_seed(master_seed, profile, index)?;
                let pk = derive_public_key_from_seed(profile, &seed)?;
                let comm = key_commitment(profile, &pk)?;
                let Some(desc) = registration_descriptor_from_parts(profile, comm) else {
                    continue;
                };
                if descriptor_is_off_curve(&desc) == off_curve {
                    return Ok((index, desc, pk));
                }
            }
            return Err("fixed PQ wallet derivation exhausted bounded key search");
        }
        let seed0 = derive_wallet_seed(master_seed, profile, 0)?;
        let pk0 = derive_public_key_from_seed(profile, &seed0)?;
        let comm = key_commitment(profile, &pk0)?;
        let desc = registration_descriptor_from_parts(profile, comm)
            .ok_or("invalid rotating initial commitment")?;
        Ok((0, desc, pk0))
    }

    /// Resolve the wallet identity whose derived `account_id` matches `expected_account` (searching
    /// off-curve first, then all `0..256` indices for fixed PQ to support registered on-curve keys).
    pub fn resolve_wallet_identity_matching_id(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        expected_account: &[u8; 32],
    ) -> Result<(u64, RegistrationDescriptor, Vec<u8>), &'static str> {
        if let Ok((idx, desc, pk)) = resolve_wallet_identity_with_mode(master_seed, profile, true)
            && descriptor_account_id(&desc) == *expected_account
        {
            return Ok((idx, desc, pk));
        }
        if profile.is_fixed_quantum() {
            for index in 0..STATELESS_KEY_SEARCH_LIMIT {
                let seed = derive_wallet_seed(master_seed, profile, index)?;
                let pk = derive_public_key_from_seed(profile, &seed)?;
                let comm = key_commitment(profile, &pk)?;
                let Some(desc) = registration_descriptor_from_parts(profile, comm) else {
                    continue;
                };
                if descriptor_account_id(&desc) == *expected_account {
                    return Ok((index, desc, pk));
                }
            }
        }
        Err("wallet secret does not match expected authority account ID")
    }

    /// Sign a consensus message deterministically using the concrete per-generation/per-index
    /// `key_seed` for any of the 8 PQ/rotating profiles.
    pub fn sign_consensus_with_key_seed(
        profile: ConsensusKeyProfile,
        key_seed: &[u8; 32],
        msg: &[u8],
    ) -> Result<Vec<u8>, &'static str> {
        match profile {
            ConsensusKeyProfile::RotatingSr25519 => {
                let digest = rotating_classical_signing_digest(msg);
                let pair = sr25519::Pair::from_seed(key_seed);
                Ok(pair.sign(&digest).0.to_vec())
            }
            ConsensusKeyProfile::RotatingEd25519 => {
                let digest = rotating_classical_signing_digest(msg);
                let pair = ed25519::Pair::from_seed(key_seed);
                Ok(pair.sign(&digest).0.to_vec())
            }
            ConsensusKeyProfile::FixedMlDsa65 | ConsensusKeyProfile::RotatingMlDsa65 => {
                let sig = hashed_mldsa::sign_message(
                    key_seed,
                    msg,
                    mldsa65::CONSENSUS_CONTEXT,
                    &[0u8; 32],
                )?;
                Ok(sig.to_vec())
            }
            ConsensusKeyProfile::FixedFalcon512
            | ConsensusKeyProfile::RotatingFalcon512
            | ConsensusKeyProfile::FixedFalcon1024
            | ConsensusKeyProfile::RotatingFalcon1024 => {
                let fp = profile
                    .falcon_profile()
                    .ok_or("missing Falcon profile tag")?;
                hashed_falcon::sign_message(
                    fp,
                    key_seed,
                    msg,
                    falcon::CONSENSUS_CONTEXT,
                    &[0u8; 32],
                )
            }
            ConsensusKeyProfile::ClassicalSr25519
            | ConsensusKeyProfile::ClassicalEd25519
            | ConsensusKeyProfile::ClassicalEcdsa => {
                Err("use classical LocalKeystore signing for classical profiles")
            }
        }
    }
}

/// Role-scoped validator consensus session key derivation (`pqsession:v1:`), strictly separated
/// from wallet transaction-signing domains so validator hosts never hold wallet spending keys.
#[cfg(feature = "std")]
pub mod session {
    use super::*;
    use hkdf::Hkdf;
    use sha2::Sha512;
    use sp_core::crypto::KeyTypeId;
    use zeroize::Zeroizing;

    /// Cryptographic domain strictly separating validator consensus session keys from wallet
    /// transaction derivation (`HASHED_V1_DERIVATION_SALT`, `MLDSA_V2_DERIVATION_SALT`,
    /// `FALCON_V1_DERIVATION_SALT`).
    pub const CONSENSUS_SESSION_DOMAIN: &[u8] = b"bittensor/consensus/session/v1";

    /// Canonical prefix for role-scoped consensus session URIs accepted by `author_insertKey`:
    /// `pqsession:v1:<aura|gran>:<profile>:<0x-or-64-hex-session-seed>`.
    pub const PQ_SESSION_URI_PREFIX: &str = "pqsession:v1:";

    /// Consensus role binding so Aura session keys cannot be imported or reused for GRANDPA
    /// (and vice versa).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ConsensusRole {
        Aura = 1,
        Grandpa = 2,
    }

    impl ConsensusRole {
        pub const fn as_u8(self) -> u8 {
            self as u8
        }

        pub const fn as_str(self) -> &'static str {
            match self {
                Self::Aura => "aura",
                Self::Grandpa => "gran",
            }
        }

        pub fn from_key_type(key_type: KeyTypeId) -> Option<Self> {
            if key_type == sp_application_crypto::key_types::AURA {
                Some(Self::Aura)
            } else if key_type == sp_application_crypto::key_types::GRANDPA {
                Some(Self::Grandpa)
            } else {
                None
            }
        }

        pub fn from_name(name: &str) -> Option<Self> {
            match name.trim().to_ascii_lowercase().as_str() {
                "aura" => Some(Self::Aura),
                "gran" | "grandpa" => Some(Self::Grandpa),
                _ => None,
            }
        }
    }

    /// Derive a role-scoped 32-byte consensus signing seed from a dedicated `session_secret`.
    /// Cryptographically disjoint from all Bittensor wallet transaction signing keys.
    pub fn derive_consensus_session_seed(
        session_secret: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        index: u64,
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        if profile.is_classical() {
            return Err("classical profiles do not use PQ/rotating consensus session derivation");
        }
        let mut out = Zeroizing::new([0u8; 32]);
        let kdf = Hkdf::<Sha512>::new(Some(CONSENSUS_SESSION_DOMAIN), session_secret);
        let info = (1u8, role.as_u8(), profile.as_u8(), index).encode();
        kdf.expand(&info, out.as_mut())
            .map_err(|_| "HKDF expansion failed for consensus session key")?;
        Ok(out)
    }

    /// Format a canonical role-scoped consensus session URI for `author_insertKey`.
    pub fn format_session_uri(
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        session_secret: &[u8; 32],
    ) -> Zeroizing<String> {
        Zeroizing::new(format!(
            "{PQ_SESSION_URI_PREFIX}{}:{}:0x{}",
            role.as_str(),
            profile.as_name(),
            hex::encode(session_secret)
        ))
    }

    /// Parse a role-scoped consensus session URI:
    /// `pqsession:v1:<aura|gran>:<profile>:<0x-or-64-hex-session-seed>`.
    pub fn parse_session_uri(
        uri: &str,
    ) -> Result<(ConsensusRole, ConsensusKeyProfile, Zeroizing<[u8; 32]>), &'static str> {
        let body = uri
            .trim()
            .strip_prefix(PQ_SESSION_URI_PREFIX)
            .ok_or("missing pqsession:v1: prefix")?;
        let mut parts = body.splitn(3, ':');
        let role_str = parts.next().ok_or("missing consensus role")?;
        let profile_str = parts.next().ok_or("missing consensus profile")?;
        let seed_str = parts.next().ok_or("missing session seed hex")?;
        let role = ConsensusRole::from_name(role_str).ok_or("invalid consensus role")?;
        let profile = ConsensusKeyProfile::from_name(profile_str.trim())
            .or_else(|| {
                profile_str
                    .trim()
                    .parse::<u8>()
                    .ok()
                    .and_then(ConsensusKeyProfile::from_u8)
            })
            .filter(|p| !p.is_classical())
            .ok_or("invalid PQ/rotating consensus profile")?;
        let trimmed_seed = seed_str.trim();
        let hex_body = trimmed_seed
            .strip_prefix("0x")
            .or_else(|| trimmed_seed.strip_prefix("0X"))
            .unwrap_or(trimmed_seed);
        let bytes = hex::decode(hex_body).map_err(|_| "invalid session seed hex")?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| "session seed must be exactly 32 bytes")?;
        Ok((role, profile, Zeroizing::new(arr)))
    }

    /// Derive a role-scoped dev consensus seed from a hard-derivation SURI (`//Alice`,
    /// `//Alice//aura`, etc.) strictly separated from wallet transaction keys.
    pub fn derive_consensus_suri_seed(
        suri: &str,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        index: u64,
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        let trimmed = suri.trim();
        if !trimmed.starts_with("//") {
            return Err("dev consensus SURI must start with '//'");
        }
        let mut input = Vec::with_capacity(
            CONSENSUS_SESSION_DOMAIN
                .len()
                .saturating_add(trimmed.len())
                .saturating_add(16),
        );
        input.extend_from_slice(CONSENSUS_SESSION_DOMAIN);
        input.extend_from_slice(b"/dev-suri");
        input.push(role.as_u8());
        input.push(profile.as_u8());
        input.extend_from_slice(trimmed.as_bytes());
        let session_secret = Zeroizing::new(sp_core::hashing::blake2_256(&input));
        derive_consensus_session_seed(&session_secret, role, profile, index)
    }

    /// Derive a role-scoped consensus identity `(index, descriptor, public_key)` for `off_curve`.
    pub fn resolve_consensus_identity_with_mode(
        session_secret: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        off_curve: bool,
    ) -> Result<(u64, RegistrationDescriptor, Vec<u8>), &'static str> {
        if profile.is_classical() {
            return Err("classical profiles do not use RegistrationDescriptor");
        }
        if profile.is_fixed_quantum() {
            for index in 0..STATELESS_KEY_SEARCH_LIMIT {
                let seed = derive_consensus_session_seed(session_secret, role, profile, index)?;
                let pk = wallet::derive_public_key_from_seed(profile, &seed)?;
                let comm = key_commitment(profile, &pk)?;
                let Some(desc) = registration_descriptor_from_parts(profile, comm) else {
                    continue;
                };
                if descriptor_is_off_curve(&desc) == off_curve {
                    return Ok((index, desc, pk));
                }
            }
            return Err("fixed PQ session derivation exhausted bounded key search");
        }
        let seed0 = derive_consensus_session_seed(session_secret, role, profile, 0)?;
        let pk0 = wallet::derive_public_key_from_seed(profile, &seed0)?;
        let comm = key_commitment(profile, &pk0)?;
        let desc = registration_descriptor_from_parts(profile, comm)
            .ok_or("invalid rotating initial commitment")?;
        if descriptor_is_off_curve(&desc) != off_curve {
            return Err("rotating consensus session seed does not match requested curve mode");
        }
        Ok((0, desc, pk0))
    }

    /// Resolve the exact 32-byte signing key seed matching `(role, profile, expected_account,
    /// generation, expected_pk)` from a dedicated role-scoped `session_secret`.
    pub fn resolve_consensus_seed_matching_pk(
        session_secret: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        expected_account: &[u8; 32],
        generation: Option<u64>,
        expected_pk: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        if expected_pk.len() != profile.public_key_len() {
            return Err("unexpected public key length");
        }
        if profile.is_fixed_quantum() {
            for index in 0..STATELESS_KEY_SEARCH_LIMIT {
                let seed = derive_consensus_session_seed(session_secret, role, profile, index)?;
                let pk = wallet::derive_public_key_from_seed(profile, &seed)?;
                if pk.as_slice() != expected_pk {
                    continue;
                }
                let comm = key_commitment(profile, &pk)?;
                let desc = registration_descriptor_from_parts(profile, comm)
                    .ok_or("invalid fixed PQ commitment")?;
                if descriptor_account_id(&desc) == *expected_account {
                    return Ok(seed);
                }
            }
            return Err("session secret does not match expected fixed PQ authority");
        }
        if profile.is_rotating() {
            let gen_idx = generation.unwrap_or(0);
            let gen_seed = derive_consensus_session_seed(session_secret, role, profile, gen_idx)?;
            let pk = wallet::derive_public_key_from_seed(profile, &gen_seed)?;
            if pk.as_slice() != expected_pk {
                return Err("session secret does not match expected rotating public key");
            }
            let pk0 = if gen_idx == 0 {
                pk
            } else {
                let seed0 = derive_consensus_session_seed(session_secret, role, profile, 0)?;
                wallet::derive_public_key_from_seed(profile, &seed0)?
            };
            let comm0 = key_commitment(profile, &pk0)?;
            let desc0 = registration_descriptor_from_parts(profile, comm0)
                .ok_or("invalid rotating commitment")?;
            if descriptor_account_id(&desc0) != *expected_account {
                return Err("rotating account does not match session secret");
            }
            return Ok(gen_seed);
        }
        Err("unsupported classical profile for PQ/rotating session derivation")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn all_five_rotating_profiles_sign_verify_and_roundtrip_string() {
        let master = [0x55u8; 32];
        let msg = b"rotating-consensus-msg";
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
            let account = descriptor_account_id(&desc);

            // Test both generation 0 and a rotated generation 3!
            for generation in [0u64, 3u64] {
                let gen_seed = wallet::derive_wallet_seed(&master, profile, generation)
                    .expect("derive gen seed");
                let pk = if generation == 0 {
                    pk0.clone()
                } else {
                    wallet::derive_public_key_from_seed(profile, &gen_seed).expect("derive pk")
                };
                let rot = RotatingAuthorityId::new(account, profile, generation, pk)
                    .expect("valid rotating id");
                if generation == 0 {
                    assert!(rot.is_valid_gen0_binding());
                } else {
                    assert!(!rot.is_valid_gen0_binding());
                }
                let repr = rot.to_string_repr();
                assert_eq!(
                    RotatingAuthorityId::from_string_repr(&repr).expect("parse repr"),
                    rot
                );
                let sig = wallet::sign_consensus_with_key_seed(profile, &gen_seed, msg)
                    .expect("sign rotating");
                assert_eq!(sig.len(), profile.signature_len());
                assert!(verify_rotating_signature(&rot, msg, &sig));
                assert!(!verify_rotating_signature(&rot, b"wrong", &sig));
            }
        }
    }

    #[test]
    fn consensus_session_derivation_is_disjoint_from_wallet_keys_and_across_roles() {
        let secret = [0x42u8; 32];
        for profile in PQ_AND_ROTATING_PROFILES {
            let wallet_seed = wallet::derive_wallet_seed(&secret, profile, 0).expect("wallet");
            let aura_seed = session::derive_consensus_session_seed(
                &secret,
                session::ConsensusRole::Aura,
                profile,
                0,
            )
            .expect("aura");
            let gran_seed = session::derive_consensus_session_seed(
                &secret,
                session::ConsensusRole::Grandpa,
                profile,
                0,
            )
            .expect("gran");
            assert_ne!(
                &*aura_seed, &*wallet_seed,
                "Aura seed must not match wallet tx seed"
            );
            assert_ne!(
                &*gran_seed, &*wallet_seed,
                "GRANDPA seed must not match wallet tx seed"
            );
            assert_ne!(
                &*aura_seed, &*gran_seed,
                "Aura and GRANDPA seeds must be disjoint"
            );

            let aura_uri =
                session::format_session_uri(session::ConsensusRole::Aura, profile, &secret);
            let (parsed_role, parsed_profile, parsed_secret) =
                session::parse_session_uri(&aura_uri).expect("parse session uri");
            assert_eq!(parsed_role, session::ConsensusRole::Aura);
            assert_eq!(parsed_profile, profile);
            assert_eq!(&*parsed_secret, &secret);
        }
    }
}
