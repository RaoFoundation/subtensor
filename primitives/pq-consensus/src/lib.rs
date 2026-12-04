//! Unified post-quantum, rotating, and classical consensus key primitives for Subtensor nodes.
//!
//! Mirrors Bittensor's unified 32-byte wallet model (`subtensor-hashed` / `pallet-hashed-accounts`)
//! for chain node validator roles (**Aura** block production and **GRANDPA** block finality):
//! - **Legacy classical:** raw 32-byte `Sr25519` (Aura) and `Ed25519` (GRANDPA) authority IDs.
//! - **Fixed quantum (stateless, registration-free):** `ML-DSA-65`, `Falcon-512`, `Falcon-1024`.
//!   Derived 32-byte authority IDs strictly satisfy [`rejects_legacy_public_keys`] (off-curve on both
//!   Ristretto255/Sr25519 and EdwardsY/Ed25519), so they can be swapped directly into
//!   `AdminUtils::swap_authorities` and `AdminUtils::schedule_grandpa_change` with zero prior
//!   on-chain registration.
//! - **Rotating classical & quantum (registered once, then standard 32-byte swap):**
//!   `RotatingSr25519`, `RotatingEd25519`, `RotatingMlDsa65`, `RotatingFalcon512`,
//!   `RotatingFalcon1024`. Derived 32-byte authority IDs also strictly satisfy
//!   [`rejects_legacy_public_keys`] so classical and PQ/rotating authority IDs are mathematically
//!   disjoint.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_consensus_slots::SlotDuration;
use sp_core::ConstU32;
use sp_runtime::{BoundedVec, ConsensusEngineId};
use subtensor_hashed::{falcon, mldsa};

/// Consensus engine identifier for PQ/rotating Aura block production (`PreRuntime` slot + `Seal`).
pub const PQ_AURA_ENGINE_ID: ConsensusEngineId = *b"PQAU";

/// Consensus engine identifier for unified mixed/PQ GRANDPA finality digests and justifications.
pub const PQ_GRANDPA_ENGINE_ID: ConsensusEngineId = *b"PQGP";

/// Protocol version for consensus descriptors and transcripts.
pub const CONSENSUS_KEY_VERSION: u8 = 1;

/// Maximum encoded public-key bytes across all supported profiles (ML-DSA-65 = 1,952 bytes).
pub const MAX_PUBLIC_KEY_LEN: u32 = 1952;

/// Maximum encoded signature bytes across all supported profiles (ML-DSA-65 = 3,309 bytes).
pub const MAX_SIGNATURE_LEN: u32 = 3309;

/// Commitment width in bytes (64-byte SHAKE256 digest).
pub const COMMITMENT_LEN: usize = 64;

/// Maximum bound for deterministic off-curve base-index search when deriving consensus keys.
pub const OFF_CURVE_SEARCH_LIMIT: u64 = 256;

/// Domain separators (strictly disjoint from wallet `ROLE_TRANSACTION = 0` domains).
pub const KEY_COMMITMENT_DOMAIN: &[u8] = b"bittensor/consensus/v1/key";
pub const AUTHORITY_ID_DOMAIN: &[u8] = b"bittensor/consensus/v1/authority";
pub const PK_MERKLE_LEAF_DOMAIN: &[u8] = b"bittensor/consensus/v1/pk-leaf";
pub const PK_MERKLE_NODE_DOMAIN: &[u8] = b"bittensor/consensus/v1/pk-node";
pub const AURA_SEAL_DOMAIN: &[u8] = b"bittensor/consensus/v1/aura-seal-msg";
pub const AURA_SEAL_CONTEXT: &[u8] = b"bittensor/consensus/v1/aura-seal";
pub const GRANDPA_VOTE_DOMAIN: &[u8] = b"bittensor/consensus/v1/grandpa-vote-msg";
pub const GRANDPA_VOTE_CONTEXT: &[u8] = b"bittensor/consensus/v1/grandpa-vote";
pub const POP_DOMAIN: &[u8] = b"bittensor/consensus/v1/pop-msg";
pub const POP_CONTEXT: &[u8] = b"bittensor/consensus/v1/pop";
pub const KEY_DERIVATION_SALT: &[u8] = b"bittensor/consensus/v1/derive";

/// Permanent 32-byte authority identity hash (or raw 32-byte public key for legacy classical).
pub type AuthorityIdHash = [u8; 32];

/// 64-byte SHAKE256 key commitment.
pub type KeyCommitment = [u8; COMMITMENT_LEN];

/// Monotonic GRANDPA authority-set identifier.
pub type SetId = u64;

/// Monotonic GRANDPA voting round number.
pub type RoundNumber = u64;

/// Authority voting weight in GRANDPA.
pub type AuthorityWeight = u64;

/// Bounded public-key container (`<= 1,952` bytes).
pub type ConsensusPublicKey = BoundedVec<u8, ConstU32<MAX_PUBLIC_KEY_LEN>>;

/// Bounded signature container (`<= 3,309` bytes).
pub type ConsensusSignature = BoundedVec<u8, ConstU32<MAX_SIGNATURE_LEN>>;

/// Returns `true` iff `id` is NOT a valid compressed Ed25519 or Ristretto255/Sr25519 point.
///
/// Reuses the exact check from `subtensor-hashed` stateless quantum wallets so classical
/// `Sr25519`/`Ed25519` validator keys and PQ/rotating validator authority IDs are strictly
/// disjoint.
pub fn rejects_legacy_public_keys(id: &AuthorityIdHash) -> bool {
    mldsa::rejects_legacy_public_keys(id)
}

/// Consensus role, strictly separate from wallet `ROLE_TRANSACTION = 0`.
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
pub enum ConsensusRole {
    /// Block production (Aura).
    #[codec(index = 1)]
    Aura = 1,
    /// Block finality (GRANDPA).
    #[codec(index = 2)]
    Grandpa = 2,
}

impl ConsensusRole {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn key_type_tag(self) -> [u8; 4] {
        match self {
            Self::Aura => *b"pqa1",
            Self::Grandpa => *b"pqg1",
        }
    }
}

/// Validator key profile matching Subtensor's immutable wallet profile IDs (`1, 3..=9`),
/// plus `ClassicalEd25519 (10)` for legacy unregistered Ed25519 authorities participating in
/// mixed GRANDPA rounds.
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
    /// Legacy unregistered classical Ed25519 GRANDPA authority (mixed-set voting only).
    #[codec(index = 10)]
    ClassicalEd25519 = 10,
}

/// All 8 PQ and rotating consensus key profiles supported for key generation and registration.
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

impl ConsensusKeyProfile {
    pub const fn as_u8(self) -> u8 {
        self as u8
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
            _ => None,
        }
    }

    /// True for legacy unregistered classical Ed25519 authorities in mixed GRANDPA rounds.
    pub const fn is_classical(self) -> bool {
        matches!(self, Self::ClassicalEd25519)
    }

    /// True for post-quantum schemes (ML-DSA-65, Falcon-512, Falcon-1024).
    pub const fn is_quantum(self) -> bool {
        matches!(
            self,
            Self::RotatingMlDsa65
                | Self::FixedMlDsa65
                | Self::RotatingFalcon512
                | Self::FixedFalcon512
                | Self::RotatingFalcon1024
                | Self::FixedFalcon1024
        )
    }

    /// True for rotating-commitment profiles (classical rotating or quantum rotating).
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

    /// True for stateless registration-free fixed quantum profiles.
    pub const fn is_fixed_quantum(self) -> bool {
        matches!(
            self,
            Self::FixedMlDsa65 | Self::FixedFalcon512 | Self::FixedFalcon1024
        )
    }

    /// True for any non-rotating profile (fixed quantum or legacy classical Ed25519).
    pub const fn is_fixed(self) -> bool {
        !self.is_rotating()
    }

    /// Exact canonical public-key length in bytes.
    pub const fn public_key_len(self) -> usize {
        match self {
            Self::RotatingSr25519 | Self::RotatingEd25519 | Self::ClassicalEd25519 => 32,
            Self::RotatingMlDsa65 | Self::FixedMlDsa65 => mldsa::PUBLIC_KEY_LEN,
            Self::RotatingFalcon512 | Self::FixedFalcon512 => falcon::PUBLIC_KEY_LEN_512,
            Self::RotatingFalcon1024 | Self::FixedFalcon1024 => falcon::PUBLIC_KEY_LEN_1024,
        }
    }

    /// Exact canonical signature length in bytes.
    pub const fn signature_len(self) -> usize {
        match self {
            Self::RotatingSr25519 | Self::RotatingEd25519 | Self::ClassicalEd25519 => 64,
            Self::RotatingMlDsa65 | Self::FixedMlDsa65 => mldsa::SIGNATURE_LEN,
            Self::RotatingFalcon512 | Self::FixedFalcon512 => falcon::SIGNATURE_LEN_512,
            Self::RotatingFalcon1024 | Self::FixedFalcon1024 => falcon::SIGNATURE_LEN_1024,
        }
    }

    /// Underlying `subtensor_hashed::falcon` profile tag when this is a Falcon profile.
    pub const fn falcon_profile(self) -> Option<u8> {
        match self {
            Self::RotatingFalcon512 => Some(falcon::ALGORITHM_512),
            Self::FixedFalcon512 => Some(falcon::FIXED_ALGORITHM_512),
            Self::RotatingFalcon1024 => Some(falcon::ALGORITHM_1024),
            Self::FixedFalcon1024 => Some(falcon::FIXED_ALGORITHM_1024),
            _ => None,
        }
    }

    /// Parse human-readable CLI/config profile names for the 8 PQ/rotating profiles.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "rotating-sr25519" | "hashed-sr25519" => Some(Self::RotatingSr25519),
            "rotating-ed25519" | "hashed-ed25519" => Some(Self::RotatingEd25519),
            "rotating-mldsa65" | "rotating-ml-dsa-65" | "mldsa65-hashed" => {
                Some(Self::RotatingMlDsa65)
            }
            "mldsa65" | "ml-dsa-65" | "fixed-mldsa65" | "fixed-ml-dsa-65" => {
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
            _ => None,
        }
    }

    pub const fn as_name(self) -> &'static str {
        match self {
            Self::RotatingSr25519 => "rotating-sr25519",
            Self::RotatingEd25519 => "rotating-ed25519",
            Self::RotatingMlDsa65 => "rotating-mldsa65",
            Self::FixedMlDsa65 => "fixed-mldsa65",
            Self::RotatingFalcon512 => "rotating-falcon512",
            Self::FixedFalcon512 => "fixed-falcon512",
            Self::RotatingFalcon1024 => "rotating-falcon1024",
            Self::FixedFalcon1024 => "fixed-falcon1024",
            Self::ClassicalEd25519 => "classical-ed25519",
        }
    }
}

