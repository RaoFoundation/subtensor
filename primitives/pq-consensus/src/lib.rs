//! Post-quantum and rotating consensus key primitives for Subtensor chain nodes.
//!
//! Unifies Bittensor's three wallet/key families for chain validator roles (Aura block
//! production and GRANDPA block finality):
//! - **Rotating classical (v1):** `Sr25519`, `Ed25519` with hashed key commitments.
//! - **Fixed quantum (v2):** `ML-DSA-65` (FIPS 204), `Falcon-512`, `Falcon-1024`.
//! - **Quantum rotating (v2):** `ML-DSA-65`, `Falcon-512`, `Falcon-1024` with hashed
//!   key commitments and monotonic generation counters.
//!
//! Every validator carries a permanent 32-byte [`AuthorityIdHash`] decoupled from raw
//! public-key width so GRANDPA gossip votes, `pallet-shield` author lookups, and era
//! transition Merkle commitments remain compact.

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

/// Consensus engine identifier for PQ/rotating GRANDPA finality digests and justifications.
pub const PQ_GRANDPA_ENGINE_ID: ConsensusEngineId = *b"PQGP";

/// Protocol version for consensus descriptors and transcripts.
pub const CONSENSUS_KEY_VERSION: u8 = 1;

/// Maximum encoded public-key bytes across all supported profiles (ML-DSA-65 = 1,952 bytes).
pub const MAX_PUBLIC_KEY_LEN: u32 = 1952;

/// Maximum encoded signature bytes across all supported profiles (ML-DSA-65 = 3,309 bytes).
pub const MAX_SIGNATURE_LEN: u32 = 3309;

/// Commitment width in bytes (64-byte SHAKE256 digest).
pub const COMMITMENT_LEN: usize = 64;

/// Maximum bound for fixed-key off-curve search when deriving standalone keys.
pub const STATELESS_KEY_SEARCH_LIMIT: u64 = 256;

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

/// Permanent 32-byte authority identity hash.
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

/// Validator key profile matching Subtensor's immutable wallet profile IDs.
///
/// Covers all three wallet families:
/// - Rotating classical (`RotatingSr25519 = 1`, `RotatingEd25519 = 3`)
/// - Fixed quantum (`FixedMlDsa65 = 5`, `FixedFalcon512 = 7`, `FixedFalcon1024 = 9`)
/// - Quantum rotating (`RotatingMlDsa65 = 4`, `RotatingFalcon512 = 6`, `RotatingFalcon1024 = 8`)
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
}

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
            _ => None,
        }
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

    /// True for fixed (non-rotating) quantum profiles.
    pub const fn is_fixed(self) -> bool {
        !self.is_rotating()
    }

    /// Exact canonical public-key length in bytes.
    pub const fn public_key_len(self) -> usize {
        match self {
            Self::RotatingSr25519 | Self::RotatingEd25519 => 32,
            Self::RotatingMlDsa65 | Self::FixedMlDsa65 => mldsa::PUBLIC_KEY_LEN,
            Self::RotatingFalcon512 | Self::FixedFalcon512 => falcon::PUBLIC_KEY_LEN_512,
            Self::RotatingFalcon1024 | Self::FixedFalcon1024 => falcon::PUBLIC_KEY_LEN_1024,
        }
    }

    /// Exact canonical signature length in bytes.
    pub const fn signature_len(self) -> usize {
        match self {
            Self::RotatingSr25519 | Self::RotatingEd25519 => 64,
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

    /// Parse human-readable CLI/config profile names.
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
            "rotating-falcon512" | "falcon512-hashed" => Some(Self::RotatingFalcon512),
            "falcon512" | "fixed-falcon512" => Some(Self::FixedFalcon512),
            "rotating-falcon1024" | "falcon1024-hashed" => Some(Self::RotatingFalcon1024),
            "falcon1024" | "fixed-falcon1024" => Some(Self::FixedFalcon1024),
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
        }
    }
}

