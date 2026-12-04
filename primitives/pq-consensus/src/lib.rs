//! Unified post-quantum, rotating, and classical consensus verification & signing primitives
//! built directly on Bittensor's **existing** 10 wallet key types (`subtensor-hashed`).
//!
//! Zero new key types, zero new descriptors, and zero separate key derivations are introduced:
//! - **Legacy classical:** raw 32-byte `Sr25519` (Aura) and `Ed25519` (GRANDPA) public keys.
//! - **Existing fixed quantum wallets (100% off-curve, stateless, zero registration):**
//!   `ML-DSA-65` (profile 5), `Falcon-512` (profile 7), `Falcon-1024` (profile 9).
//! - **Existing rotating wallets:** `RotatingSr25519` (profile 1), `RotatingEd25519` (profile 3),
//!   `RotatingMlDsa65` (profile 4), `RotatingFalcon512` (profile 6), `RotatingFalcon1024`
//!   (profile 8) — using the exact `subtensor_hashed::RegistrationDescriptor`, commitments,
//!   HKDF derivations, and 32-byte SS58 addresses produced by `btcli` / `bittensor-core`.
//!
//! Only the signed message transcripts are domain-separated (`bittensor/aura-seal/v1`,
//! `bittensor/grandpa-vote/v1`, `bittensor/consensus-pop/v1`) so consensus signatures can never
//! replay as transactions, and Aura / GRANDPA / transactions track independent generation
//! counters.
//!
//! # Security Model & Key Separation
//!
//! Because consensus signing uses the exact same per-generation key stream as wallet transactions
//! (`derive_wallet_seed(master_seed, profile, generation)`):
//! - Validators **MUST** run dedicated, **unfunded** session wallets (separate mnemonics for Aura
//!   and GRANDPA) in `pq-keystore`, and **MUST NEVER** import funded spending or Sudo wallets onto
//!   a validator host.
//! - Operators **MUST** bind a separate offline/cold wallet via
//!   `PqConsensus::set_validator_controller` (`ValidatorControllers`) so Aura block fee tips and
//!   key-rotation authority stay off validator hosts.
//! - For `RotatingSr25519` and `RotatingEd25519`, quantum resistance relies on keeping each
//!   generation public key `pk_k` hidden behind its hash commitment until spent; sealing Aura
//!   blocks or voting in GRANDPA publishes `pk_0 .. pk_k` on-chain, so reusing a spending wallet's
//!   seed for consensus weakens its post-quantum protection.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_consensus_slots::SlotDuration;
use sp_core::ConstU32;
use sp_runtime::{BoundedVec, ConsensusEngineId};
use subtensor_hashed::{Descriptor as HashedV1Descriptor, Scheme as HashedV1Scheme, falcon, mldsa};
pub use subtensor_hashed::{RegistrationDescriptor, Scheme as HashedScheme};

/// Consensus engine identifier for PQ/rotating Aura block production (`PreRuntime` slot + `Seal`).
pub const PQ_AURA_ENGINE_ID: ConsensusEngineId = *b"PQAU";

/// Consensus engine identifier for unified mixed/PQ GRANDPA finality digests and justifications.
pub const PQ_GRANDPA_ENGINE_ID: ConsensusEngineId = *b"PQGP";

/// Protocol version for consensus signing transcripts.
pub const CONSENSUS_TRANSCRIPT_VERSION: u8 = 1;

/// Maximum encoded public-key bytes across all supported profiles (ML-DSA-65 = 1,952 bytes).
pub const MAX_PUBLIC_KEY_LEN: u32 = 1952;

/// Maximum encoded signature bytes across all supported profiles (ML-DSA-65 = 3,309 bytes).
pub const MAX_SIGNATURE_LEN: u32 = 3309;

/// Storage width in bytes for key commitments (64-byte SHAKE256 for v2 PQ; 32-byte BLAKE2b-256
/// zero-padded in trailing 32 bytes for v1 hashed Sr25519/Ed25519).
pub const COMMITMENT_LEN: usize = 64;

/// Exact stateless key search bound matching `bittensor-core`'s `STATELESS_KEY_SEARCH_LIMIT`.
pub const STATELESS_KEY_SEARCH_LIMIT: u64 = 256;

/// Exact wallet key role byte matching `bittensor-core`'s `ROLE_TRANSACTION`.
pub const WALLET_ROLE_TRANSACTION: u8 = 0;

/// Signing transcript domains (disjoint from wallet transaction domains; keys & addresses are
/// identical to existing `subtensor-hashed` / `bittensor-core` wallets).
pub const PK_MERKLE_LEAF_DOMAIN: &[u8] = b"bittensor/grandpa-merkle/v1/leaf";
pub const PK_MERKLE_NODE_DOMAIN: &[u8] = b"bittensor/grandpa-merkle/v1/node";
pub const AURA_SEAL_DOMAIN: &[u8] = b"bittensor/aura-seal/v1/msg";
pub const AURA_SEAL_CONTEXT: &[u8] = b"bittensor/aura-seal/v1";
pub const GRANDPA_VOTE_DOMAIN: &[u8] = b"bittensor/grandpa-vote/v1/msg";
pub const GRANDPA_VOTE_CONTEXT: &[u8] = b"bittensor/grandpa-vote/v1";
pub const POP_DOMAIN: &[u8] = b"bittensor/consensus-pop/v1/msg";
pub const POP_CONTEXT: &[u8] = b"bittensor/consensus-pop/v1";

/// Exact existing HKDF derivation salts from `sdk/bittensor-core`.
pub const HASHED_V1_DERIVATION_SALT: &[u8] = b"bittensor/hashed/v1/derive";
pub const MLDSA_V2_DERIVATION_SALT: &[u8] = b"bittensor/ms/v2/derive";
pub const FALCON_V1_DERIVATION_SALT: &[u8] = b"bittensor/falcon/v1/derive";
/// One-way domain-separated HKDF salt for deriving independent, role-specific consensus session
/// seeds from a separate controller wallet seed so spending/controller master seeds never reside
/// on validator hosts.
pub const CONSENSUS_SESSION_SEED_SALT: &[u8] = b"bittensor/pq-consensus/session-seed/v1";

/// Permanent 32-byte authority / wallet account identity.
pub type AuthorityIdHash = [u8; 32];

/// Canonical 64-byte commitment buffer (full 64 bytes for v2 PQ; first 32 bytes for v1 hashed
/// Sr25519/Ed25519 with trailing 32 bytes strictly zero).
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
pub fn rejects_legacy_public_keys(id: &AuthorityIdHash) -> bool {
    mldsa::rejects_legacy_public_keys(id)
}

/// Consensus role used only to domain-separate Proof-of-Possession and controller rotation calls
/// (never alters the wallet keypair or 32-byte account ID).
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

/// Existing Bittensor key profiles supported in Aura and GRANDPA (using the exact `subtensor-hashed`
/// profile tags `1, 3, 4, 5, 6, 7, 8, 9` plus legacy classical `Ed25519` for mixed GRANDPA).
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