/// Immutable authority identity descriptor for PQ and rotating validator keys.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct ConsensusDescriptor {
    pub version: u8,
    pub role: ConsensusRole,
    pub profile: ConsensusKeyProfile,
    #[serde(with = "serde_bytes_64")]
    pub initial_commitment: KeyCommitment,
}

impl ConsensusDescriptor {
    /// True iff version, profile, commitment, and off-curve authority-ID invariants all hold.
    pub fn is_valid(&self) -> bool {
        self.version == CONSENSUS_KEY_VERSION
            && !self.profile.is_classical()
            && self.initial_commitment != [0u8; COMMITMENT_LEN]
            && rejects_legacy_public_keys(&self.authority_id())
    }

    /// True iff this descriptor qualifies for registration-free stateless fixed PQ verification.
    pub fn is_valid_stateless(&self) -> bool {
        self.is_valid() && self.profile.is_fixed_quantum()
    }

    pub fn authority_id(&self) -> AuthorityIdHash {
        authority_id(self)
    }
}

/// On-chain state record for a registered PQ or rotating consensus authority.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct AuthorityRecord {
    pub authority_id: AuthorityIdHash,
    pub descriptor: ConsensusDescriptor,
    pub generation: u64,
    pub current_commitment: KeyCommitment,
    /// Active public key when publicly disclosed on-chain (always `Some` for registered fixed PQ
    /// profiles and registered GRANDPA authorities; `None` for unrevealed rotating Aura
    /// generations).
    pub active_public_key: Option<ConsensusPublicKey>,
    /// Next-generation commitment staged on-chain for rotating GRANDPA authorities.
    pub next_commitment: Option<KeyCommitment>,
}

/// Resolved runtime view of an Aura authority slot inside `Aura::Authorities`.
#[allow(clippy::large_enum_variant)]
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub enum AuraAuthorityEntry {
    /// Legacy unregistered on-curve classical Sr25519 authority.
    #[codec(index = 0)]
    ClassicalSr25519 { authority_id: AuthorityIdHash },
    /// Unregistered off-curve fixed quantum authority (`rejects_legacy_public_keys` holds).
    #[codec(index = 1)]
    StatelessFixedPq { authority_id: AuthorityIdHash },
    /// Registered rotating (or optionally pre-registered fixed PQ) authority.
    #[codec(index = 2)]
    Registered(AuthorityRecord),
}

impl AuraAuthorityEntry {
    pub const fn authority_id(&self) -> AuthorityIdHash {
        match self {
            Self::ClassicalSr25519 { authority_id } | Self::StatelessFixedPq { authority_id } => {
                *authority_id
            }
            Self::Registered(rec) => rec.authority_id,
        }
    }

    pub const fn is_classical(&self) -> bool {
        matches!(self, Self::ClassicalSr25519 { .. })
    }

    pub const fn generation(&self) -> u64 {
        match self {
            Self::ClassicalSr25519 { .. } | Self::StatelessFixedPq { .. } => 0,
            Self::Registered(rec) => rec.generation,
        }
    }
}

/// Resolved runtime view of a GRANDPA authority entry inside `Grandpa::Authorities`.
#[allow(clippy::large_enum_variant)]
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub enum GrandpaAuthorityEntry {
    /// Legacy unregistered on-curve classical Ed25519 authority (`authority_id` is the 32-B PK).
    #[codec(index = 0)]
    ClassicalEd25519 { authority_id: AuthorityIdHash },
    /// Unregistered off-curve fixed quantum authority (`rejects_legacy_public_keys` holds).
    #[codec(index = 1)]
    StatelessFixedPq { authority_id: AuthorityIdHash },
    /// Registered rotating (or optionally pre-registered fixed PQ) authority.
    #[codec(index = 2)]
    Registered(AuthorityRecord),
}

impl GrandpaAuthorityEntry {
    pub const fn authority_id(&self) -> AuthorityIdHash {
        match self {
            Self::ClassicalEd25519 { authority_id } | Self::StatelessFixedPq { authority_id } => {
                *authority_id
            }
            Self::Registered(rec) => rec.authority_id,
        }
    }

    pub const fn is_classical(&self) -> bool {
        matches!(self, Self::ClassicalEd25519 { .. })
    }

    pub const fn generation(&self) -> u64 {
        match self {
            Self::ClassicalEd25519 { .. } | Self::StatelessFixedPq { .. } => 0,
            Self::Registered(rec) => rec.generation,
        }
    }

    /// Encode canonical domain-separated Merkle leaf payload for this authority entry.
    pub fn encode_merkle_leaf(&self, weight: AuthorityWeight) -> Vec<u8> {
        let mut buf = PK_MERKLE_LEAF_DOMAIN.to_vec();
        match self {
            Self::ClassicalEd25519 { authority_id } => {
                (0u8, authority_id, weight).encode_to(&mut buf);
            }
            Self::StatelessFixedPq { authority_id } => {
                (1u8, authority_id, weight).encode_to(&mut buf);
            }
            Self::Registered(rec) => {
                (
                    2u8,
                    rec.authority_id,
                    rec.descriptor.profile,
                    rec.generation,
                    rec.current_commitment,
                    weight,
                )
                    .encode_to(&mut buf);
            }
        }
        buf
    }
}

/// One-time consensus key registration payload (required for rotating keys; optional for fixed
/// quantum keys that wish to cache their public key on-chain to omit it from seals/votes).
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum ConsensusKeyRegistration {
    #[codec(index = 0)]
    Aura {
        descriptor: ConsensusDescriptor,
        /// `None` for rotating Aura (keeps gen-0 PK hidden until first block); `Some(pk)` for
        /// optionally pre-registered fixed quantum Aura.
        #[serde(default, with = "serde_opt_bounded_bytes")]
        public_key: Option<ConsensusPublicKey>,
    },
    #[codec(index = 1)]
    Grandpa {
        descriptor: ConsensusDescriptor,
        /// Active generation-0 public key for GRANDPA vote verification.
        #[serde(with = "serde_bounded_bytes")]
        active_public_key: ConsensusPublicKey,
        /// Required for rotating GRANDPA (commits to generation 1); `None` for fixed quantum.
        #[serde(default, with = "serde_opt_bytes_64")]
        next_commitment: Option<KeyCommitment>,
    },
}

/// Pre-runtime digest payload placed inside `DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, ...)`
/// before block execution so rotating Aura authorities advance their on-chain generation and
/// key commitment deterministically per fork during `on_initialize`.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct PqAuraPreDigest {
    pub slot: u64,
    pub authority_id: AuthorityIdHash,
    pub generation: u64,
    /// Present (nonzero, != current commitment) for rotating Aura profiles; `None` for fixed.
    pub next_commitment: Option<KeyCommitment>,
}

/// Block header seal payload placed inside `DigestItem::Seal(PQ_AURA_ENGINE_ID, ...)`.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct PqAuraSeal {
    pub authority_id: AuthorityIdHash,
    pub profile: ConsensusKeyProfile,
    pub generation: u64,
    /// Present for rotating profiles (reveals the key matching on-chain `current_commitment`)
    /// and for unregistered stateless fixed quantum profiles (binds PK to off-curve `authority_id`).
    /// `None` for pre-registered fixed quantum profiles (uses on-chain `active_public_key`).
    pub revealed_public_key: Option<ConsensusPublicKey>,
    /// Present for rotating profiles (nonzero, != current commitment); `None` for fixed profiles.
    pub next_commitment: Option<KeyCommitment>,
    pub signature: ConsensusSignature,
}