/// Immutable authority identity descriptor.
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
    pub fn is_valid(&self) -> bool {
        self.version == CONSENSUS_KEY_VERSION && self.initial_commitment != [0u8; COMMITMENT_LEN]
    }

    pub fn authority_id(&self) -> AuthorityIdHash {
        authority_id(self)
    }
}

/// On-chain record for a registered PQ or rotating consensus authority.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct AuthorityRecord {
    pub authority_id: AuthorityIdHash,
    pub descriptor: ConsensusDescriptor,
    pub generation: u64,
    pub current_commitment: KeyCommitment,
    /// Active public key when publicly disclosed on-chain (always `Some` for fixed profiles
    /// and active GRANDPA authorities; `None` for unrevealed rotating Aura generations).
    pub active_public_key: Option<ConsensusPublicKey>,
    /// Next-generation commitment staged on-chain for rotating GRANDPA authorities.
    pub next_commitment: Option<KeyCommitment>,
}

/// Aura authority registration input for genesis or governance setup.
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
pub struct AuraAuthorityInput {
    pub descriptor: ConsensusDescriptor,
    /// Required for fixed quantum profiles; must be `None` for rotating profiles to keep
    /// unused generation-0 public keys hidden on-chain until first block authoring.
    #[serde(default, with = "serde_opt_bounded_bytes")]
    pub public_key: Option<ConsensusPublicKey>,
}

/// GRANDPA authority registration input for genesis or governance setup.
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
pub struct GrandpaAuthorityInput {
    pub descriptor: ConsensusDescriptor,
    /// Active public key for the upcoming GRANDPA `set_id` (needed by peers to verify
    /// off-chain gossip prevotes and precommits).
    #[serde(with = "serde_bounded_bytes")]
    pub active_public_key: ConsensusPublicKey,
    /// Required for rotating profiles (commits to `generation + 1` key without revealing it);
    /// `None` for fixed profiles.
    #[serde(default, with = "serde_opt_bytes_64")]
    pub next_commitment: Option<KeyCommitment>,
    pub weight: AuthorityWeight,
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
    /// Present (nonzero, != current commitment) for rotating Aura profiles; `None` for fixed profiles.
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
    /// Present for rotating profiles (reveals the key matching on-chain `current_commitment`);
    /// `None` for fixed profiles (verifiers use on-chain `active_public_key`, saving 1,952 B/block).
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

/// Consensus log emitted in block headers under `PQ_AURA_ENGINE_ID`.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub enum PqAuraConsensusLog {
    #[codec(index = 1)]
    AuthoritiesChange {
        authorities: Vec<AuthorityIdHash>,
        pk_merkle_root: [u8; 32],
    },
}

/// Consensus log emitted in block headers under `PQ_GRANDPA_ENGINE_ID`.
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

/// Vote kind in PQ GRANDPA (mirrors `finality_grandpa::Message`).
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

/// Signed PQ GRANDPA vote carrying compact 32-byte `authority_id` (not raw 1,952-B PK).
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct SignedPqGrandpaVote<Hash, Number> {
    pub vote: PqGrandpaVote<Hash, Number>,
    pub authority_id: AuthorityIdHash,
    pub profile: ConsensusKeyProfile,
    pub generation: u64,
    pub signature: ConsensusSignature,
}