/// All 8 non-classical Bittensor wallet profiles (3 fixed quantum + 5 rotating).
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

    /// True for v1 classical hashed-account profiles (`RotatingSr25519` / `RotatingEd25519`).
    pub const fn is_hashed_v1(self) -> bool {
        matches!(self, Self::RotatingSr25519 | Self::RotatingEd25519)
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

    /// True for rotating-commitment wallet profiles (classical rotating or quantum rotating).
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

    /// True for stateless registration-free fixed quantum wallet profiles.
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

    /// Parse human-readable CLI/config profile names for the 8 non-classical wallet profiles.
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

/// Pack a 32-byte v1 hashed-account commitment into the 64-byte [`KeyCommitment`] buffer
/// (first 32 bytes = commitment, trailing 32 bytes = zero).
pub fn v1_commitment_to_key_commitment(comm: [u8; 32]) -> KeyCommitment {
    let mut out = [0u8; COMMITMENT_LEN];
    let (head, _) = out.split_at_mut(32);
    head.copy_from_slice(&comm);
    out
}

/// Extract the canonical 32-byte v1 commitment, rejecting all-zero or non-zero trailing bytes.
pub fn v1_commitment_from_key_commitment(comm: &KeyCommitment) -> Option<[u8; 32]> {
    let (head, tail) = comm.split_at(32);
    if tail != [0u8; 32] || head == [0u8; 32] {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(head);
    Some(out)
}

/// Check whether `comm` is a canonical non-zero commitment for `profile`.
pub fn is_valid_commitment(profile: ConsensusKeyProfile, comm: &KeyCommitment) -> bool {
    if profile.is_classical() {
        return false;
    }
    if profile.is_hashed_v1() {
        v1_commitment_from_key_commitment(comm).is_some()
    } else {
        *comm != [0u8; COMMITMENT_LEN]
    }
}

/// Construct the exact existing `subtensor_hashed::RegistrationDescriptor` from `(profile, comm)`.
pub fn registration_descriptor_from_parts(
    profile: ConsensusKeyProfile,
    initial_commitment: KeyCommitment,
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
            Some(RegistrationDescriptor::MlDsa65(mldsa::Descriptor {
                version: mldsa::VERSION,
                algorithm: mldsa::ALGORITHM,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::FixedMlDsa65 => {
            Some(RegistrationDescriptor::MlDsa65(mldsa::Descriptor {
                version: mldsa::VERSION,
                algorithm: mldsa::FIXED_ALGORITHM,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::RotatingFalcon512 => {
            Some(RegistrationDescriptor::Falcon(mldsa::Descriptor {
                version: falcon::VERSION,
                algorithm: falcon::ALGORITHM_512,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::FixedFalcon512 => {
            Some(RegistrationDescriptor::Falcon(mldsa::Descriptor {
                version: falcon::VERSION,
                algorithm: falcon::FIXED_ALGORITHM_512,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::RotatingFalcon1024 => {
            Some(RegistrationDescriptor::Falcon(mldsa::Descriptor {
                version: falcon::VERSION,
                algorithm: falcon::ALGORITHM_1024,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::FixedFalcon1024 => {
            Some(RegistrationDescriptor::Falcon(mldsa::Descriptor {
                version: falcon::VERSION,
                algorithm: falcon::FIXED_ALGORITHM_1024,
                initial_commitment,
            }))
        }
        ConsensusKeyProfile::ClassicalEd25519 => None,
    }
}

/// Extract the [`ConsensusKeyProfile`] represented by an existing [`RegistrationDescriptor`].
pub fn descriptor_profile(descriptor: &RegistrationDescriptor) -> Option<ConsensusKeyProfile> {
    match descriptor {
        RegistrationDescriptor::Classical(d) if d.version == subtensor_hashed::VERSION => {
            match d.scheme {
                HashedV1Scheme::Sr25519 => Some(ConsensusKeyProfile::RotatingSr25519),
                HashedV1Scheme::Ed25519 => Some(ConsensusKeyProfile::RotatingEd25519),
            }
        }
        RegistrationDescriptor::MlDsa65(d) if d.version == mldsa::VERSION => match d.algorithm {
            mldsa::ALGORITHM => Some(ConsensusKeyProfile::RotatingMlDsa65),
            mldsa::FIXED_ALGORITHM => Some(ConsensusKeyProfile::FixedMlDsa65),
            _ => None,
        },
        RegistrationDescriptor::Falcon(d) if d.version == falcon::VERSION => match d.algorithm {
            falcon::ALGORITHM_512 => Some(ConsensusKeyProfile::RotatingFalcon512),
            falcon::FIXED_ALGORITHM_512 => Some(ConsensusKeyProfile::FixedFalcon512),
            falcon::ALGORITHM_1024 => Some(ConsensusKeyProfile::RotatingFalcon1024),
            falcon::FIXED_ALGORITHM_1024 => Some(ConsensusKeyProfile::FixedFalcon1024),
            _ => None,
        },
        _ => None,
    }
}

/// Extract the initial [`KeyCommitment`] from an existing [`RegistrationDescriptor`].
pub fn descriptor_initial_commitment(descriptor: &RegistrationDescriptor) -> KeyCommitment {
    match descriptor {
        RegistrationDescriptor::Classical(d) => {
            v1_commitment_to_key_commitment(d.initial_commitment)
        }
        RegistrationDescriptor::MlDsa65(d) | RegistrationDescriptor::Falcon(d) => {
            d.initial_commitment
        }
    }
}

/// Compute the permanent 32-byte wallet/authority ID using the **exact** existing
/// `subtensor-hashed` `account_id` function (bit-for-bit identical to `btcli` / `bittensor-core`).
pub fn descriptor_account_id(descriptor: &RegistrationDescriptor) -> AuthorityIdHash {
    match descriptor {
        RegistrationDescriptor::Classical(d) => subtensor_hashed::account_id(d),
        RegistrationDescriptor::MlDsa65(d) => mldsa::account_id(d),
        RegistrationDescriptor::Falcon(d) => falcon::account_id(d),
    }
}

/// Encode the raw 34-byte (v1) or 66-byte (v2) wallet descriptor bytes matching `bittensor-core`'s
/// `Keypair::hashed_descriptor`.
pub fn descriptor_raw_bytes(descriptor: &RegistrationDescriptor) -> Vec<u8> {
    match descriptor {
        RegistrationDescriptor::Classical(d) => d.encode(),
        RegistrationDescriptor::MlDsa65(d) | RegistrationDescriptor::Falcon(d) => d.encode(),
    }
}

/// True iff `descriptor` is a valid existing `subtensor-hashed` descriptor (and satisfies
/// `rejects_legacy_public_keys` when it is a stateless fixed quantum profile).
pub fn descriptor_is_valid(descriptor: &RegistrationDescriptor) -> bool {
    let Some(profile) = descriptor_profile(descriptor) else {
        return false;
    };
    let supported = match descriptor {
        RegistrationDescriptor::Classical(d) => d.is_supported(),
        RegistrationDescriptor::MlDsa65(d) => {
            d.is_supported() && mldsa::is_account_profile(d.algorithm)
        }
        RegistrationDescriptor::Falcon(d) => {
            d.is_supported() && falcon::is_account_profile(d.algorithm)
        }
    };
    if !supported {
        return false;
    }
    if profile.is_fixed_quantum() {
        rejects_legacy_public_keys(&descriptor_account_id(descriptor))
    } else {
        true
    }
}

/// True iff `descriptor` is a valid stateless fixed quantum wallet descriptor.
pub fn descriptor_is_valid_stateless(descriptor: &RegistrationDescriptor) -> bool {
    descriptor_is_valid(descriptor)
        && descriptor_profile(descriptor).is_some_and(|p| p.is_fixed_quantum())
}

/// True iff `descriptor`'s 32-byte account ID is off-curve (`rejects_legacy_public_keys`).
pub fn descriptor_is_off_curve(descriptor: &RegistrationDescriptor) -> bool {
    rejects_legacy_public_keys(&descriptor_account_id(descriptor))
}

/// On-chain consensus state record for a registered rotating or controller-rotated authority,
/// backed directly by the wallet's existing [`RegistrationDescriptor`].
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct AuthorityRecord {
    pub authority_id: AuthorityIdHash,
    pub descriptor: RegistrationDescriptor,
    pub generation: u64,
    pub current_commitment: KeyCommitment,
    /// Active public key when publicly disclosed on-chain (`Some` for registered GRANDPA
    /// authorities after first advance and controller-rotated fixed PQ authorities; `None` for
    /// unrevealed rotating Aura generations or gen-0 `HashedAccounts`-resolved GRANDPA wallets).
    pub active_public_key: Option<ConsensusPublicKey>,
    /// Next-generation commitment staged on-chain for rotating GRANDPA authorities.
    pub next_commitment: Option<KeyCommitment>,
}

impl AuthorityRecord {
    /// Construct a generation-0 consensus record directly from an existing `pallet-hashed-accounts`
    /// wallet [`RegistrationDescriptor`] (so on-curve rotating wallets registered in
    /// `HashedAccounts` work in Aura and GRANDPA with independent generation counters and zero
    /// separate consensus registration).
    pub fn from_wallet_descriptor(descriptor: RegistrationDescriptor) -> Option<Self> {
        if !descriptor_is_valid(&descriptor) {
            return None;
        }
        let authority_id = descriptor_account_id(&descriptor);
        let current_commitment = descriptor_initial_commitment(&descriptor);
        Some(Self {
            authority_id,
            descriptor,
            generation: 0,
            current_commitment,
            active_public_key: None,
            next_commitment: None,
        })
    }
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
    /// Unregistered off-curve authority (`rejects_legacy_public_keys` holds): either an existing
    /// stateless fixed quantum wallet or an off-curve rotating wallet awaiting first-block
    /// generation-0 auto-registration.
    #[codec(index = 1)]
    UnregisteredOffCurve { authority_id: AuthorityIdHash },
    /// Registered rotating (or `HashedAccounts`-registered on-curve rotating / controller-rotated
    /// fixed PQ) authority with on-chain state.
    #[codec(index = 2)]
    Registered(AuthorityRecord),
}

impl AuraAuthorityEntry {
    pub const fn authority_id(&self) -> AuthorityIdHash {
        match self {
            Self::ClassicalSr25519 { authority_id }
            | Self::UnregisteredOffCurve { authority_id } => *authority_id,
            Self::Registered(rec) => rec.authority_id,
        }
    }

    pub const fn is_classical(&self) -> bool {
        matches!(self, Self::ClassicalSr25519 { .. })
    }

    pub const fn generation(&self) -> u64 {
        match self {
            Self::ClassicalSr25519 { .. } | Self::UnregisteredOffCurve { .. } => 0,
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
    /// Unregistered off-curve authority (`rejects_legacy_public_keys` holds): either an existing
    /// stateless fixed quantum wallet or a generation-0 off-curve rotating wallet before its first
    /// key-generation advance.
    #[codec(index = 1)]
    UnregisteredOffCurve { authority_id: AuthorityIdHash },
    /// Registered rotating (or `HashedAccounts`-registered on-curve rotating / controller-rotated
    /// fixed PQ) authority with on-chain state.
    #[codec(index = 2)]
    Registered(AuthorityRecord),
}

impl GrandpaAuthorityEntry {
    pub const fn authority_id(&self) -> AuthorityIdHash {
        match self {
            Self::ClassicalEd25519 { authority_id }
            | Self::UnregisteredOffCurve { authority_id } => *authority_id,
            Self::Registered(rec) => rec.authority_id,
        }
    }

    pub const fn is_classical(&self) -> bool {
        matches!(self, Self::ClassicalEd25519 { .. })
    }

    pub const fn generation(&self) -> u64 {
        match self {
            Self::ClassicalEd25519 { .. } | Self::UnregisteredOffCurve { .. } => 0,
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
            Self::UnregisteredOffCurve { authority_id } => {
                (1u8, authority_id, weight).encode_to(&mut buf);
            }
            Self::Registered(rec) => {
                (
                    2u8,
                    rec.authority_id,
                    rec.descriptor,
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

/// Pre-runtime digest payload placed inside `DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, ...)`
/// before block execution so rotating Aura authorities auto-register on generation 0 and advance
/// their on-chain generation and key commitment deterministically per fork during `on_initialize`.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct PqAuraPreDigest {
    pub slot: u64,
    pub authority_id: AuthorityIdHash,
    pub profile: ConsensusKeyProfile,
    pub generation: u64,
    /// Present ONLY on the generation-0 first block of an unregistered rotating Aura authority so
    /// Wasm `on_initialize` can verify `descriptor_account_id(...) == authority_id` and
    /// materialize `AuraRecords[authority_id]` atomically at generation 1; `None` on all other
    /// blocks.
    pub initial_commitment: Option<KeyCommitment>,
    /// Present (valid, nonzero, != current commitment) for rotating Aura profiles; `None` for fixed.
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
    /// Present for rotating profiles (valid, nonzero, != current commitment); `None` for fixed.
    pub next_commitment: Option<KeyCommitment>,
    pub signature: ConsensusSignature,
}

/// Proof of possession proving the caller controls the secret key for a wallet public key used in
/// consensus.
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

/// Signed unified GRANDPA vote supporting classical Ed25519, stateless fixed PQ, and rotating
/// wallet authorities in the same round.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct SignedPqGrandpaVote<Hash, Number> {
    pub vote: PqGrandpaVote<Hash, Number>,
    pub authority_id: AuthorityIdHash,
    pub profile: ConsensusKeyProfile,
    pub generation: u64,
    /// `Some(pk)` for unregistered off-curve authorities and gen-0 `HashedAccounts`-resolved
    /// on-curve rotating authorities (where `active_public_key` is not yet stored on-chain);
    /// `None` for `ClassicalEd25519` and `Registered` records with `active_public_key: Some(_)`.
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

/// Compute the **exact existing** `subtensor-hashed` wallet commitment for `(profile, public_key)`.
///
/// - Profiles `1` / `3`: exact 32-byte `subtensor_hashed::key_commitment` placed in `out[..32]`.
/// - Profiles `4` / `5`: exact 64-byte `subtensor_hashed::mldsa::commitment`.
/// - Profiles `6` / `7` / `8` / `9`: exact 64-byte `subtensor_hashed::falcon::commitment`.
pub fn key_commitment(
    profile: ConsensusKeyProfile,
    public_key: &[u8],
) -> Result<KeyCommitment, &'static str> {
    if profile.is_classical() {
        return Err("Classical Ed25519 does not use hashed commitments");
    }
    if public_key.len() != profile.public_key_len() {
        return Err("Invalid public key length for profile");
    }
    match profile {
        ConsensusKeyProfile::RotatingSr25519 => {
            let pk = <[u8; 32]>::try_from(public_key).map_err(|_| "Invalid Sr25519 public key")?;
            Ok(v1_commitment_to_key_commitment(
                subtensor_hashed::key_commitment(HashedV1Scheme::Sr25519, &pk),
            ))
        }
        ConsensusKeyProfile::RotatingEd25519 => {
            let pk = <[u8; 32]>::try_from(public_key).map_err(|_| "Invalid Ed25519 public key")?;
            Ok(v1_commitment_to_key_commitment(
                subtensor_hashed::key_commitment(HashedV1Scheme::Ed25519, &pk),
            ))
        }
        ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
            let pk = <&mldsa::PublicKeyBytes>::try_from(public_key)
                .map_err(|_| "Invalid ML-DSA-65 public key")?;
            Ok(mldsa::commitment(pk))
        }
        ConsensusKeyProfile::RotatingFalcon512
        | ConsensusKeyProfile::FixedFalcon512
        | ConsensusKeyProfile::RotatingFalcon1024
        | ConsensusKeyProfile::FixedFalcon1024 => {
            let falcon_profile = profile
                .falcon_profile()
                .ok_or("Invalid Falcon wallet profile")?;
            falcon::commitment(falcon_profile, public_key)
        }
        ConsensusKeyProfile::ClassicalEd25519 => {
            Err("Classical Ed25519 does not use hashed commitments")
        }
    }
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
        CONSENSUS_TRANSCRIPT_VERSION,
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
        CONSENSUS_TRANSCRIPT_VERSION,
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

/// Domain-separated 32-byte digest signed by classical Sr25519/Ed25519 keys in consensus.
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
        CONSENSUS_TRANSCRIPT_VERSION,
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
    if !descriptor_is_valid(&record.descriptor)
        || descriptor_profile(&record.descriptor) != Some(seal.profile)
        || seal.authority_id != record.authority_id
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
        if !is_valid_commitment(seal.profile, &next) || next == record.current_commitment {
            return false;
        }
        if record.generation == u64::MAX {
            return false;
        }
        let Ok(computed_commitment) = key_commitment(seal.profile, revealed.as_slice()) else {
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

/// Verify a `PQAU` Aura block seal against any resolved [`AuraAuthorityEntry`].
#[cfg(feature = "verify")]
pub fn verify_aura_seal_entry(
    entry: &AuraAuthorityEntry,
    pre_hash: &[u8; 32],
    slot: u64,
    seal: &PqAuraSeal,
) -> bool {
    match entry {
        AuraAuthorityEntry::ClassicalSr25519 { .. } => false,
        AuraAuthorityEntry::UnregisteredOffCurve { authority_id } => {
            if seal.authority_id != *authority_id
                || seal.profile.is_classical()
                || seal.generation != 0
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
            let Ok(comm) = key_commitment(seal.profile, revealed_pk.as_slice()) else {
                return false;
            };
            if seal.profile.is_rotating() {
                let Some(next) = seal.next_commitment else {
                    return false;
                };
                if !is_valid_commitment(seal.profile, &next) || next == comm {
                    return false;
                }
            } else if seal.next_commitment.is_some() {
                return false;
            }
            let Some(desc) = registration_descriptor_from_parts(seal.profile, comm) else {
                return false;
            };
            if !descriptor_is_valid(&desc) || descriptor_account_id(&desc) != *authority_id {
                return false;
            }
            let msg = aura_seal_message(
                pre_hash,
                slot,
                &seal.authority_id,
                seal.profile,
                0,
                seal.next_commitment.as_ref(),
            );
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
        GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id } => {
            if signed.authority_id != *authority_id
                || signed.profile.is_classical()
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
            let Ok(comm) = key_commitment(signed.profile, revealed_pk.as_slice()) else {
                return false;
            };
            let Some(desc) = registration_descriptor_from_parts(signed.profile, comm) else {
                return false;
            };
            if !descriptor_is_valid(&desc) || descriptor_account_id(&desc) != *authority_id {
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
            if !descriptor_is_valid(&record.descriptor)
                || descriptor_profile(&record.descriptor) != Some(signed.profile)
                || signed.authority_id != record.authority_id
                || signed.generation != record.generation
            {
                return false;
            }
            let pk_bytes: &[u8] = if let Some(ref active) = record.active_public_key {
                if signed.revealed_public_key.is_some() {
                    return false;
                }
                active.as_slice()
            } else {
                // Gen-0 rotating wallet resolved directly from `pallet-hashed-accounts` (including
                // on-curve rotating wallets) before its first `advance_grandpa_key_generation`:
                // verify `revealed_public_key` against the registered commitment.
                let Some(ref revealed_pk) = signed.revealed_public_key else {
                    return false;
                };
                if !validate_public_key(signed.profile, revealed_pk.as_slice()) {
                    return false;
                }
                let Ok(comm) = key_commitment(signed.profile, revealed_pk.as_slice()) else {
                    return false;
                };
                if comm != record.current_commitment {
                    return false;
                }
                revealed_pk.as_slice()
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
                pk_bytes,
                &msg,
                GRANDPA_VOTE_CONTEXT,
                signed.signature.as_slice(),
            )
        }
    }
}

/// Verify a Proof of Possession signature.
///
/// Works for both off-curve and `HashedAccounts`-registered on-curve existing rotating wallets;
/// callers enforce off-curve invariants whenever an authority is unregistered or stateless fixed.
#[cfg(feature = "verify")]
pub fn verify_pop(pop: &ProofOfPossession) -> bool {
    if pop.profile.is_classical() || !validate_public_key(pop.profile, pop.public_key.as_slice()) {
        return false;
    }
    if pop.profile.is_rotating() {
        let Some(next) = pop.next_commitment else {
            return false;
        };
        let Ok(cur) = key_commitment(pop.profile, pop.public_key.as_slice()) else {
            return false;
        };
        if !is_valid_commitment(pop.profile, &next) || next == cur {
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

/// Native/std key derivation and signing helpers (never compiled into Wasm runtime), matching
/// `sdk/bittensor-core` wallet derivation bit-for-bit across all 8 non-classical wallet types.
#[cfg(feature = "signing")]
pub mod signing {
    use super::*;
    use hkdf::Hkdf;
    use sha2::{Sha256, Sha512};
    use sp_core::crypto::Pair as _;
    use zeroize::Zeroizing;

    /// Expand a 32-byte key seed using the **exact** HKDF parameters of `sdk/bittensor-core`:
    /// - v1 hashed (`RotatingSr25519` / `RotatingEd25519`):
    ///   `HKDF-SHA256(salt = "bittensor/hashed/v1/derive", master)` info `(1u8, Scheme, index)`.
    /// - v2 ML-DSA (`RotatingMlDsa65` / `FixedMlDsa65`):
    ///   `HKDF-SHA512(salt = "bittensor/ms/v2/derive", master)` info `(2u8, profile, 0u8, index)`.
    /// - v2 Falcon (`6, 7, 8, 9`):
    ///   `HKDF-SHA512(salt = "bittensor/falcon/v1/derive", master)` info `(2u8, profile, 0u8, index)`.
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
                    .map_err(|_| "HKDF expansion failed for hashed Sr25519 wallet")?;
            }
            ConsensusKeyProfile::RotatingEd25519 => {
                let kdf = Hkdf::<Sha256>::new(Some(HASHED_V1_DERIVATION_SALT), master_seed);
                let info = (subtensor_hashed::VERSION, HashedV1Scheme::Ed25519, index).encode();
                kdf.expand(&info, out.as_mut())
                    .map_err(|_| "HKDF expansion failed for hashed Ed25519 wallet")?;
            }
            ConsensusKeyProfile::RotatingMlDsa65 | ConsensusKeyProfile::FixedMlDsa65 => {
                let kdf = Hkdf::<Sha512>::new(Some(MLDSA_V2_DERIVATION_SALT), master_seed);
                let info = (
                    mldsa::VERSION,
                    profile.as_u8(),
                    WALLET_ROLE_TRANSACTION,
                    index,
                )
                    .encode();
                kdf.expand(&info, out.as_mut())
                    .map_err(|_| "HKDF expansion failed for ML-DSA-65 wallet")?;
            }
            ConsensusKeyProfile::RotatingFalcon512
            | ConsensusKeyProfile::FixedFalcon512
            | ConsensusKeyProfile::RotatingFalcon1024
            | ConsensusKeyProfile::FixedFalcon1024 => {
                let kdf = Hkdf::<Sha512>::new(Some(FALCON_V1_DERIVATION_SALT), master_seed);
                let info = (
                    falcon::VERSION,
                    profile.as_u8(),
                    WALLET_ROLE_TRANSACTION,
                    index,
                )
                    .encode();
                kdf.expand(&info, out.as_mut())
                    .map_err(|_| "HKDF expansion failed for Falcon wallet")?;
            }
            ConsensusKeyProfile::ClassicalEd25519 => {
                return Err("Classical Ed25519 does not use HKDF wallet derivation");
            }
        }
        Ok(out)
    }

    /// Resolve the exact existing Bittensor wallet identity `(transaction_index, descriptor, pk0)`
    /// from `(master_seed, profile)`, bit-for-bit identical to `bittensor_core::Keypair::from_seed`:
    /// - Fixed quantum (`5, 7, 9`): bounded search `0..256` for off-curve `account_id`.
    /// - Rotating (`1, 3, 4, 6, 8`): direct generation `0` (`transaction_index = 0`).
    pub fn resolve_wallet_identity(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
    ) -> Result<(u64, RegistrationDescriptor, ConsensusPublicKey), &'static str> {
        if profile.is_classical() {
            return Err("Classical Ed25519 does not use a RegistrationDescriptor");
        }
        if profile.is_fixed_quantum() {
            for index in 0..STATELESS_KEY_SEARCH_LIMIT {
                let seed = derive_wallet_seed(master_seed, profile, index)?;
                let pk0 = public_key_from_generation_seed(profile, &seed)?;
                let initial_commitment = key_commitment(profile, pk0.as_slice())?;
                let Some(desc) = registration_descriptor_from_parts(profile, initial_commitment)
                else {
                    continue;
                };
                if descriptor_is_valid_stateless(&desc) {
                    return Ok((index, desc, pk0));
                }
            }
            return Err("Stateless post-quantum wallet derivation exhausted bounded key search");
        }

        let seed0 = derive_wallet_seed(master_seed, profile, 0)?;
        let pk0 = public_key_from_generation_seed(profile, &seed0)?;
        let initial_commitment = key_commitment(profile, pk0.as_slice())?;
        let desc = registration_descriptor_from_parts(profile, initial_commitment)
            .ok_or("Derived invalid initial wallet commitment")?;
        if !descriptor_is_valid(&desc) {
            return Err("Derived unsupported wallet descriptor");
        }
        Ok((0, desc, pk0))
    }

    /// Derive the 32-byte key seed for `(profile, base_index, generation)`.
    pub fn derive_indexed_generation_seed(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        base_index: u64,
        generation: u64,
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        if profile.is_fixed_quantum() {
            if generation != 0 {
                return Err("Fixed quantum wallet profile must use generation 0");
            }
            derive_wallet_seed(master_seed, profile, base_index)
        } else {
            derive_wallet_seed(master_seed, profile, generation)
        }
    }

    /// Derive the public key bytes for `(master_seed, profile, base_index, generation)`.
    pub fn derive_public_key_with_base(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        base_index: u64,
        generation: u64,
    ) -> Result<ConsensusPublicKey, &'static str> {
        let gen_seed =
            derive_indexed_generation_seed(master_seed, profile, base_index, generation)?;
        public_key_from_generation_seed(profile, &gen_seed)
    }

    /// Derive the public key bytes for `(master_seed, profile, generation)`.
    pub fn derive_public_key(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
    ) -> Result<ConsensusPublicKey, &'static str> {
        let (base_index, _, _) = resolve_wallet_identity(master_seed, profile)?;
        derive_public_key_with_base(master_seed, profile, base_index, generation)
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
                    .ok_or("Invalid Falcon wallet profile")?;
                falcon::public_key_from_seed(falcon_profile, gen_seed)?
            }
        };
        ConsensusPublicKey::try_from(raw).map_err(|_| "Derived public key exceeds protocol bound")
    }

    /// Build the exact existing wallet [`RegistrationDescriptor`] for `(master_seed, profile)`.
    pub fn derive_descriptor(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
    ) -> Result<RegistrationDescriptor, &'static str> {
        let (_, descriptor, _) = resolve_wallet_identity(master_seed, profile)?;
        Ok(descriptor)
    }

    /// Sign a raw consensus message with the wallet's generation key using a cached `base_index`.
    #[allow(clippy::too_many_arguments)]
    pub fn sign_raw_message_with_base(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        base_index: u64,
        generation: u64,
        message: &[u8],
        context: &[u8],
        randomness: &[u8; 32],
    ) -> Result<ConsensusSignature, &'static str> {
        let gen_seed =
            derive_indexed_generation_seed(master_seed, profile, base_index, generation)?;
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
                    .ok_or("Invalid Falcon wallet profile")?;
                falcon::sign_message(falcon_profile, &gen_seed, message, context, randomness)?
            }
        };
        ConsensusSignature::try_from(raw).map_err(|_| "Consensus signature exceeds protocol bound")
    }

    /// Sign a raw consensus message with the wallet's derived generation key.
    pub fn sign_raw_message(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        message: &[u8],
        context: &[u8],
        randomness: &[u8; 32],
    ) -> Result<ConsensusSignature, &'static str> {
        let (base_index, _, _) = resolve_wallet_identity(master_seed, profile)?;
        sign_raw_message_with_base(
            master_seed,
            profile,
            base_index,
            generation,
            message,
            context,
            randomness,
        )
    }

    /// Build the matching [`PqAuraPreDigest`] for a block authored at `(slot, generation)`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_aura_pre_digest_with_base(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        base_index: u64,
        authority_id: AuthorityIdHash,
        generation: u64,
        slot: u64,
        include_initial_commitment: bool,
    ) -> Result<PqAuraPreDigest, &'static str> {
        if profile.is_fixed_quantum() && generation != 0 {
            return Err("Fixed quantum Aura profile must use generation 0");
        }
        let initial_commitment =
            if include_initial_commitment && profile.is_rotating() && generation == 0 {
                let pk0 = derive_public_key_with_base(master_seed, profile, base_index, 0)?;
                Some(key_commitment(profile, pk0.as_slice())?)
            } else {
                None
            };
        let next_commitment = if profile.is_rotating() {
            let next_gen = generation
                .checked_add(1)
                .ok_or("Aura key generation overflow")?;
            let pk_next = derive_public_key_with_base(master_seed, profile, base_index, next_gen)?;
            Some(key_commitment(profile, pk_next.as_slice())?)
        } else {
            None
        };
        Ok(PqAuraPreDigest {
            slot,
            authority_id,
            profile,
            generation,
            initial_commitment,
            next_commitment,
        })
    }

    /// Build the matching [`PqAuraPreDigest`] for a block authored at `(slot, generation)`.
    pub fn build_aura_pre_digest(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        slot: u64,
        include_initial_commitment: bool,
    ) -> Result<PqAuraPreDigest, &'static str> {
        let (base_index, descriptor, _) = resolve_wallet_identity(master_seed, profile)?;
        build_aura_pre_digest_with_base(
            master_seed,
            profile,
            base_index,
            descriptor_account_id(&descriptor),
            generation,
            slot,
            include_initial_commitment,
        )
    }

    /// Create a complete [`PqAuraSeal`] using a cached `base_index`.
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
            let pk_cur = derive_public_key_with_base(master_seed, profile, base_index, generation)?;
            let pk_next = derive_public_key_with_base(master_seed, profile, base_index, next_gen)?;
            let next_comm = key_commitment(profile, pk_next.as_slice())?;
            (Some(pk_cur), Some(next_comm))
        } else if include_fixed_public_key {
            let pk0 = derive_public_key_with_base(master_seed, profile, base_index, 0)?;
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
        let (base_index, descriptor, _) = resolve_wallet_identity(master_seed, profile)?;
        sign_aura_seal_with_base(
            master_seed,
            profile,
            base_index,
            descriptor_account_id(&descriptor),
            generation,
            pre_hash,
            slot,
            include_fixed_public_key,
            randomness,
        )
    }

    /// Sign a unified GRANDPA vote using a cached `base_index`.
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
        include_public_key: bool,
        randomness: &[u8; 32],
    ) -> Result<SignedPqGrandpaVote<Hash, Number>, &'static str> {
        if profile.is_fixed_quantum() && generation != 0 {
            return Err("Fixed quantum GRANDPA profile must use generation 0");
        }
        let revealed_public_key = if include_public_key {
            Some(derive_public_key_with_base(
                master_seed,
                profile,
                base_index,
                generation,
            )?)
        } else {
            None
        };
        let msg = grandpa_vote_message(&vote, round, set_id, &authority_id, profile, generation);
        let signature = sign_raw_message_with_base(
            master_seed,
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
        include_public_key: bool,
        randomness: &[u8; 32],
    ) -> Result<SignedPqGrandpaVote<Hash, Number>, &'static str> {
        let (base_index, descriptor, _) = resolve_wallet_identity(master_seed, profile)?;
        sign_grandpa_vote_with_base(
            master_seed,
            profile,
            base_index,
            descriptor_account_id(&descriptor),
            generation,
            vote,
            round,
            set_id,
            include_public_key,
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
        let public_key = derive_public_key_with_base(master_seed, profile, base_index, generation)?;
        let next_commitment = if profile.is_rotating() {
            let next_gen = generation
                .checked_add(1)
                .ok_or("Wallet key generation overflow")?;
            let pk_next = derive_public_key_with_base(master_seed, profile, base_index, next_gen)?;
            Some(key_commitment(profile, pk_next.as_slice())?)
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

    /// Create a [`ProofOfPossession`] for advancing or rotating a validator's wallet key.
    pub fn sign_pop(
        master_seed: &[u8; 32],
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        generation: u64,
        randomness: &[u8; 32],
    ) -> Result<ProofOfPossession, &'static str> {
        let (base_index, descriptor, _) = resolve_wallet_identity(master_seed, profile)?;
        sign_pop_with_base(
            master_seed,
            role,
            profile,
            base_index,
            descriptor_account_id(&descriptor),
            generation,
            randomness,
        )
    }

    /// Derive a deterministic 32-byte dev master seed from a dev SURI (e.g. `//Alice`).
    pub fn dev_master_seed(suri: &str) -> Zeroizing<[u8; 32]> {
        let mut buf = b"bittensor/dev-wallet-seed/".to_vec();
        buf.extend_from_slice(suri.as_bytes());
        Zeroizing::new(sp_core::hashing::blake2_256(&buf))
    }

    /// One-way derive an independent, strictly off-curve, role-specific consensus session seed
    /// from a separate controller/operator wallet master seed using `HKDF-SHA512`.
    ///
    /// Security properties:
    /// - Compromising the returned `session_seed` on a validator host reveals zero bits of
    ///   `controller_seed` (HKDF-SHA512 is one-way) and zero bits of the other consensus role or
    ///   any spending key.
    /// - The returned `authority_id` uses the exact existing Bittensor wallet `profile`
    ///   (`1, 3, 4, 5, 6, 7, 8, 9`) and `RegistrationDescriptor`, is strictly off-curve
    ///   (`rejects_legacy_public_keys`), and is strictly distinct from `controller_id`.
    pub fn derive_consensus_session_seed(
        controller_seed: &[u8; 32],
        controller_id: &AuthorityIdHash,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        session_index: u32,
    ) -> Result<
        (
            Zeroizing<[u8; 32]>,
            AuthorityIdHash,
            RegistrationDescriptor,
            u64,
        ),
        &'static str,
    > {
        if profile.is_classical() {
            return Err("Classical Ed25519 does not use PQ consensus session derivation");
        }
        let kdf = Hkdf::<Sha512>::new(Some(CONSENSUS_SESSION_SEED_SALT), controller_seed);
        for nonce in 0u64..STATELESS_KEY_SEARCH_LIMIT {
            let mut candidate = Zeroizing::new([0u8; 32]);
            let info = (
                CONSENSUS_TRANSCRIPT_VERSION,
                role,
                profile,
                controller_id,
                session_index,
                nonce,
            )
                .encode();
            kdf.expand(&info, candidate.as_mut())
                .map_err(|_| "HKDF expansion failed for consensus session seed")?;
            let (base_index, descriptor, _) = resolve_wallet_identity(&candidate, profile)?;
            let authority_id = descriptor_account_id(&descriptor);
            if descriptor_is_off_curve(&descriptor) && authority_id != *controller_id {
                return Ok((candidate, authority_id, descriptor, base_index));
            }
        }
        Err("Exhausted bounded search while deriving off-curve consensus session seed")
    }

    /// Derive a deterministic 32-byte dev master seed whose existing `resolve_wallet_identity`
    /// lands strictly off-curve (`rejects_legacy_public_keys == true`) — useful for localnet
    /// dev specs and tests exercising zero-registration rotating authorities.
    pub fn dev_off_curve_master_seed(
        suri: &str,
        profile: ConsensusKeyProfile,
    ) -> Result<Zeroizing<[u8; 32]>, &'static str> {
        for attempt in 0..STATELESS_KEY_SEARCH_LIMIT {
            let mut buf = b"bittensor/dev-wallet-seed/".to_vec();
            buf.extend_from_slice(suri.as_bytes());
            if attempt > 0 {
                buf.extend_from_slice(&attempt.to_le_bytes());
            }
            let seed = Zeroizing::new(sp_core::hashing::blake2_256(&buf));
            let (_, desc, _) = resolve_wallet_identity(&seed, profile)?;
            if descriptor_is_off_curve(&desc) {
                return Ok(seed);
            }
        }
        Err("Failed to find deterministic off-curve dev seed within bound")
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

sp_api::decl_runtime_apis! {
    /// Runtime API for unified mixed classical + PQ/rotating Aura block production.
    pub trait PqAuraApi {
        /// Slot duration in milliseconds.
        fn slot_duration() -> SlotDuration;

        /// Ordered active Aura authority entries derived directly from `Aura::Authorities`.
        fn aura_authorities() -> Vec<AuraAuthorityEntry>;

        /// Resolved state for a specific 32-byte Aura authority ID.
        fn aura_authority(authority_id: AuthorityIdHash) -> Option<AuraAuthorityEntry>;

        /// True iff `authority_id` requires PQ/rotating sealing (registered, `HashedAccounts`
        /// wallet, or off-curve).
        fn is_pq_or_rotating_aura_authority(authority_id: AuthorityIdHash) -> bool;
    }

    /// Runtime API for unified mixed classical + PQ/rotating GRANDPA finality.
    pub trait PqGrandpaApi {
        /// True once any non-classical authority has been enacted in `Grandpa::Authorities`.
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

    /// Golden vectors computed directly by `bittensor_core::Keypair::create_from_seed([0x07; 32], code)`
    /// proving bit-for-bit identity between existing `btcli` / `bittensor-core` wallet keys and
    /// consensus authority keys across all 8 non-classical profiles.
    #[test]
    fn matches_existing_bittensor_core_wallet_identities_bit_for_bit() {
        let seed = [0x07u8; 32];
        let expected: &[(ConsensusKeyProfile, &str)] = &[
            (
                ConsensusKeyProfile::RotatingSr25519,
                "948ef04e08cee5e4d05d5d685e067882306ccfb7e5415ac2a7379d3ae157ea92",
            ),
            (
                ConsensusKeyProfile::RotatingEd25519,
                "3eff8a39fcb1b46b072d43469c8c2a65cfab9accfcfe4f0a1469c7168b9d7dde",
            ),
            (
                ConsensusKeyProfile::RotatingMlDsa65,
                "925c5eb2d78a5895cc3c15f037c98b931e51e7d6a8fba6a474328ac5e061c48e",
            ),
            (
                ConsensusKeyProfile::FixedMlDsa65,
                "aa4018475de4922453c911cc9b469f6c5b0c85135e77a3db98d8f6fe325064ef",
            ),
            (
                ConsensusKeyProfile::FixedFalcon512,
                "bd6d6597fcdebfb9a3fb3806f50cd54e8df869f900dbe215ed87092ee7402ca7",
            ),
            (
                ConsensusKeyProfile::RotatingFalcon512,
                "a6616074d334a5436974c08bd9123aee660e790eeab0bf2df6b895d0df3988a7",
            ),
            (
                ConsensusKeyProfile::FixedFalcon1024,
                "260a647008f2661b1a2390493aa2169b9e1f6caa39db7b9ced312fb60094013d",
            ),
            (
                ConsensusKeyProfile::RotatingFalcon1024,
                "3a4e0ac8caa58673225983fb830eb4d73ff161368c96a0e3c1a59643971b3771",
            ),
        ];

        for &(profile, expected_hex) in expected {
            let (_, desc, _) = signing::resolve_wallet_identity(&seed, profile).unwrap();
            let got_hex = hex::encode(descriptor_account_id(&desc));
            assert_eq!(
                got_hex, expected_hex,
                "wallet identity mismatch for {profile:?}"
            );
            if profile.is_fixed_quantum() {
                assert!(descriptor_is_off_curve(&desc));
            }
        }
    }

    #[test]
    fn all_eight_profiles_verify_aura_seals_off_curve_and_registered() {
        let pre_hash = [0xABu8; 32];
        let randomness = [0x42u8; 32];

        for profile in PQ_AND_ROTATING_PROFILES {
            let master = signing::dev_off_curve_master_seed("//Alice", profile).unwrap();
            let (_, descriptor, pk0) = signing::resolve_wallet_identity(&master, profile).unwrap();
            let auth_id = descriptor_account_id(&descriptor);
            assert!(descriptor_is_valid(&descriptor));
            assert!(rejects_legacy_public_keys(&auth_id));

            // Every off-curve profile verifies at gen 0 through `UnregisteredOffCurve` with ZERO
            // prior on-chain registration.
            let unregistered_entry = AuraAuthorityEntry::UnregisteredOffCurve {
                authority_id: auth_id,
            };
            let gen0_seal =
                signing::sign_aura_seal(&master, profile, 0, &pre_hash, 100, true, &randomness)
                    .unwrap();
            assert!(gen0_seal.revealed_public_key.is_some());
            assert!(verify_aura_seal_entry(
                &unregistered_entry,
                &pre_hash,
                100,
                &gen0_seal
            ));
            assert!(!verify_aura_seal_entry(
                &unregistered_entry,
                &pre_hash,
                101,
                &gen0_seal
            ));
            let mut bad_hash = pre_hash;
            bad_hash[0] ^= 0x01;
            assert!(!verify_aura_seal_entry(
                &unregistered_entry,
                &bad_hash,
                100,
                &gen0_seal
            ));
            // Classical entry always rejects PQAU seals.
            assert!(!verify_aura_seal_entry(
                &AuraAuthorityEntry::ClassicalSr25519 {
                    authority_id: auth_id,
                },
                &pre_hash,
                100,
                &gen0_seal
            ));

            if profile.is_rotating() {
                assert!(gen0_seal.next_commitment.is_some());
                // After gen-0 block auto-registers `AuraRecords`, gen-1 verifies via `Registered`.
                let record = AuthorityRecord {
                    authority_id: auth_id,
                    descriptor,
                    generation: 1,
                    current_commitment: gen0_seal.next_commitment.unwrap(),
                    active_public_key: None,
                    next_commitment: None,
                };
                assert!(!verify_aura_seal(&record, &pre_hash, 100, &gen0_seal));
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
                assert!(descriptor_is_valid_stateless(&descriptor));
                assert!(gen0_seal.next_commitment.is_none());
                // Controller-rotated fixed record with cached PK also verifies cleanly.
                let record = AuthorityRecord {
                    authority_id: auth_id,
                    descriptor,
                    generation: 0,
                    current_commitment: descriptor_initial_commitment(&descriptor),
                    active_public_key: Some(pk0),
                    next_commitment: None,
                };
                let cached_seal = signing::sign_aura_seal(
                    &master,
                    profile,
                    0,
                    &pre_hash,
                    100,
                    false,
                    &randomness,
                )
                .unwrap();
                assert!(cached_seal.revealed_public_key.is_none());
                assert!(verify_aura_seal(&record, &pre_hash, 100, &cached_seal));
            }
        }
    }

    #[test]
    fn mixed_grandpa_votes_and_equivocations_verify_classical_stateless_and_rotating() {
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

        // 2. All 8 PQ/rotating wallet profiles verify unregistered off-curve at gen 0,
        // `HashedAccounts`-resolved gen-0 (`active_public_key: None`), AND registered gen 0/1.
        for profile in PQ_AND_ROTATING_PROFILES {
            let master = signing::dev_off_curve_master_seed("//Bob", profile).unwrap();
            let (base_index, descriptor, active_public_key) =
                signing::resolve_wallet_identity(&master, profile).unwrap();
            let auth_id = descriptor_account_id(&descriptor);
            assert!(rejects_legacy_public_keys(&auth_id));

            let unregistered_entry = GrandpaAuthorityEntry::UnregisteredOffCurve {
                authority_id: auth_id,
            };
            let sa =
                signing::sign_grandpa_vote(&master, profile, 0, vote_a, 7, 3, true, &randomness)
                    .unwrap();
            let sb =
                signing::sign_grandpa_vote(&master, profile, 0, vote_b, 7, 3, true, &randomness)
                    .unwrap();
            assert!(sa.revealed_public_key.is_some());
            assert!(verify_grandpa_vote_entry(&unregistered_entry, 7, 3, &sa));

            // Also verify `HashedAccounts`-resolved gen-0 record (`active_public_key: None`), which
            // works for BOTH off-curve and on-curve rotating wallets!
            let hashed_gen0_entry = GrandpaAuthorityEntry::Registered(
                AuthorityRecord::from_wallet_descriptor(descriptor).unwrap(),
            );
            assert!(verify_grandpa_vote_entry(&hashed_gen0_entry, 7, 3, &sa));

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
            assert!(verify_grandpa_equivocation_entry(&unregistered_entry, &eq));
            assert!(verify_grandpa_equivocation_entry(&hashed_gen0_entry, &eq));

            // Registered record with stored `active_public_key`.
            let generation = if profile.is_rotating() { 1 } else { 0 };
            let active_pk = if profile.is_rotating() {
                signing::derive_public_key_with_base(&master, profile, base_index, 1).unwrap()
            } else {
                active_public_key
            };
            let comm = key_commitment(profile, active_pk.as_slice()).unwrap();
            let record = AuthorityRecord {
                authority_id: auth_id,
                descriptor,
                generation,
                current_commitment: comm,
                active_public_key: Some(active_pk),
                next_commitment: None,
            };
            let reg_entry = GrandpaAuthorityEntry::Registered(record);
            let ra = signing::sign_grandpa_vote(
                &master,
                profile,
                generation,
                vote_a,
                7,
                3,
                false,
                &randomness,
            )
            .unwrap();
            let rb = signing::sign_grandpa_vote(
                &master,
                profile,
                generation,
                vote_b,
                7,
                3,
                false,
                &randomness,
            )
            .unwrap();
            assert!(ra.revealed_public_key.is_none());
            assert!(verify_grandpa_vote_entry(&reg_entry, 7, 3, &ra));
            let eq = PqGrandpaEquivocationProof {
                set_id: 3,
                round: 7,
                authority_id: auth_id,
                profile,
                generation,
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
    fn on_curve_rotating_wallets_verify_via_registered_descriptor_and_pop() {
        // Seed [0x07; 32] produces an on-curve RotatingFalcon1024 address; prove it works cleanly
        // once its existing wallet descriptor is resolved via `HashedAccounts`.
        let seed = [0x07u8; 32];
        let profile = ConsensusKeyProfile::RotatingFalcon1024;
        let (_, desc, _) = signing::resolve_wallet_identity(&seed, profile).unwrap();
        let auth_id = descriptor_account_id(&desc);
        let record = AuthorityRecord::from_wallet_descriptor(desc).unwrap();
        assert_eq!(record.authority_id, auth_id);

        // Aura gen-0 seal verifies against the `HashedAccounts`-resolved record!
        let seal0 =
            signing::sign_aura_seal(&seed, profile, 0, &[0xCC; 32], 5, true, &[0x12; 32]).unwrap();
        assert!(verify_aura_seal(&record, &[0xCC; 32], 5, &seal0));

        // GRANDPA gen-0 vote verifies against the `HashedAccounts`-resolved record!
        let vote = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: [0x33u8; 32],
            target_number: 12u32,
        };
        let gv =
            signing::sign_grandpa_vote(&seed, profile, 0, vote, 1, 1, true, &[0x34; 32]).unwrap();
        assert!(verify_grandpa_vote_entry(
            &GrandpaAuthorityEntry::Registered(record),
            1,
            1,
            &gv
        ));

        // PoP verifies cleanly for both Aura and GRANDPA roles using the exact same wallet key.
        let pop_a = signing::sign_pop(&seed, ConsensusRole::Aura, profile, 0, &[0x56; 32]).unwrap();
        let pop_g =
            signing::sign_pop(&seed, ConsensusRole::Grandpa, profile, 0, &[0x78; 32]).unwrap();
        assert!(verify_pop(&pop_a));
        assert!(verify_pop(&pop_g));
        assert_eq!(pop_a.authority_id, auth_id);
        assert_eq!(pop_g.authority_id, auth_id);
        assert_ne!(pop_a.signature, pop_g.signature);
    }

    #[test]
    fn derive_consensus_session_seed_is_one_way_role_isolated_and_off_curve_for_all_profiles() {
        let controller_seed = [0x42u8; 32];
        let controller_id = [0x99u8; 32];
        let other_controller_id = [0xAAu8; 32];

        for profile in PQ_AND_ROTATING_PROFILES {
            let (aura_seed, aura_id, aura_desc, aura_base) =
                signing::derive_consensus_session_seed(
                    &controller_seed,
                    &controller_id,
                    ConsensusRole::Aura,
                    profile,
                    0,
                )
                .unwrap();
            let (gp_seed, gp_id, gp_desc, gp_base) = signing::derive_consensus_session_seed(
                &controller_seed,
                &controller_id,
                ConsensusRole::Grandpa,
                profile,
                0,
            )
            .unwrap();
            let (aura_rot_seed, aura_rot_id, _, _) = signing::derive_consensus_session_seed(
                &controller_seed,
                &controller_id,
                ConsensusRole::Aura,
                profile,
                1,
            )
            .unwrap();
            let (other_ctrl_seed, other_ctrl_id, _, _) = signing::derive_consensus_session_seed(
                &controller_seed,
                &other_controller_id,
                ConsensusRole::Aura,
                profile,
                0,
            )
            .unwrap();

            // Strict separation from controller seed, controller ID, opposite role, and rotations.
            assert_ne!(*aura_seed, controller_seed);
            assert_ne!(*gp_seed, controller_seed);
            assert_ne!(*aura_seed, *gp_seed);
            assert_ne!(*aura_seed, *aura_rot_seed);
            assert_ne!(*aura_seed, *other_ctrl_seed);
            assert_ne!(aura_id, controller_id);
            assert_ne!(gp_id, controller_id);
            assert_ne!(aura_id, gp_id);
            assert_ne!(aura_id, aura_rot_id);
            assert_ne!(aura_id, other_ctrl_id);
            assert!(rejects_legacy_public_keys(&aura_id));
            assert!(rejects_legacy_public_keys(&gp_id));
            assert!(descriptor_is_off_curve(&aura_desc));
            assert!(descriptor_is_off_curve(&gp_desc));

            // Session credentials sign valid PoP, Aura seals, and GRANDPA votes under existing profiles.
            let pop_a = signing::sign_pop_with_base(
                &aura_seed,
                ConsensusRole::Aura,
                profile,
                aura_base,
                aura_id,
                0,
                &[0x11u8; 32],
            )
            .unwrap();
            let pop_g = signing::sign_pop_with_base(
                &gp_seed,
                ConsensusRole::Grandpa,
                profile,
                gp_base,
                gp_id,
                0,
                &[0x22u8; 32],
            )
            .unwrap();
            assert!(verify_pop(&pop_a));
            assert!(verify_pop(&pop_g));

            let seal = signing::sign_aura_seal_with_base(
                &aura_seed,
                profile,
                aura_base,
                aura_id,
                0,
                &[0x55u8; 32],
                1,
                true,
                &[0x33u8; 32],
            )
            .unwrap();
            assert!(verify_aura_seal_entry(
                &AuraAuthorityEntry::UnregisteredOffCurve {
                    authority_id: aura_id,
                },
                &[0x55u8; 32],
                1,
                &seal
            ));

            let vote = PqGrandpaVote {
                kind: PqGrandpaVoteKind::Precommit,
                target_hash: [0x77u8; 32],
                target_number: 9u32,
            };
            let gv = signing::sign_grandpa_vote_with_base(
                &gp_seed,
                profile,
                gp_base,
                gp_id,
                0,
                vote,
                2,
                1,
                true,
                &[0x44u8; 32],
            )
            .unwrap();
            assert!(verify_grandpa_vote_entry(
                &GrandpaAuthorityEntry::UnregisteredOffCurve {
                    authority_id: gp_id,
                },
                2,
                1,
                &gv
            ));
        }
    }
}