/// Proof of possession proving the caller controls the secret key for a consensus public key.
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct ProofOfPossession {
    pub authority_id: AuthorityIdHash,
    pub role: ConsensusRole,
    pub profile: ConsensusKeyProfile,
    pub generation: u64,
    #[serde(with = "serde_bounded_bytes")]
    pub public_key: ConsensusPublicKey,
    #[serde(default, with = "serde_opt_bytes_64")]
    pub next_commitment: Option<KeyCommitment>,
    #[serde(with = "serde_bounded_bytes")]
    pub signature: ConsensusSignature,
}

/// Consensus log emitted in block headers under `PQ_GRANDPA_ENGINE_ID` whenever the unified
/// mixed/PQ GRANDPA authority set changes (enabling compact warp-sync verification).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub enum PqGrandpaConsensusLog {
    #[codec(index = 1)]
    ScheduledChange {
        set_id: SetId,
        next_authorities: Vec<(AuthorityIdHash, AuthorityWeight)>,
        pk_merkle_root: [u8; 32],
        delay: u32,
    },
    #[codec(index = 2)]
    ForcedChange {
        median_last_finalized: u32,
        set_id: SetId,
        next_authorities: Vec<(AuthorityIdHash, AuthorityWeight)>,
        pk_merkle_root: [u8; 32],
        delay: u32,
    },
}

/// Vote kind in unified GRANDPA (mirrors `finality_grandpa::Message`).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub enum PqGrandpaVoteKind {
    #[codec(index = 0)]
    Prevote,
    #[codec(index = 1)]
    Precommit,
    #[codec(index = 2)]
    PrimaryPropose,
}

/// Canonical GRANDPA vote payload signed by a validator.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub struct PqGrandpaVote<Hash, Number> {
    pub kind: PqGrandpaVoteKind,
    pub target_hash: Hash,
    pub target_number: Number,
}

/// Signed unified GRANDPA vote supporting classical Ed25519, stateless fixed PQ, and registered
/// rotating/PQ authorities in the same round.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct SignedPqGrandpaVote<Hash, Number> {
    pub vote: PqGrandpaVote<Hash, Number>,
    pub authority_id: AuthorityIdHash,
    pub profile: ConsensusKeyProfile,
    pub generation: u64,
    /// `Some(pk)` ONLY for unregistered stateless fixed quantum authorities; `None` for
    /// `ClassicalEd25519` (where `authority_id` IS the 32-B Ed25519 PK) and registered records.
    pub revealed_public_key: Option<ConsensusPublicKey>,
    pub signature: ConsensusSignature,
}

/// On-chain verifiable unified GRANDPA equivocation proof (two conflicting votes in the same
/// `(set_id, round)` by the same authority across classical, stateless fixed PQ, or rotating keys).
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct PqGrandpaEquivocationProof<Hash, Number> {
    pub set_id: SetId,
    pub round: RoundNumber,
    pub authority_id: AuthorityIdHash,
    pub profile: ConsensusKeyProfile,
    pub generation: u64,
    pub revealed_public_key: Option<ConsensusPublicKey>,
    pub first_vote: PqGrandpaVote<Hash, Number>,
    pub first_signature: ConsensusSignature,
    pub second_vote: PqGrandpaVote<Hash, Number>,
    pub second_signature: ConsensusSignature,
}

/// Compute the canonical 64-byte SHAKE256 commitment for a consensus public key.
pub fn key_commitment(
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    public_key: &[u8],
) -> Result<KeyCommitment, &'static str> {
    if profile.is_classical() {
        return Err("Classical Ed25519 does not use hashed consensus commitments");
    }
    if public_key.len() != profile.public_key_len() {
        return Err("Invalid consensus public key length for profile");
    }
    Ok(mldsa::shake256_64(&[
        KEY_COMMITMENT_DOMAIN,
        &[CONSENSUS_KEY_VERSION, role.as_u8(), profile.as_u8()],
        public_key,
    ]))
}

/// Compute the permanent 32-byte `AuthorityIdHash` from an immutable descriptor.
pub fn authority_id(descriptor: &ConsensusDescriptor) -> AuthorityIdHash {
    let mut bytes = AUTHORITY_ID_DOMAIN.to_vec();
    descriptor.encode_to(&mut bytes);
    sp_core::hashing::blake2_256(&bytes)
}

/// Compute a canonical 32-byte BLAKE2b-256 Merkle root over a unified GRANDPA authority set.
pub fn authority_set_entry_root(entries: &[(GrandpaAuthorityEntry, AuthorityWeight)]) -> [u8; 32] {
    if entries.is_empty() {
        return [0u8; 32];
    }
    let mut level: Vec<[u8; 32]> = entries
        .iter()
        .map(|(entry, weight)| sp_core::hashing::blake2_256(&entry.encode_merkle_leaf(*weight)))
        .collect();

    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        let mut i = 0usize;
        while i < level.len() {
            let Some(left) = level.get(i).copied() else {
                break;
            };
            let right = level.get(i.saturating_add(1)).copied().unwrap_or(left);
            let mut buf = PK_MERKLE_NODE_DOMAIN.to_vec();
            buf.extend_from_slice(&left);
            buf.extend_from_slice(&right);
            next.push(sp_core::hashing::blake2_256(&buf));
            i = i.saturating_add(2);
        }
        level = next;
    }
    level.first().copied().unwrap_or([0u8; 32])
}

/// Validate canonical public key bytes for the declared profile.
pub fn validate_public_key(profile: ConsensusKeyProfile, public_key: &[u8]) -> bool {
    if public_key.len() != profile.public_key_len() {
        return false;
    }
    match profile {
        ConsensusKeyProfile::RotatingSr25519
        | ConsensusKeyProfile::RotatingEd25519
        | ConsensusKeyProfile::ClassicalEd25519 => public_key != [0u8; 32],
        ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
            public_key.iter().any(|&b| b != 0)
        }
        ConsensusKeyProfile::RotatingFalcon512
        | ConsensusKeyProfile::FixedFalcon512
        | ConsensusKeyProfile::RotatingFalcon1024
        | ConsensusKeyProfile::FixedFalcon1024 => {
            let expected_header = match profile {
                ConsensusKeyProfile::RotatingFalcon512 | ConsensusKeyProfile::FixedFalcon512 => {
                    0x09u8
                }
                _ => 0x0au8,
            };
            public_key.first().copied() == Some(expected_header)
        }
    }
}

/// Construct the canonical Aura block-seal signing transcript.
pub fn aura_seal_message(
    pre_hash: &[u8; 32],
    slot: u64,
    authority_id: &AuthorityIdHash,
    profile: ConsensusKeyProfile,
    generation: u64,
    next_commitment: Option<&KeyCommitment>,
) -> Vec<u8> {
    let mut msg = AURA_SEAL_DOMAIN.to_vec();
    (
        CONSENSUS_KEY_VERSION,
        pre_hash,
        slot,
        authority_id,
        profile,
        generation,
        next_commitment,
    )
        .encode_to(&mut msg);
    msg
}

/// Construct the canonical GRANDPA vote signing transcript.
pub fn grandpa_vote_message<Hash: Encode, Number: Encode>(
    vote: &PqGrandpaVote<Hash, Number>,
    round: RoundNumber,
    set_id: SetId,
    authority_id: &AuthorityIdHash,
    profile: ConsensusKeyProfile,
    generation: u64,
) -> Vec<u8> {
    let mut msg = GRANDPA_VOTE_DOMAIN.to_vec();
    (
        CONSENSUS_KEY_VERSION,
        vote,
        round,
        set_id,
        authority_id,
        profile,
        generation,
    )
        .encode_to(&mut msg);
    msg
}

/// Domain-separated 32-byte digest signed by classical Sr25519/Ed25519 consensus keys.
pub fn classical_domain_digest(context: &[u8], message: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(
        context
            .len()
            .saturating_add(message.len())
            .saturating_add(4),
    );
    (context, message).encode_to(&mut buf);
    sp_core::hashing::blake2_256(&buf)
}

/// Construct the canonical Proof-of-Possession signing transcript.
pub fn pop_message(
    authority_id: &AuthorityIdHash,
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    generation: u64,
    public_key: &[u8],
    next_commitment: Option<&KeyCommitment>,
) -> Vec<u8> {
    let mut msg = POP_DOMAIN.to_vec();
    (
        CONSENSUS_KEY_VERSION,
        authority_id,
        role,
        profile,
        generation,
        public_key,
        next_commitment,
    )
        .encode_to(&mut msg);
    msg
}