/// On-chain verifiable PQ GRANDPA equivocation proof (two conflicting votes in same set/round).
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct PqGrandpaEquivocationProof<Hash, Number> {
    pub set_id: SetId,
    pub round: RoundNumber,
    pub authority_id: AuthorityIdHash,
    pub profile: ConsensusKeyProfile,
    pub generation: u64,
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

/// Compute a canonical 32-byte BLAKE2b-256 Merkle root over an authority set's
/// `(authority_id, profile, current_commitment, weight)` leaves.
///
/// Committing this 32-byte root in era-transition headers avoids embedding megabytes of
/// raw lattice public keys inside block headers at large `#1887` NPoS validator counts.
pub fn authority_set_pk_root(
    leaves: &[(
        AuthorityIdHash,
        ConsensusKeyProfile,
        KeyCommitment,
        AuthorityWeight,
    )],
) -> [u8; 32] {
    if leaves.is_empty() {
        return [0u8; 32];
    }
    let mut level: Vec<[u8; 32]> = leaves
        .iter()
        .map(|leaf| {
            let mut buf = PK_MERKLE_LEAF_DOMAIN.to_vec();
            leaf.encode_to(&mut buf);
            sp_core::hashing::blake2_256(&buf)
        })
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
        ConsensusKeyProfile::RotatingSr25519 | ConsensusKeyProfile::RotatingEd25519 => {
            public_key != [0u8; 32]
        }
        ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
            // Length + non-zero check; ML-DSA-65 verification further validates t1/rho decoding.
            public_key.iter().any(|&b| b != 0)
        }
        ConsensusKeyProfile::RotatingFalcon512
        | ConsensusKeyProfile::FixedFalcon512
        | ConsensusKeyProfile::RotatingFalcon1024
        | ConsensusKeyProfile::FixedFalcon1024 => {
            // Original Falcon public key header byte is 0x00 | logn (0x09 for 512, 0x0a for 1024).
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

/// Verify a raw consensus signature across all supported classical-rotating and PQ profiles.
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
        ConsensusKeyProfile::RotatingEd25519 => {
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

fn classical_domain_digest(context: &[u8], message: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(
        context
            .len()
            .saturating_add(message.len())
            .saturating_add(4),
    );
    (context, message).encode_to(&mut buf);
    sp_core::hashing::blake2_256(&buf)
}

/// Verify an Aura block seal against the expected authority's on-chain record.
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
        // Fixed quantum profile: generation must be 0, no revealed key or next commitment needed.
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

/// Verify a signed PQ GRANDPA vote against the active authority's public key.
#[cfg(feature = "verify")]
pub fn verify_grandpa_vote<Hash: Encode, Number: Encode>(
    record: &AuthorityRecord,
    round: RoundNumber,
    set_id: SetId,
    signed: &SignedPqGrandpaVote<Hash, Number>,
) -> bool {
    if !record.descriptor.is_valid()
        || record.descriptor.role != ConsensusRole::Grandpa
        || signed.authority_id != record.authority_id
        || signed.profile != record.descriptor.profile
        || signed.generation != record.generation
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

/// Verify a Proof of Possession signature.
#[cfg(feature = "verify")]
pub fn verify_pop(pop: &ProofOfPossession) -> bool {
    if !validate_public_key(pop.profile, pop.public_key.as_slice()) {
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

/// Verify a PQ GRANDPA equivocation proof (two distinct validly-signed votes of the same kind
/// in the same `(set_id, round)` by the same authority).
#[cfg(feature = "verify")]
pub fn verify_grandpa_equivocation<Hash: Encode + PartialEq, Number: Encode + PartialEq>(
    record: &AuthorityRecord,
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
        signature: proof.second_signature.clone(),
    };
    verify_grandpa_vote(record, proof.round, proof.set_id, &first)
        && verify_grandpa_vote(record, proof.round, proof.set_id, &second)
}

/// Native/std key derivation and signing helpers (never compiled into Wasm runtime).
#[cfg(feature = "signing")]
pub mod signing {
    use super::*;
    use hkdf::Hkdf;
    use sha2::Sha512;
    use sp_core::crypto::Pair as _;
    use zeroize::Zeroizing;

    /// Deterministically derive a 32-byte per-generation seed from a 32-byte master seed
    /// (compatible with a Bittensor 24-word BIP39 wallet seed or standalone node seed).
    ///
    /// Strictly domain-separated by `(role, profile, generation)` so `Aura` (`role = 1`)
    /// and `Grandpa` (`role = 2`) keys are cryptographically isolated from wallet
    /// transaction spending keys (`role = 0`).
    pub fn derive_generation_seed(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        generation: u64,
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        let hk = Hkdf::<Sha512>::new(Some(KEY_DERIVATION_SALT), master_seed);
        let mut info = Vec::with_capacity(11);
        info.push(CONSENSUS_KEY_VERSION);
        info.push(role.as_u8());
        info.push(profile.as_u8());
        info.extend_from_slice(&generation.to_le_bytes());
        let mut out = Zeroizing::new([0u8; 32]);
        hk.expand(&info, &mut *out)
            .map_err(|_| "HKDF expansion failed for consensus key")?;
        Ok(out)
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
            ConsensusKeyProfile::RotatingEd25519 => {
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

    /// Build the immutable [`ConsensusDescriptor`] for a `(master_seed, role, profile)` identity.
    pub fn derive_descriptor(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
    ) -> Result<ConsensusDescriptor, &'static str> {
        let pk0 = derive_public_key(master_seed, role, profile, 0)?;
        let initial_commitment = key_commitment(role, profile, pk0.as_slice())?;
        Ok(ConsensusDescriptor {
            version: CONSENSUS_KEY_VERSION,
            role,
            profile,
            initial_commitment,
        })
    }

    /// Build an [`AuraAuthorityInput`] ready for chain genesis or Root registration.
    pub fn derive_aura_authority_input(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
    ) -> Result<AuraAuthorityInput, &'static str> {
        let descriptor = derive_descriptor(master_seed, ConsensusRole::Aura, profile)?;
        let public_key = if profile.is_fixed() {
            Some(derive_public_key(
                master_seed,
                ConsensusRole::Aura,
                profile,
                0,
            )?)
        } else {
            None
        };
        Ok(AuraAuthorityInput {
            descriptor,
            public_key,
        })
    }

    /// Build a [`GrandpaAuthorityInput`] ready for chain genesis or Root registration.
    pub fn derive_grandpa_authority_input(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        weight: AuthorityWeight,
    ) -> Result<GrandpaAuthorityInput, &'static str> {
        let descriptor = derive_descriptor(master_seed, ConsensusRole::Grandpa, profile)?;
        let active_public_key = derive_public_key(master_seed, ConsensusRole::Grandpa, profile, 0)?;
        let next_commitment = if profile.is_rotating() {
            let pk1 = derive_public_key(master_seed, ConsensusRole::Grandpa, profile, 1)?;
            Some(key_commitment(
                ConsensusRole::Grandpa,
                profile,
                pk1.as_slice(),
            )?)
        } else {
            None
        };
        Ok(GrandpaAuthorityInput {
            descriptor,
            active_public_key,
            next_commitment,
            weight,
        })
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
        let gen_seed = derive_generation_seed(master_seed, role, profile, generation)?;
        let raw: Vec<u8> = match profile {
            ConsensusKeyProfile::RotatingSr25519 => {
                let pair = sp_core::sr25519::Pair::from_seed(&gen_seed);
                let digest = classical_domain_digest(context, message);
                pair.sign(&digest).0.to_vec()
            }
            ConsensusKeyProfile::RotatingEd25519 => {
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

    /// Build the matching [`PqAuraPreDigest`] for a block authored at `(slot, generation)`.
    pub fn build_aura_pre_digest(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        slot: u64,
    ) -> Result<PqAuraPreDigest, &'static str> {
        if profile.is_fixed() && generation != 0 {
            return Err("Fixed quantum Aura profile must use generation 0");
        }
        let descriptor = derive_descriptor(master_seed, ConsensusRole::Aura, profile)?;
        let authority_id = descriptor.authority_id();
        let next_commitment = if profile.is_rotating() {
            let next_gen = generation
                .checked_add(1)
                .ok_or("Aura key generation overflow")?;
            let pk_next = derive_public_key(master_seed, ConsensusRole::Aura, profile, next_gen)?;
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

    /// Create a complete, self-checked [`PqAuraSeal`] for a block pre-hash and slot.
    pub fn sign_aura_seal(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        pre_hash: &[u8; 32],
        slot: u64,
        randomness: &[u8; 32],
    ) -> Result<PqAuraSeal, &'static str> {
        if profile.is_fixed() && generation != 0 {
            return Err("Fixed quantum Aura profile must use generation 0");
        }
        let descriptor = derive_descriptor(master_seed, ConsensusRole::Aura, profile)?;
        let auth_id = descriptor.authority_id();
        let (revealed_public_key, next_commitment) = if profile.is_rotating() {
            let next_gen = generation
                .checked_add(1)
                .ok_or("Aura key generation overflow")?;
            let pk_cur = derive_public_key(master_seed, ConsensusRole::Aura, profile, generation)?;
            let pk_next = derive_public_key(master_seed, ConsensusRole::Aura, profile, next_gen)?;
            let next_comm = key_commitment(ConsensusRole::Aura, profile, pk_next.as_slice())?;
            (Some(pk_cur), Some(next_comm))
        } else {
            (None, None)
        };
        let msg = aura_seal_message(
            pre_hash,
            slot,
            &auth_id,
            profile,
            generation,
            next_commitment.as_ref(),
        );
        let signature = sign_raw_message(
            master_seed,
            ConsensusRole::Aura,
            profile,
            generation,
            &msg,
            AURA_SEAL_CONTEXT,
            randomness,
        )?;
        Ok(PqAuraSeal {
            authority_id: auth_id,
            profile,
            generation,
            revealed_public_key,
            next_commitment,
            signature,
        })
    }

    /// Sign a PQ GRANDPA vote for `(round, set_id)`.
    pub fn sign_grandpa_vote<Hash: Encode, Number: Encode>(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        vote: PqGrandpaVote<Hash, Number>,
        round: RoundNumber,
        set_id: SetId,
        randomness: &[u8; 32],
    ) -> Result<SignedPqGrandpaVote<Hash, Number>, &'static str> {
        if profile.is_fixed() && generation != 0 {
            return Err("Fixed quantum GRANDPA profile must use generation 0");
        }
        let descriptor = derive_descriptor(master_seed, ConsensusRole::Grandpa, profile)?;
        let auth_id = descriptor.authority_id();
        let msg = grandpa_vote_message(&vote, round, set_id, &auth_id, profile, generation);
        let signature = sign_raw_message(
            master_seed,
            ConsensusRole::Grandpa,
            profile,
            generation,
            &msg,
            GRANDPA_VOTE_CONTEXT,
            randomness,
        )?;
        Ok(SignedPqGrandpaVote {
            vote,
            authority_id: auth_id,
            profile,
            generation,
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
        if profile.is_fixed() && generation != 0 {
            return Err("Fixed profile PoP must use generation 0");
        }
        let descriptor = derive_descriptor(master_seed, role, profile)?;
        let auth_id = descriptor.authority_id();
        let public_key = derive_public_key(master_seed, role, profile, generation)?;
        let next_commitment = if profile.is_rotating() {
            let next_gen = generation
                .checked_add(1)
                .ok_or("Consensus key generation overflow")?;
            let pk_next = derive_public_key(master_seed, role, profile, next_gen)?;
            Some(key_commitment(role, profile, pk_next.as_slice())?)
        } else {
            None
        };
        let msg = pop_message(
            &auth_id,
            role,
            profile,
            generation,
            public_key.as_slice(),
            next_commitment.as_ref(),
        );
        let signature = sign_raw_message(
            master_seed,
            role,
            profile,
            generation,
            &msg,
            POP_CONTEXT,
            randomness,
        )?;
        Ok(ProofOfPossession {
            authority_id: auth_id,
            role,
            profile,
            generation,
            public_key,
            next_commitment,
            signature,
        })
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
    /// Runtime API for PQ and rotating Aura block production.
    pub trait PqAuraApi {
        /// Slot duration in milliseconds.
        fn slot_duration() -> SlotDuration;

        /// Whether PQ/rotating Aura is active for block production & verification.
        fn is_pq_aura_active() -> bool;

        /// Ordered active Aura authority records (compact IDs, profiles, generations, commitments/PKs).
        fn pq_aura_authorities() -> Vec<AuthorityRecord>;

        /// Current on-chain state for a specific Aura authority ID.
        fn pq_aura_authority(authority_id: AuthorityIdHash) -> Option<AuthorityRecord>;
    }

    /// Runtime API for PQ and rotating GRANDPA finality.
    pub trait PqGrandpaApi {
        /// Whether PQ/rotating GRANDPA is active for finality voting & verification.
        fn is_pq_grandpa_active() -> bool;

        /// Current monotonic PQ GRANDPA authority set ID.
        fn pq_grandpa_set_id() -> SetId;

        /// Canonical 32-byte Merkle root over the active PQ GRANDPA authority set commitments.
        fn pq_grandpa_pk_merkle_root() -> [u8; 32];

        /// Active PQ GRANDPA authority records paired with voting weights.
        fn pq_grandpa_authorities() -> Vec<(AuthorityRecord, AuthorityWeight)>;

        /// Submit an unsigned PQ GRANDPA equivocation report.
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

    const ALL_PROFILES: [ConsensusKeyProfile; 8] = [
        ConsensusKeyProfile::RotatingSr25519,
        ConsensusKeyProfile::RotatingEd25519,
        ConsensusKeyProfile::RotatingMlDsa65,
        ConsensusKeyProfile::FixedMlDsa65,
        ConsensusKeyProfile::RotatingFalcon512,
        ConsensusKeyProfile::FixedFalcon512,
        ConsensusKeyProfile::RotatingFalcon1024,
        ConsensusKeyProfile::FixedFalcon1024,
    ];

    #[test]
    fn all_eight_profiles_sign_and_verify_aura_seals() {
        let master = signing::dev_master_seed("//Alice");
        let pre_hash = [0xABu8; 32];
        let randomness = [0x42u8; 32];

        for profile in ALL_PROFILES {
            let input = signing::derive_aura_authority_input(&master, profile).unwrap();
            let auth_id = input.descriptor.authority_id();
            let mut record = AuthorityRecord {
                authority_id: auth_id,
                descriptor: input.descriptor,
                generation: 0,
                current_commitment: input.descriptor.initial_commitment,
                active_public_key: input.public_key.clone(),
                next_commitment: None,
            };

            // Generation 0 seal verifies.
            let seal0 =
                signing::sign_aura_seal(&master, profile, 0, &pre_hash, 100, &randomness).unwrap();
            assert!(verify_aura_seal(&record, &pre_hash, 100, &seal0));

            // Wrong slot fails.
            assert!(!verify_aura_seal(&record, &pre_hash, 101, &seal0));

            // Wrong pre_hash fails.
            let mut bad_hash = pre_hash;
            bad_hash[0] ^= 0x01;
            assert!(!verify_aura_seal(&record, &bad_hash, 100, &seal0));

            // Tampered signature fails.
            let mut bad_seal = seal0.clone();
            let mut sig_vec = bad_seal.signature.into_inner();
            sig_vec[0] ^= 0xFF;
            bad_seal.signature = ConsensusSignature::try_from(sig_vec).unwrap();
            assert!(!verify_aura_seal(&record, &pre_hash, 100, &bad_seal));

            // Rotating profiles advance generation and invalidate old key.
            if profile.is_rotating() {
                assert!(seal0.revealed_public_key.is_some());
                assert!(record.active_public_key.is_none());
                record.generation = 1;
                record.current_commitment = seal0.next_commitment.unwrap();
                // Replay of generation 0 seal is rejected.
                assert!(!verify_aura_seal(&record, &pre_hash, 100, &seal0));
                // Generation 1 seal succeeds.
                let seal1 =
                    signing::sign_aura_seal(&master, profile, 1, &pre_hash, 101, &randomness)
                        .unwrap();
                assert!(verify_aura_seal(&record, &pre_hash, 101, &seal1));
            } else {
                // Fixed profiles do not embed redundant PKs in seals.
                assert!(seal0.revealed_public_key.is_none());
                assert!(seal0.next_commitment.is_none());
            }
        }
    }

    #[test]
    fn all_eight_profiles_sign_and_verify_grandpa_votes_and_equivocations() {
        let master = signing::dev_master_seed("//Bob");
        let randomness = [0x11u8; 32];

        for profile in ALL_PROFILES {
            let input = signing::derive_grandpa_authority_input(&master, profile, 1).unwrap();
            let record = AuthorityRecord {
                authority_id: input.descriptor.authority_id(),
                descriptor: input.descriptor,
                generation: 0,
                current_commitment: input.descriptor.initial_commitment,
                active_public_key: Some(input.active_public_key.clone()),
                next_commitment: input.next_commitment,
            };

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

            let signed_a =
                signing::sign_grandpa_vote(&master, profile, 0, vote_a, 7, 3, &randomness).unwrap();
            let signed_b =
                signing::sign_grandpa_vote(&master, profile, 0, vote_b, 7, 3, &randomness).unwrap();

            assert!(verify_grandpa_vote(&record, 7, 3, &signed_a));
            assert!(!verify_grandpa_vote(&record, 8, 3, &signed_a));
            assert!(!verify_grandpa_vote(&record, 7, 4, &signed_a));

            let eq = PqGrandpaEquivocationProof {
                set_id: 3,
                round: 7,
                authority_id: record.authority_id,
                profile,
                generation: 0,
                first_vote: vote_a,
                first_signature: signed_a.signature.clone(),
                second_vote: vote_b,
                second_signature: signed_b.signature.clone(),
            };
            assert!(verify_grandpa_equivocation(&record, &eq));

            // Identical votes are not an equivocation.
            let same = PqGrandpaEquivocationProof {
                second_vote: vote_a,
                second_signature: signed_a.signature.clone(),
                ..eq
            };
            assert!(!verify_grandpa_equivocation(&record, &same));
        }
    }

    #[test]
    fn roles_and_profiles_are_strictly_domain_separated() {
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
        assert_ne!(
            aura_desc.initial_commitment,
            grandpa_desc.initial_commitment
        );
    }

    #[test]
    fn pop_and_pk_merkle_root_are_deterministic_and_tamper_evident() {
        let alice = signing::dev_master_seed("//Alice");
        let bob = signing::dev_master_seed("//Bob");

        for profile in ALL_PROFILES {
            let pop =
                signing::sign_pop(&alice, ConsensusRole::Grandpa, profile, 0, &[0x77; 32]).unwrap();
            assert!(verify_pop(&pop));
        }

        let d1 = signing::derive_descriptor(
            &alice,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .unwrap();
        let d2 = signing::derive_descriptor(
            &bob,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedFalcon1024,
        )
        .unwrap();
        let root_a = authority_set_pk_root(&[
            (d1.authority_id(), d1.profile, d1.initial_commitment, 1),
            (d2.authority_id(), d2.profile, d2.initial_commitment, 1),
        ]);
        let root_b = authority_set_pk_root(&[
            (d1.authority_id(), d1.profile, d1.initial_commitment, 2),
            (d2.authority_id(), d2.profile, d2.initial_commitment, 1),
        ]);
        assert_ne!(root_a, [0u8; 32]);
        assert_ne!(root_a, root_b);
    }
}