/// Verify a raw consensus signature across classical Ed25519, rotating classical, and PQ profiles.
#[cfg(feature = "verify")]
pub fn verify_raw_signature(
    profile: ConsensusKeyProfile,
    public_key: &[u8],
    message: &[u8],
    context: &[u8],
    signature: &[u8],
) -> bool {
    if public_key.len() != profile.public_key_len() || signature.len() != profile.signature_len() {
        return false;
    }
    match profile {
        ConsensusKeyProfile::RotatingSr25519 => {
            let Ok(pk) = <[u8; 32]>::try_from(public_key) else {
                return false;
            };
            let Ok(sig) = <[u8; 64]>::try_from(signature) else {
                return false;
            };
            let digest = classical_domain_digest(context, message);
            sp_io::crypto::sr25519_verify(
                &sp_core::sr25519::Signature::from_raw(sig),
                &digest,
                &sp_core::sr25519::Public::from_raw(pk),
            )
        }
        ConsensusKeyProfile::RotatingEd25519 | ConsensusKeyProfile::ClassicalEd25519 => {
            let Ok(pk) = <[u8; 32]>::try_from(public_key) else {
                return false;
            };
            let Ok(sig) = <[u8; 64]>::try_from(signature) else {
                return false;
            };
            let digest = classical_domain_digest(context, message);
            sp_io::crypto::ed25519_verify(
                &sp_core::ed25519::Signature::from_raw(sig),
                &digest,
                &sp_core::ed25519::Public::from_raw(pk),
            )
        }
        ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
            let Ok(pk) = <&mldsa::PublicKeyBytes>::try_from(public_key) else {
                return false;
            };
            let Ok(sig) = <&mldsa::SignatureBytes>::try_from(signature) else {
                return false;
            };
            mldsa::verify_message(pk, message, context, sig)
        }
        ConsensusKeyProfile::RotatingFalcon512
        | ConsensusKeyProfile::FixedFalcon512
        | ConsensusKeyProfile::RotatingFalcon1024
        | ConsensusKeyProfile::FixedFalcon1024 => {
            let Some(falcon_profile) = profile.falcon_profile() else {
                return false;
            };
            falcon::verify_message(falcon_profile, public_key, message, context, signature)
        }
    }
}

/// Verify an Aura block seal against a registered on-chain [`AuthorityRecord`].
#[cfg(feature = "verify")]
pub fn verify_aura_seal(
    record: &AuthorityRecord,
    pre_hash: &[u8; 32],
    slot: u64,
    seal: &PqAuraSeal,
) -> bool {
    if !record.descriptor.is_valid()
        || record.descriptor.role != ConsensusRole::Aura
        || seal.authority_id != record.authority_id
        || seal.profile != record.descriptor.profile
        || seal.generation != record.generation
    {
        return false;
    }

    let pk_bytes: &[u8] = if seal.profile.is_rotating() {
        let Some(ref revealed) = seal.revealed_public_key else {
            return false;
        };
        let Some(next) = seal.next_commitment else {
            return false;
        };
        if next == [0u8; COMMITMENT_LEN] || next == record.current_commitment {
            return false;
        }
        if record.generation == u64::MAX {
            return false;
        }
        let Ok(computed_commitment) =
            key_commitment(ConsensusRole::Aura, seal.profile, revealed.as_slice())
        else {
            return false;
        };
        if computed_commitment != record.current_commitment {
            return false;
        }
        revealed.as_slice()
    } else {
        if seal.generation != 0
            || seal.revealed_public_key.is_some()
            || seal.next_commitment.is_some()
        {
            return false;
        }
        let Some(ref active) = record.active_public_key else {
            return false;
        };
        active.as_slice()
    };

    let msg = aura_seal_message(
        pre_hash,
        slot,
        &seal.authority_id,
        seal.profile,
        seal.generation,
        seal.next_commitment.as_ref(),
    );
    verify_raw_signature(
        seal.profile,
        pk_bytes,
        &msg,
        AURA_SEAL_CONTEXT,
        seal.signature.as_slice(),
    )
}

/// Verify a `PQAU` Aura block seal against any resolved [`AuraAuthorityEntry`]:
/// - `ClassicalSr25519`: always rejected (classical slots must use classical `AURA` seals).
/// - `StatelessFixedPq`: verifies off-curve `authority_id` binding + `revealed_public_key` + PQ sig.
/// - `Registered`: delegates to [`verify_aura_seal`].
#[cfg(feature = "verify")]
pub fn verify_aura_seal_entry(
    entry: &AuraAuthorityEntry,
    pre_hash: &[u8; 32],
    slot: u64,
    seal: &PqAuraSeal,
) -> bool {
    match entry {
        AuraAuthorityEntry::ClassicalSr25519 { .. } => false,
        AuraAuthorityEntry::StatelessFixedPq { authority_id } => {
            if seal.authority_id != *authority_id
                || !seal.profile.is_fixed_quantum()
                || seal.generation != 0
                || seal.next_commitment.is_some()
                || !rejects_legacy_public_keys(authority_id)
            {
                return false;
            }
            let Some(ref revealed_pk) = seal.revealed_public_key else {
                return false;
            };
            if !validate_public_key(seal.profile, revealed_pk.as_slice()) {
                return false;
            }
            let Ok(comm) =
                key_commitment(ConsensusRole::Aura, seal.profile, revealed_pk.as_slice())
            else {
                return false;
            };
            let desc = ConsensusDescriptor {
                version: CONSENSUS_KEY_VERSION,
                role: ConsensusRole::Aura,
                profile: seal.profile,
                initial_commitment: comm,
            };
            if !desc.is_valid_stateless() || desc.authority_id() != *authority_id {
                return false;
            }
            let msg = aura_seal_message(pre_hash, slot, &seal.authority_id, seal.profile, 0, None);
            verify_raw_signature(
                seal.profile,
                revealed_pk.as_slice(),
                &msg,
                AURA_SEAL_CONTEXT,
                seal.signature.as_slice(),
            )
        }
        AuraAuthorityEntry::Registered(record) => verify_aura_seal(record, pre_hash, slot, seal),
    }
}

/// Verify a signed unified GRANDPA vote against any resolved [`GrandpaAuthorityEntry`].
#[cfg(feature = "verify")]
pub fn verify_grandpa_vote_entry<Hash: Encode, Number: Encode>(
    entry: &GrandpaAuthorityEntry,
    round: RoundNumber,
    set_id: SetId,
    signed: &SignedPqGrandpaVote<Hash, Number>,
) -> bool {
    match entry {
        GrandpaAuthorityEntry::ClassicalEd25519 { authority_id } => {
            if signed.authority_id != *authority_id
                || signed.profile != ConsensusKeyProfile::ClassicalEd25519
                || signed.generation != 0
                || signed.revealed_public_key.is_some()
                || rejects_legacy_public_keys(authority_id)
            {
                return false;
            }
            let msg = grandpa_vote_message(
                &signed.vote,
                round,
                set_id,
                &signed.authority_id,
                ConsensusKeyProfile::ClassicalEd25519,
                0,
            );
            verify_raw_signature(
                ConsensusKeyProfile::ClassicalEd25519,
                authority_id.as_slice(),
                &msg,
                GRANDPA_VOTE_CONTEXT,
                signed.signature.as_slice(),
            )
        }
        GrandpaAuthorityEntry::StatelessFixedPq { authority_id } => {
            if signed.authority_id != *authority_id
                || !signed.profile.is_fixed_quantum()
                || signed.generation != 0
                || !rejects_legacy_public_keys(authority_id)
            {
                return false;
            }
            let Some(ref revealed_pk) = signed.revealed_public_key else {
                return false;
            };
            if !validate_public_key(signed.profile, revealed_pk.as_slice()) {
                return false;
            }
            let Ok(comm) = key_commitment(
                ConsensusRole::Grandpa,
                signed.profile,
                revealed_pk.as_slice(),
            ) else {
                return false;
            };
            let desc = ConsensusDescriptor {
                version: CONSENSUS_KEY_VERSION,
                role: ConsensusRole::Grandpa,
                profile: signed.profile,
                initial_commitment: comm,
            };
            if !desc.is_valid_stateless() || desc.authority_id() != *authority_id {
                return false;
            }
            let msg = grandpa_vote_message(
                &signed.vote,
                round,
                set_id,
                &signed.authority_id,
                signed.profile,
                0,
            );
            verify_raw_signature(
                signed.profile,
                revealed_pk.as_slice(),
                &msg,
                GRANDPA_VOTE_CONTEXT,
                signed.signature.as_slice(),
            )
        }
        GrandpaAuthorityEntry::Registered(record) => {
            if !record.descriptor.is_valid()
                || record.descriptor.role != ConsensusRole::Grandpa
                || signed.authority_id != record.authority_id
                || signed.profile != record.descriptor.profile
                || signed.generation != record.generation
                || signed.revealed_public_key.is_some()
            {
                return false;
            }
            let Some(ref pk) = record.active_public_key else {
                return false;
            };
            let msg = grandpa_vote_message(
                &signed.vote,
                round,
                set_id,
                &signed.authority_id,
                signed.profile,
                signed.generation,
            );
            verify_raw_signature(
                signed.profile,
                pk.as_slice(),
                &msg,
                GRANDPA_VOTE_CONTEXT,
                signed.signature.as_slice(),
            )
        }
    }
}

/// Verify a Proof of Possession signature.
#[cfg(feature = "verify")]
pub fn verify_pop(pop: &ProofOfPossession) -> bool {
    if pop.profile.is_classical()
        || !validate_public_key(pop.profile, pop.public_key.as_slice())
        || !rejects_legacy_public_keys(&pop.authority_id)
    {
        return false;
    }
    if pop.profile.is_rotating() {
        let Some(next) = pop.next_commitment else {
            return false;
        };
        let Ok(cur) = key_commitment(pop.role, pop.profile, pop.public_key.as_slice()) else {
            return false;
        };
        if next == [0u8; COMMITMENT_LEN] || next == cur {
            return false;
        }
    } else if pop.generation != 0 || pop.next_commitment.is_some() {
        return false;
    }
    let msg = pop_message(
        &pop.authority_id,
        pop.role,
        pop.profile,
        pop.generation,
        pop.public_key.as_slice(),
        pop.next_commitment.as_ref(),
    );
    verify_raw_signature(
        pop.profile,
        pop.public_key.as_slice(),
        &msg,
        POP_CONTEXT,
        pop.signature.as_slice(),
    )
}

/// Verify a unified GRANDPA equivocation proof across classical Ed25519, stateless fixed PQ,
/// and registered rotating/PQ authority entries.
#[cfg(feature = "verify")]
pub fn verify_grandpa_equivocation_entry<Hash: Encode + PartialEq, Number: Encode + PartialEq>(
    entry: &GrandpaAuthorityEntry,
    proof: &PqGrandpaEquivocationProof<Hash, Number>,
) -> bool {
    if proof.first_vote.kind != proof.second_vote.kind || proof.first_vote == proof.second_vote {
        return false;
    }
    let first = SignedPqGrandpaVote {
        vote: PqGrandpaVote {
            kind: proof.first_vote.kind,
            target_hash: &proof.first_vote.target_hash,
            target_number: &proof.first_vote.target_number,
        },
        authority_id: proof.authority_id,
        profile: proof.profile,
        generation: proof.generation,
        revealed_public_key: proof.revealed_public_key.clone(),
        signature: proof.first_signature.clone(),
    };
    let second = SignedPqGrandpaVote {
        vote: PqGrandpaVote {
            kind: proof.second_vote.kind,
            target_hash: &proof.second_vote.target_hash,
            target_number: &proof.second_vote.target_number,
        },
        authority_id: proof.authority_id,
        profile: proof.profile,
        generation: proof.generation,
        revealed_public_key: proof.revealed_public_key.clone(),
        signature: proof.second_signature.clone(),
    };
    verify_grandpa_vote_entry(entry, proof.round, proof.set_id, &first)
        && verify_grandpa_vote_entry(entry, proof.round, proof.set_id, &second)
}

/// Native/std key derivation and signing helpers (never compiled into Wasm runtime).
#[cfg(feature = "signing")]
pub mod signing {
    use super::*;
    use hkdf::Hkdf;
    use sha2::Sha512;
    use sp_core::crypto::Pair as _;
    use zeroize::Zeroizing;

    /// Expand a 32-byte seed for `(master_seed, role, profile, base_index, generation)` via
    /// HKDF-SHA512. Strictly domain-separated from wallet `ROLE_TRANSACTION = 0`.
    pub fn derive_indexed_generation_seed(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        base_index: u64,
        generation: u64,
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        if profile.is_classical() {
            return Err("Classical Ed25519 does not use HKDF consensus derivation");
        }
        let hk = Hkdf::<Sha512>::new(Some(KEY_DERIVATION_SALT), master_seed);
        let mut info = Vec::with_capacity(19);
        info.push(CONSENSUS_KEY_VERSION);
        info.push(role.as_u8());
        info.push(profile.as_u8());
        info.extend_from_slice(&base_index.to_le_bytes());
        info.extend_from_slice(&generation.to_le_bytes());
        let mut out = Zeroizing::new([0u8; 32]);
        hk.expand(&info, &mut *out)
            .map_err(|_| "HKDF expansion failed for consensus key")?;
        Ok(out)
    }

    /// Deterministically resolve the lowest `base_index < OFF_CURVE_SEARCH_LIMIT` whose
    /// generation-0 [`ConsensusDescriptor::authority_id`] satisfies [`rejects_legacy_public_keys`].
    pub fn resolve_off_curve_identity(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
    ) -> Result<(u64, ConsensusDescriptor, ConsensusPublicKey), &'static str> {
        if profile.is_classical() {
            return Err("Classical Ed25519 cannot derive a hashed consensus identity");
        }
        for base_index in 0..OFF_CURVE_SEARCH_LIMIT {
            let gen0_seed =
                derive_indexed_generation_seed(master_seed, role, profile, base_index, 0)?;
            let pk0 = public_key_from_generation_seed(profile, &gen0_seed)?;
            let initial_commitment = key_commitment(role, profile, pk0.as_slice())?;
            let descriptor = ConsensusDescriptor {
                version: CONSENSUS_KEY_VERSION,
                role,
                profile,
                initial_commitment,
            };
            if rejects_legacy_public_keys(&descriptor.authority_id()) {
                return Ok((base_index, descriptor, pk0));
            }
        }
        Err("Failed to find off-curve consensus authority ID within search bound")
    }

    /// Deterministically derive the 32-byte generation seed using the resolved off-curve base index.
    pub fn derive_generation_seed(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        generation: u64,
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        if profile.is_fixed_quantum() && generation != 0 {
            return Err("Fixed quantum consensus profile must use generation 0");
        }
        let (base_index, _, _) = resolve_off_curve_identity(master_seed, role, profile)?;
        derive_indexed_generation_seed(master_seed, role, profile, base_index, generation)
    }

    /// Derive the public key bytes for `(master_seed, role, profile, base_index, generation)`.
    pub fn derive_public_key_with_base(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        base_index: u64,
        generation: u64,
    ) -> Result<ConsensusPublicKey, &'static str> {
        if profile.is_fixed_quantum() && generation != 0 {
            return Err("Fixed quantum consensus profile must use generation 0");
        }
        let gen_seed =
            derive_indexed_generation_seed(master_seed, role, profile, base_index, generation)?;
        public_key_from_generation_seed(profile, &gen_seed)
    }

    /// Derive the public key bytes for `(master_seed, role, profile, generation)`.
    pub fn derive_public_key(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        generation: u64,
    ) -> Result<ConsensusPublicKey, &'static str> {
        let gen_seed = derive_generation_seed(master_seed, role, profile, generation)?;
        public_key_from_generation_seed(profile, &gen_seed)
    }

    /// Derive the public key bytes directly from a 32-byte generation seed.
    pub fn public_key_from_generation_seed(
        profile: ConsensusKeyProfile,
        gen_seed: &[u8; 32],
    ) -> Result<ConsensusPublicKey, &'static str> {
        let raw: Vec<u8> = match profile {
            ConsensusKeyProfile::RotatingSr25519 => {
                let pair = sp_core::sr25519::Pair::from_seed(gen_seed);
                pair.public().0.to_vec()
            }
            ConsensusKeyProfile::RotatingEd25519 | ConsensusKeyProfile::ClassicalEd25519 => {
                let pair = sp_core::ed25519::Pair::from_seed(gen_seed);
                pair.public().0.to_vec()
            }
            ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
                mldsa::public_key_from_seed(gen_seed)?.to_vec()
            }
            ConsensusKeyProfile::RotatingFalcon512
            | ConsensusKeyProfile::FixedFalcon512
            | ConsensusKeyProfile::RotatingFalcon1024
            | ConsensusKeyProfile::FixedFalcon1024 => {
                let falcon_profile = profile
                    .falcon_profile()
                    .ok_or("Invalid Falcon consensus profile")?;
                falcon::public_key_from_seed(falcon_profile, gen_seed)?
            }
        };
        ConsensusPublicKey::try_from(raw)
            .map_err(|_| "Derived consensus public key exceeds protocol bound")
    }

    /// Build the immutable off-curve [`ConsensusDescriptor`] for `(master_seed, role, profile)`.
    pub fn derive_descriptor(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
    ) -> Result<ConsensusDescriptor, &'static str> {
        let (_, descriptor, _) = resolve_off_curve_identity(master_seed, role, profile)?;
        Ok(descriptor)
    }

    /// Build a [`ConsensusKeyRegistration::Aura`] payload ready for `register_consensus_key`.
    pub fn derive_aura_registration(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
    ) -> Result<ConsensusKeyRegistration, &'static str> {
        let (_, descriptor, pk0) =
            resolve_off_curve_identity(master_seed, ConsensusRole::Aura, profile)?;
        let public_key = if profile.is_fixed_quantum() {
            Some(pk0)
        } else {
            None
        };
        Ok(ConsensusKeyRegistration::Aura {
            descriptor,
            public_key,
        })
    }

    /// Build a [`ConsensusKeyRegistration::Grandpa`] payload ready for `register_consensus_key`.
    pub fn derive_grandpa_registration(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
    ) -> Result<ConsensusKeyRegistration, &'static str> {
        let (base_index, descriptor, active_public_key) =
            resolve_off_curve_identity(master_seed, ConsensusRole::Grandpa, profile)?;
        let next_commitment = if profile.is_rotating() {
            let pk1 = derive_public_key_with_base(
                master_seed,
                ConsensusRole::Grandpa,
                profile,
                base_index,
                1,
            )?;
            Some(key_commitment(
                ConsensusRole::Grandpa,
                profile,
                pk1.as_slice(),
            )?)
        } else {
            None
        };
        Ok(ConsensusKeyRegistration::Grandpa {
            descriptor,
            active_public_key,
            next_commitment,
        })
    }

    /// Sign a raw consensus message with the derived generation key using a known `base_index`.
    #[allow(clippy::too_many_arguments)]
    pub fn sign_raw_message_with_base(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        base_index: u64,
        generation: u64,
        message: &[u8],
        context: &[u8],
        randomness: &[u8; 32],
    ) -> Result<ConsensusSignature, &'static str> {
        let gen_seed =
            derive_indexed_generation_seed(master_seed, role, profile, base_index, generation)?;
        let raw: Vec<u8> = match profile {
            ConsensusKeyProfile::RotatingSr25519 => {
                let pair = sp_core::sr25519::Pair::from_seed(&gen_seed);
                let digest = classical_domain_digest(context, message);
                pair.sign(&digest).0.to_vec()
            }
            ConsensusKeyProfile::RotatingEd25519 | ConsensusKeyProfile::ClassicalEd25519 => {
                let pair = sp_core::ed25519::Pair::from_seed(&gen_seed);
                let digest = classical_domain_digest(context, message);
                pair.sign(&digest).0.to_vec()
            }
            ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
                mldsa::sign_message(&gen_seed, message, context, randomness)?.to_vec()
            }
            ConsensusKeyProfile::RotatingFalcon512
            | ConsensusKeyProfile::FixedFalcon512
            | ConsensusKeyProfile::RotatingFalcon1024
            | ConsensusKeyProfile::FixedFalcon1024 => {
                let falcon_profile = profile
                    .falcon_profile()
                    .ok_or("Invalid Falcon consensus profile")?;
                falcon::sign_message(falcon_profile, &gen_seed, message, context, randomness)?
            }
        };
        ConsensusSignature::try_from(raw).map_err(|_| "Consensus signature exceeds protocol bound")
    }

    /// Sign a raw consensus message with the derived generation key.
    pub fn sign_raw_message(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        generation: u64,
        message: &[u8],
        context: &[u8],
        randomness: &[u8; 32],
    ) -> Result<ConsensusSignature, &'static str> {
        let (base_index, _, _) = resolve_off_curve_identity(master_seed, role, profile)?;
        sign_raw_message_with_base(
            master_seed,
            role,
            profile,
            base_index,
            generation,
            message,
            context,
            randomness,
        )
    }

    /// Build the matching [`PqAuraPreDigest`] for a block authored at `(slot, generation)`.
    pub fn build_aura_pre_digest_with_base(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        base_index: u64,
        authority_id: AuthorityIdHash,
        generation: u64,
        slot: u64,
    ) -> Result<PqAuraPreDigest, &'static str> {
        if profile.is_fixed_quantum() && generation != 0 {
            return Err("Fixed quantum Aura profile must use generation 0");
        }
        let next_commitment = if profile.is_rotating() {
            let next_gen = generation
                .checked_add(1)
                .ok_or("Aura key generation overflow")?;
            let pk_next = derive_public_key_with_base(
                master_seed,
                ConsensusRole::Aura,
                profile,
                base_index,
                next_gen,
            )?;
            Some(key_commitment(
                ConsensusRole::Aura,
                profile,
                pk_next.as_slice(),
            )?)
        } else {
            None
        };
        Ok(PqAuraPreDigest {
            slot,
            authority_id,
            generation,
            next_commitment,
        })
    }

    /// Build the matching [`PqAuraPreDigest`] for a block authored at `(slot, generation)`.
    pub fn build_aura_pre_digest(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        slot: u64,
    ) -> Result<PqAuraPreDigest, &'static str> {
        let (base_index, descriptor, _) =
            resolve_off_curve_identity(master_seed, ConsensusRole::Aura, profile)?;
        build_aura_pre_digest_with_base(
            master_seed,
            profile,
            base_index,
            descriptor.authority_id(),
            generation,
            slot,
        )
    }

    /// Create a complete [`PqAuraSeal`] using a cached `base_index`.
    ///
    /// Pass `include_fixed_public_key = true` for unregistered stateless fixed quantum authorities
    /// and `false` for pre-registered fixed quantum authorities (whose PK is already on-chain).
    #[allow(clippy::too_many_arguments)]
    pub fn sign_aura_seal_with_base(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        base_index: u64,
        authority_id: AuthorityIdHash,
        generation: u64,
        pre_hash: &[u8; 32],
        slot: u64,
        include_fixed_public_key: bool,
        randomness: &[u8; 32],
    ) -> Result<PqAuraSeal, &'static str> {
        if profile.is_fixed_quantum() && generation != 0 {
            return Err("Fixed quantum Aura profile must use generation 0");
        }
        let (revealed_public_key, next_commitment) = if profile.is_rotating() {
            let next_gen = generation
                .checked_add(1)
                .ok_or("Aura key generation overflow")?;
            let pk_cur = derive_public_key_with_base(
                master_seed,
                ConsensusRole::Aura,
                profile,
                base_index,
                generation,
            )?;
            let pk_next = derive_public_key_with_base(
                master_seed,
                ConsensusRole::Aura,
                profile,
                base_index,
                next_gen,
            )?;
            let next_comm = key_commitment(ConsensusRole::Aura, profile, pk_next.as_slice())?;
            (Some(pk_cur), Some(next_comm))
        } else if include_fixed_public_key {
            let pk0 = derive_public_key_with_base(
                master_seed,
                ConsensusRole::Aura,
                profile,
                base_index,
                0,
            )?;
            (Some(pk0), None)
        } else {
            (None, None)
        };
        let msg = aura_seal_message(
            pre_hash,
            slot,
            &authority_id,
            profile,
            generation,
            next_commitment.as_ref(),
        );
        let signature = sign_raw_message_with_base(
            master_seed,
            ConsensusRole::Aura,
            profile,
            base_index,
            generation,
            &msg,
            AURA_SEAL_CONTEXT,
            randomness,
        )?;
        Ok(PqAuraSeal {
            authority_id,
            profile,
            generation,
            revealed_public_key,
            next_commitment,
            signature,
        })
    }

    /// Create a complete [`PqAuraSeal`] for a block pre-hash and slot.
    pub fn sign_aura_seal(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        pre_hash: &[u8; 32],
        slot: u64,
        include_fixed_public_key: bool,
        randomness: &[u8; 32],
    ) -> Result<PqAuraSeal, &'static str> {
        let (base_index, descriptor, _) =
            resolve_off_curve_identity(master_seed, ConsensusRole::Aura, profile)?;
        sign_aura_seal_with_base(
            master_seed,
            profile,
            base_index,
            descriptor.authority_id(),
            generation,
            pre_hash,
            slot,
            include_fixed_public_key,
            randomness,
        )
    }

    /// Sign a unified GRANDPA vote using a cached `base_index`.
    ///
    /// Pass `include_fixed_public_key = true` for unregistered stateless fixed quantum authorities
    /// and `false` for registered records.
    #[allow(clippy::too_many_arguments)]
    pub fn sign_grandpa_vote_with_base<Hash: Encode, Number: Encode>(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        base_index: u64,
        authority_id: AuthorityIdHash,
        generation: u64,
        vote: PqGrandpaVote<Hash, Number>,
        round: RoundNumber,
        set_id: SetId,
        include_fixed_public_key: bool,
        randomness: &[u8; 32],
    ) -> Result<SignedPqGrandpaVote<Hash, Number>, &'static str> {
        if profile.is_fixed_quantum() && generation != 0 {
            return Err("Fixed quantum GRANDPA profile must use generation 0");
        }
        let revealed_public_key = if profile.is_fixed_quantum() && include_fixed_public_key {
            Some(derive_public_key_with_base(
                master_seed,
                ConsensusRole::Grandpa,
                profile,
                base_index,
                0,
            )?)
        } else {
            None
        };
        let msg = grandpa_vote_message(&vote, round, set_id, &authority_id, profile, generation);
        let signature = sign_raw_message_with_base(
            master_seed,
            ConsensusRole::Grandpa,
            profile,
            base_index,
            generation,
            &msg,
            GRANDPA_VOTE_CONTEXT,
            randomness,
        )?;
        Ok(SignedPqGrandpaVote {
            vote,
            authority_id,
            profile,
            generation,
            revealed_public_key,
            signature,
        })
    }

    /// Sign a unified GRANDPA vote for `(round, set_id)`.
    #[allow(clippy::too_many_arguments)]
    pub fn sign_grandpa_vote<Hash: Encode, Number: Encode>(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        vote: PqGrandpaVote<Hash, Number>,
        round: RoundNumber,
        set_id: SetId,
        include_fixed_public_key: bool,
        randomness: &[u8; 32],
    ) -> Result<SignedPqGrandpaVote<Hash, Number>, &'static str> {
        let (base_index, descriptor, _) =
            resolve_off_curve_identity(master_seed, ConsensusRole::Grandpa, profile)?;
        sign_grandpa_vote_with_base(
            master_seed,
            profile,
            base_index,
            descriptor.authority_id(),
            generation,
            vote,
            round,
            set_id,
            include_fixed_public_key,
            randomness,
        )
    }

    /// Sign a mixed-set GRANDPA vote using a legacy classical `Ed25519` keypair.
    pub fn sign_classical_ed25519_grandpa_vote<Hash: Encode, Number: Encode>(
        pair: &sp_core::ed25519::Pair,
        vote: PqGrandpaVote<Hash, Number>,
        round: RoundNumber,
        set_id: SetId,
    ) -> Result<SignedPqGrandpaVote<Hash, Number>, &'static str> {
        let authority_id = pair.public().0;
        let msg = grandpa_vote_message(
            &vote,
            round,
            set_id,
            &authority_id,
            ConsensusKeyProfile::ClassicalEd25519,
            0,
        );
        let digest = classical_domain_digest(GRANDPA_VOTE_CONTEXT, &msg);
        let sig_bytes = pair.sign(&digest).0.to_vec();
        let signature = ConsensusSignature::try_from(sig_bytes)
            .map_err(|_| "Ed25519 signature exceeds protocol bound")?;
        Ok(SignedPqGrandpaVote {
            vote,
            authority_id,
            profile: ConsensusKeyProfile::ClassicalEd25519,
            generation: 0,
            revealed_public_key: None,
            signature,
        })
    }

    /// Create a [`ProofOfPossession`] using a cached `base_index`.
    pub fn sign_pop_with_base(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        base_index: u64,
        authority_id: AuthorityIdHash,
        generation: u64,
        randomness: &[u8; 32],
    ) -> Result<ProofOfPossession, &'static str> {
        if profile.is_fixed_quantum() && generation != 0 {
            return Err("Fixed profile PoP must use generation 0");
        }
        let public_key =
            derive_public_key_with_base(master_seed, role, profile, base_index, generation)?;
        let next_commitment = if profile.is_rotating() {
            let next_gen = generation
                .checked_add(1)
                .ok_or("Consensus key generation overflow")?;
            let pk_next =
                derive_public_key_with_base(master_seed, role, profile, base_index, next_gen)?;
            Some(key_commitment(role, profile, pk_next.as_slice())?)
        } else {
            None
        };
        let msg = pop_message(
            &authority_id,
            role,
            profile,
            generation,
            public_key.as_slice(),
            next_commitment.as_ref(),
        );
        let signature = sign_raw_message_with_base(
            master_seed,
            role,
            profile,
            base_index,
            generation,
            &msg,
            POP_CONTEXT,
            randomness,
        )?;
        Ok(ProofOfPossession {
            authority_id,
            role,
            profile,
            generation,
            public_key,
            next_commitment,
            signature,
        })
    }

    /// Create a [`ProofOfPossession`] for registering or advancing a validator key.
    pub fn sign_pop(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        generation: u64,
        randomness: &[u8; 32],
    ) -> Result<ProofOfPossession, &'static str> {
        let (base_index, descriptor, _) = resolve_off_curve_identity(master_seed, role, profile)?;
        sign_pop_with_base(
            master_seed,
            role,
            profile,
            base_index,
            descriptor.authority_id(),
            generation,
            randomness,
        )
    }

    /// Derive a deterministic 32-byte master seed from a dev SURI (e.g. `//Alice`).
    pub fn dev_master_seed(suri: &str) -> Zeroizing<[u8; 32]> {
        let mut buf = b"bittensor/consensus/v1/dev-seed/".to_vec();
        buf.extend_from_slice(suri.as_bytes());
        Zeroizing::new(sp_core::hashing::blake2_256(&buf))
    }
}

mod serde_bytes_64 {
    use super::COMMITMENT_LEN;
    use serde::{Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bytes: &[u8; COMMITMENT_LEN], s: S) -> Result<S::Ok, S::Error> {
        let mut hex_str = alloc::string::String::with_capacity(
            COMMITMENT_LEN.saturating_mul(2).saturating_add(2),
        );
        hex_str.push_str("0x");
        for b in bytes {
            use core::fmt::Write;
            let _ = write!(&mut hex_str, "{b:02x}");
        }
        s.serialize_str(&hex_str)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; COMMITMENT_LEN], D::Error> {
        let s = <alloc::string::String as serde::Deserialize>::deserialize(d)?;
        let stripped = s.strip_prefix("0x").unwrap_or(&s);
        if stripped.len() != COMMITMENT_LEN.saturating_mul(2) {
            return Err(D::Error::custom("expected 64-byte hex commitment"));
        }
        let mut out = [0u8; COMMITMENT_LEN];
        for (i, slot) in out.iter_mut().enumerate() {
            let start = i.saturating_mul(2);
            let end = start.saturating_add(2);
            let byte_str = stripped
                .get(start..end)
                .ok_or_else(|| D::Error::custom("invalid hex slice"))?;
            *slot = u8::from_str_radix(byte_str, 16)
                .map_err(|_| D::Error::custom("invalid hex byte"))?;
        }
        Ok(out)
    }
}

mod serde_opt_bytes_64 {
    use super::{COMMITMENT_LEN, serde_bytes_64};
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        opt: &Option<[u8; COMMITMENT_LEN]>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match opt {
            Some(bytes) => serde_bytes_64::serialize(bytes, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<[u8; COMMITMENT_LEN]>, D::Error> {
        #[derive(serde::Deserialize)]
        struct Helper(#[serde(with = "serde_bytes_64")] [u8; COMMITMENT_LEN]);
        let opt = <Option<Helper> as serde::Deserialize>::deserialize(d)?;
        Ok(opt.map(|h| h.0))
    }
}

mod serde_bounded_bytes {
    use alloc::{string::String, vec::Vec};
    use serde::{Deserializer, Serializer, de::Error};
    use sp_runtime::{BoundedVec, traits::Get};

    pub fn serialize<S: Serializer, Bound: Get<u32>>(
        bytes: &BoundedVec<u8, Bound>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let mut hex_str = String::with_capacity(bytes.len().saturating_mul(2).saturating_add(2));
        hex_str.push_str("0x");
        for b in bytes.iter() {
            use core::fmt::Write;
            let _ = write!(&mut hex_str, "{b:02x}");
        }
        s.serialize_str(&hex_str)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, Bound: Get<u32>>(
        d: D,
    ) -> Result<BoundedVec<u8, Bound>, D::Error> {
        let s = <String as serde::Deserialize>::deserialize(d)?;
        let stripped = s.strip_prefix("0x").unwrap_or(&s);
        if stripped.len().checked_rem(2) != Some(0) {
            return Err(D::Error::custom("odd-length hex string"));
        }
        let byte_len = stripped.len().checked_div(2).unwrap_or(0);
        if byte_len > Bound::get() as usize {
            return Err(D::Error::custom("hex bytes exceed BoundedVec limit"));
        }
        let mut raw = Vec::with_capacity(byte_len);
        for i in 0..byte_len {
            let start = i.saturating_mul(2);
            let end = start.saturating_add(2);
            let chunk = stripped
                .get(start..end)
                .ok_or_else(|| D::Error::custom("invalid hex slice"))?;
            let byte =
                u8::from_str_radix(chunk, 16).map_err(|_| D::Error::custom("invalid hex byte"))?;
            raw.push(byte);
        }
        BoundedVec::try_from(raw).map_err(|_| D::Error::custom("bytes exceed BoundedVec limit"))
    }
}

mod serde_opt_bounded_bytes {
    use super::serde_bounded_bytes;
    use serde::{Deserializer, Serializer};
    use sp_runtime::{BoundedVec, traits::Get};

    pub fn serialize<S: Serializer, Bound: Get<u32>>(
        opt: &Option<BoundedVec<u8, Bound>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match opt {
            Some(bytes) => serde_bounded_bytes::serialize(bytes, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>, Bound: Get<u32>>(
        d: D,
    ) -> Result<Option<BoundedVec<u8, Bound>>, D::Error> {
        struct Helper<Bound: Get<u32>>(BoundedVec<u8, Bound>);
        impl<'de, Bound: Get<u32>> serde::Deserialize<'de> for Helper<Bound> {
            fn deserialize<De: Deserializer<'de>>(deserializer: De) -> Result<Self, De::Error> {
                serde_bounded_bytes::deserialize(deserializer).map(Self)
            }
        }
        let opt = <Option<Helper<Bound>> as serde::Deserialize>::deserialize(d)?;
        Ok(opt.map(|h| h.0))
    }
}

sp_api::decl_runtime_apis! {
    /// Runtime API for unified mixed classical + PQ/rotating Aura block production.
    pub trait PqAuraApi {
        /// Slot duration in milliseconds.
        fn slot_duration() -> SlotDuration;

        /// Ordered active Aura authority entries derived directly from `Aura::Authorities`.
        fn aura_authorities() -> Vec<AuraAuthorityEntry>;

        /// Resolved state for a specific 32-byte Aura authority ID.
        fn aura_authority(authority_id: AuthorityIdHash) -> Option<AuraAuthorityEntry>;

        /// True iff `authority_id` requires PQ/rotating sealing (registered or off-curve).
        fn is_pq_or_rotating_aura_authority(authority_id: AuthorityIdHash) -> bool;
    }

    /// Runtime API for unified mixed classical + PQ/rotating GRANDPA finality.
    pub trait PqGrandpaApi {
        /// True once any non-classical (stateless fixed PQ or registered rotating) authority
        /// has been enacted in `Grandpa::Authorities`.
        fn is_unified_grandpa_active() -> bool;

        /// Current monotonic GRANDPA authority set ID (reads directly from `Grandpa::CurrentSetId`).
        fn grandpa_set_id() -> SetId;

        /// Canonical 32-byte Merkle root over the active unified GRANDPA authority set.
        fn grandpa_pk_merkle_root() -> [u8; 32];

        /// Active GRANDPA authority entries paired with voting weights (derived from `Grandpa::Authorities`).
        fn grandpa_authorities() -> Vec<(GrandpaAuthorityEntry, AuthorityWeight)>;

        /// Submit an unsigned unified GRANDPA equivocation report.
        fn submit_pq_grandpa_equivocation(
            proof: PqGrandpaEquivocationProof<
                <Block as sp_runtime::traits::Block>::Hash,
                sp_runtime::traits::NumberFor<Block>,
            >,
        ) -> Option<()>;
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    use sp_core::Pair as _;

    #[test]
    fn all_eight_profiles_are_strictly_off_curve_and_verify_aura_seals() {
        let master = signing::dev_master_seed("//Alice");
        let pre_hash = [0xABu8; 32];
        let randomness = [0x42u8; 32];

        for profile in PQ_AND_ROTATING_PROFILES {
            let reg = signing::derive_aura_registration(&master, profile).unwrap();
            let ConsensusKeyRegistration::Aura {
                descriptor,
                public_key,
            } = reg
            else {
                unreachable!();
            };
            let auth_id = descriptor.authority_id();
            assert!(descriptor.is_valid());
            assert!(rejects_legacy_public_keys(&auth_id));

            if profile.is_fixed_quantum() {
                // Stateless fixed PQ seal verifies with zero on-chain registration!
                assert!(descriptor.is_valid_stateless());
                let stateless_entry = AuraAuthorityEntry::StatelessFixedPq {
                    authority_id: auth_id,
                };
                let stateless_seal =
                    signing::sign_aura_seal(&master, profile, 0, &pre_hash, 100, true, &randomness)
                        .unwrap();
                assert!(stateless_seal.revealed_public_key.is_some());
                assert!(verify_aura_seal_entry(
                    &stateless_entry,
                    &pre_hash,
                    100,
                    &stateless_seal
                ));
                // Classical entry always rejects PQAU seals.
                assert!(!verify_aura_seal_entry(
                    &AuraAuthorityEntry::ClassicalSr25519 {
                        authority_id: auth_id,
                    },
                    &pre_hash,
                    100,
                    &stateless_seal
                ));
            }

            let mut record = AuthorityRecord {
                authority_id: auth_id,
                descriptor,
                generation: 0,
                current_commitment: descriptor.initial_commitment,
                active_public_key: public_key,
                next_commitment: None,
            };

            let seal0 =
                signing::sign_aura_seal(&master, profile, 0, &pre_hash, 100, false, &randomness)
                    .unwrap();
            assert!(verify_aura_seal(&record, &pre_hash, 100, &seal0));
            assert!(!verify_aura_seal(&record, &pre_hash, 101, &seal0));

            let mut bad_hash = pre_hash;
            bad_hash[0] ^= 0x01;
            assert!(!verify_aura_seal(&record, &bad_hash, 100, &seal0));

            if profile.is_rotating() {
                assert!(seal0.revealed_public_key.is_some());
                assert!(record.active_public_key.is_none());
                record.generation = 1;
                record.current_commitment = seal0.next_commitment.unwrap();
                assert!(!verify_aura_seal(&record, &pre_hash, 100, &seal0));
                let seal1 = signing::sign_aura_seal(
                    &master,
                    profile,
                    1,
                    &pre_hash,
                    101,
                    false,
                    &randomness,
                )
                .unwrap();
                assert!(verify_aura_seal(&record, &pre_hash, 101, &seal1));
            } else {
                assert!(seal0.revealed_public_key.is_none());
                assert!(seal0.next_commitment.is_none());
            }
        }
    }

    #[test]
    fn mixed_grandpa_votes_and_equivocations_verify_classical_stateless_and_rotating() {
        let master = signing::dev_master_seed("//Bob");
        let randomness = [0x11u8; 32];
        let vote_a = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Precommit,
            target_hash: [0x10u8; 32],
            target_number: 500u32,
        };
        let vote_b = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Precommit,
            target_hash: [0x20u8; 32],
            target_number: 500u32,
        };

        // 1. Classical Ed25519 vote + equivocation in mixed GRANDPA round.
        let ed_pair = sp_core::ed25519::Pair::from_seed(&[77u8; 32]);
        let ed_entry = GrandpaAuthorityEntry::ClassicalEd25519 {
            authority_id: ed_pair.public().0,
        };
        assert!(!rejects_legacy_public_keys(&ed_pair.public().0));
        let ed_a = signing::sign_classical_ed25519_grandpa_vote(&ed_pair, vote_a, 7, 3).unwrap();
        let ed_b = signing::sign_classical_ed25519_grandpa_vote(&ed_pair, vote_b, 7, 3).unwrap();
        assert!(verify_grandpa_vote_entry(&ed_entry, 7, 3, &ed_a));
        assert!(!verify_grandpa_vote_entry(&ed_entry, 8, 3, &ed_a));
        let ed_eq = PqGrandpaEquivocationProof {
            set_id: 3,
            round: 7,
            authority_id: ed_pair.public().0,
            profile: ConsensusKeyProfile::ClassicalEd25519,
            generation: 0,
            revealed_public_key: None,
            first_vote: vote_a,
            first_signature: ed_a.signature.clone(),
            second_vote: vote_b,
            second_signature: ed_b.signature.clone(),
        };
        assert!(verify_grandpa_equivocation_entry(&ed_entry, &ed_eq));

        // 2. All 8 PQ/rotating profiles (registered AND stateless fixed PQ).
        for profile in PQ_AND_ROTATING_PROFILES {
            let reg = signing::derive_grandpa_registration(&master, profile).unwrap();
            let ConsensusKeyRegistration::Grandpa {
                descriptor,
                active_public_key,
                next_commitment,
            } = reg
            else {
                unreachable!();
            };
            let auth_id = descriptor.authority_id();
            assert!(rejects_legacy_public_keys(&auth_id));

            if profile.is_fixed_quantum() {
                let stateless_entry = GrandpaAuthorityEntry::StatelessFixedPq {
                    authority_id: auth_id,
                };
                let sa = signing::sign_grandpa_vote(
                    &master,
                    profile,
                    0,
                    vote_a,
                    7,
                    3,
                    true,
                    &randomness,
                )
                .unwrap();
                let sb = signing::sign_grandpa_vote(
                    &master,
                    profile,
                    0,
                    vote_b,
                    7,
                    3,
                    true,
                    &randomness,
                )
                .unwrap();
                assert!(sa.revealed_public_key.is_some());
                assert!(verify_grandpa_vote_entry(&stateless_entry, 7, 3, &sa));
                let eq = PqGrandpaEquivocationProof {
                    set_id: 3,
                    round: 7,
                    authority_id: auth_id,
                    profile,
                    generation: 0,
                    revealed_public_key: sa.revealed_public_key.clone(),
                    first_vote: vote_a,
                    first_signature: sa.signature.clone(),
                    second_vote: vote_b,
                    second_signature: sb.signature.clone(),
                };
                assert!(verify_grandpa_equivocation_entry(&stateless_entry, &eq));
            }

            let record = AuthorityRecord {
                authority_id: auth_id,
                descriptor,
                generation: 0,
                current_commitment: descriptor.initial_commitment,
                active_public_key: Some(active_public_key),
                next_commitment,
            };
            let reg_entry = GrandpaAuthorityEntry::Registered(record);
            let ra =
                signing::sign_grandpa_vote(&master, profile, 0, vote_a, 7, 3, false, &randomness)
                    .unwrap();
            let rb =
                signing::sign_grandpa_vote(&master, profile, 0, vote_b, 7, 3, false, &randomness)
                    .unwrap();
            assert!(ra.revealed_public_key.is_none());
            assert!(verify_grandpa_vote_entry(&reg_entry, 7, 3, &ra));
            let eq = PqGrandpaEquivocationProof {
                set_id: 3,
                round: 7,
                authority_id: auth_id,
                profile,
                generation: 0,
                revealed_public_key: None,
                first_vote: vote_a,
                first_signature: ra.signature.clone(),
                second_vote: vote_b,
                second_signature: rb.signature.clone(),
            };
            assert!(verify_grandpa_equivocation_entry(&reg_entry, &eq));
        }
    }

    #[test]
    fn roles_profiles_and_merkle_roots_are_domain_separated() {
        let master = signing::dev_master_seed("//Charlie");
        let aura_desc = signing::derive_descriptor(
            &master,
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap();
        let grandpa_desc = signing::derive_descriptor(
            &master,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap();
        assert_ne!(aura_desc.authority_id(), grandpa_desc.authority_id());
        assert!(rejects_legacy_public_keys(&aura_desc.authority_id()));
        assert!(rejects_legacy_public_keys(&grandpa_desc.authority_id()));

        for profile in PQ_AND_ROTATING_PROFILES {
            let pop = signing::sign_pop(&master, ConsensusRole::Grandpa, profile, 0, &[0x77; 32])
                .unwrap();
            assert!(verify_pop(&pop));
        }

        let r1 = authority_set_entry_root(&[(
            GrandpaAuthorityEntry::StatelessFixedPq {
                authority_id: grandpa_desc.authority_id(),
            },
            1,
        )]);
        let r2 = authority_set_entry_root(&[(
            GrandpaAuthorityEntry::ClassicalEd25519 {
                authority_id: grandpa_desc.authority_id(),
            },
            1,
        )]);
        assert_ne!(r1, [0u8; 32]);
        assert_ne!(r1, r2);
    }
}
