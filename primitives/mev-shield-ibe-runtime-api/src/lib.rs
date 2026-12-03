#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode};
use scale_info::TypeInfo;
use sp_core::H256;
use sp_runtime::RuntimeDebug;
use stp_mev_shield_ibe::{
    IbeDkgPublicShareAtomV1, IbeEpochPublicKey, IbeIdentityKind, IbePendingIdentity, KEY_ID_LEN,
};

/// Runtime-side classification used by node block import.  The node must not
/// infer this from call indexes because runtime upgrades can move pallets/calls.
#[derive(Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, RuntimeDebug, TypeInfo)]
pub enum MevShieldExtrinsicClass {
    SubmitEncryptedV2 {
        epoch: u64,
        target_block: u64,
        key_id: [u8; KEY_ID_LEN],
        queue_commitment: H256,
    },
    SubmitBlockDecryptionKeyInherent {
        finality_proofs: Vec<(u64, u64, H256)>,
        invalid_key_count: u32,
    },
    Operational,
    UnencryptedNonOperational,
}

/// Runtime-computed composition of a candidate block, used by import code to
/// enforce the shielded-queue censorship and preemption invariants.
#[subtensor_macros::freeze_struct("c3f55507780a8117")]
#[derive(
    Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, RuntimeDebug, TypeInfo, Default,
)]
pub struct MevShieldBlockComposition {
    pub pending_queue_len_at_parent: u32,
    pub contains_encrypted_v2: bool,
    pub contains_plaintext_non_operational: bool,
    pub contains_only_operational_or_encrypted: bool,
    pub block_weight_ref_time: u64,
    pub max_normal_block_weight_ref_time: u64,
    pub block_len: u32,
    pub max_normal_block_len: u32,
}

impl MevShieldBlockComposition {
    pub fn is_full(&self) -> bool {
        self.block_weight_ref_time >= self.max_normal_block_weight_ref_time
            || self.block_len >= self.max_normal_block_len
    }
}

/// Which consensus key signs DKG traffic for an authority.
///
/// The DKG is deliberately keyed by stake-bearing Subtensor hotkeys, not by an
/// Aura-only authority list.  During POA the runtime will usually choose Aura
/// registrations; after the POS/BABE transition it automatically chooses BABE
/// registrations once they cover the active validator stake threshold.
#[derive(
    Clone,
    Copy,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Encode,
    Decode,
    DecodeWithMemTracking,
    RuntimeDebug,
    TypeInfo,
)]
pub enum DkgConsensusKeyKind {
    AuraSr25519,
    BabeSr25519,
    BabeEd25519,
}

/// How the runtime derived the DKG authority set for this epoch.
#[derive(
    Clone, Copy, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, RuntimeDebug, TypeInfo,
)]
pub enum DkgConsensusSource {
    /// Stake-bearing root validators using BABE/NPoS runtime authority data.  This is the
    /// production POS source and is preferred whenever enough BABE runtime authorities
    /// exist for the active root validator set.
    PosBabeRootValidators,
    /// Stake-bearing root validators using Aura authority data.  This is the
    /// compatibility source used before the POS/BABE transition.
    PoaAuraRootValidators,
}

/// One consensus authority eligible for an epoch-ahead DKG round.
#[subtensor_macros::freeze_struct("b4a40e834dbf1f85")]
#[derive(Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, RuntimeDebug, TypeInfo)]
pub struct DkgAuthorityInfo {
    /// Subtensor hotkey/account bytes whose stake is being used for threshold
    /// weighting and mapped to the active consensus authority key.
    pub hotkey_account_id: Vec<u8>,
    /// Active consensus key kind for this epoch.
    pub consensus_key_kind: DkgConsensusKeyKind,
    /// Raw consensus authority public key bytes.  This is Aura sr25519 before
    /// the transition and BABE public key bytes once POS/BABE runtime authorities are
    /// live.
    pub authority_id: Vec<u8>,
    /// Stake weight at the runtime snapshot used by the epoch plan.
    pub stake: u128,
    /// Runtime authority plans leave this zeroed; nodes overlay signed P2P
    /// transport-key announcements before DKG. No on-chain registration extrinsic
    /// is required for validator participation.
    pub dkg_x25519_public_key: [u8; 32],
}

#[subtensor_macros::freeze_struct("fbf7e7b834e77829")]
#[derive(Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, RuntimeDebug, TypeInfo)]
pub struct EpochDkgPlan {
    /// The epoch being prepared.  When queried during epoch N, the node DKG
    /// worker expects this to be N + 2.
    pub epoch: u64,
    pub first_block: u64,
    pub last_block: u64,
    pub consensus_source: DkgConsensusSource,
    pub authorities: Vec<DkgAuthorityInfo>,
    pub max_atoms: u32,
}

#[subtensor_macros::freeze_struct("9ae06c4561b734b4")]
#[derive(Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, RuntimeDebug, TypeInfo)]
pub struct DkgOutputAttestation {
    pub authority_id: Vec<u8>,
    pub stake: u128,
    pub public_output_hash: H256,
    pub signature: Vec<u8>,
}

/// Public output submitted to chain after a DKG round completes.
#[subtensor_macros::freeze_struct("83279a339a31246a")]
#[derive(Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, RuntimeDebug, TypeInfo)]
pub struct EpochDkgPublication {
    pub epoch: u64,
    pub key_id: [u8; KEY_ID_LEN],
    pub first_block: u64,
    pub last_block: u64,
    pub consensus_source: DkgConsensusSource,
    pub master_public_key: Vec<u8>,
    pub total_weight: u128,
    pub threshold_weight: u128,
    pub public_atoms: Vec<IbeDkgPublicShareAtomV1>,
    pub public_output_hash: H256,
    pub attestations: Vec<DkgOutputAttestation>,
}

/// Signed P2P DKG transport-key announcement for one consensus authority.
#[subtensor_macros::freeze_struct("6c82aa26bd214588")]
#[derive(Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, RuntimeDebug, TypeInfo)]
pub struct DkgTransportKeyRegistration {
    pub epoch: u64,
    pub round_hash: H256,
    pub authority_id: Vec<u8>,
    pub dkg_x25519_public_key: [u8; 32],
    pub signature: Vec<u8>,
}

/// Canonical domain-separated hash of an epoch DKG public output.
#[allow(clippy::too_many_arguments)]
pub fn dkg_public_output_hash(
    genesis_hash: H256,
    epoch: u64,
    key_id: [u8; KEY_ID_LEN],
    first_block: u64,
    last_block: u64,
    consensus_source: DkgConsensusSource,
    master_public_key: &[u8],
    total_weight: u128,
    threshold_weight: u128,
    public_atoms: &[IbeDkgPublicShareAtomV1],
) -> H256 {
    H256::from(sp_core::blake2_256(
        &(
            b"bittensor.mev-shield.v2.dkg.public-output",
            genesis_hash,
            epoch,
            key_id,
            first_block,
            last_block,
            consensus_source,
            master_public_key,
            total_weight,
            threshold_weight,
            public_atoms,
        )
            .encode(),
    ))
}

/// Canonical domain-separated hash signed by validators attesting to a DKG output.
pub fn dkg_attestation_payload_hash(
    genesis_hash: H256,
    epoch: u64,
    key_id: [u8; KEY_ID_LEN],
    consensus_source: DkgConsensusSource,
    public_output_hash: H256,
    authority_id: &[u8],
    stake: u128,
) -> H256 {
    H256::from(sp_core::blake2_256(
        &(
            b"bittensor.mev-shield.v2.dkg.output-attestation",
            genesis_hash,
            epoch,
            key_id,
            consensus_source,
            public_output_hash,
            authority_id,
            stake,
        )
            .encode(),
    ))
}

sp_api::decl_runtime_apis! {
    pub trait MevShieldIbeApi {
        fn pending_ibe_identities(limit: u32) -> Vec<IbePendingIdentity>;
        fn active_ibe_key_for_target_block(target_block: u64) -> Option<IbeEpochPublicKey>;
        fn ibe_epoch_public_key(epoch: u64) -> Option<IbeEpochPublicKey>;
        fn ibe_v2_submission_bootstrap_ready(current_block: u64) -> bool;
        fn due_ibe_queue_head(block_number: u64) -> Option<IbePendingIdentity>;
        fn has_ibe_block_key(epoch: u64, target_block: u64, key_id: [u8; KEY_ID_LEN]) -> bool;
        fn has_ibe_identity_key(
            epoch: u64,
            target_block: u64,
            key_id: [u8; KEY_ID_LEN],
            identity_kind: IbeIdentityKind,
        ) -> bool;
        /// Returns `(ready_to_trigger_indices, ready_to_expire_indices)` for `KeeperTriggered`
        /// conditional entries, allowing off-chain keepers/nodes to discover pokes in 1 RPC call.
        fn triggerable_keeper_conditionals(limit: u32) -> (Vec<u32>, Vec<u32>);
        fn pending_encrypted_queue_len() -> u32;
        fn classify_extrinsic(encoded_xt: Vec<u8>) -> MevShieldExtrinsicClass;

        fn classify_ibe_block_key_preruntime_digest(
            encoded_payload: Vec<u8>,
        ) -> MevShieldExtrinsicClass;

        fn block_composition(encoded_xts: Vec<Vec<u8>>) -> MevShieldBlockComposition;
    }

    pub trait MevShieldDkgApi {
        fn active_epoch_dkg_plan() -> Option<EpochDkgPlan>;
        fn next_epoch_dkg_plan() -> Option<EpochDkgPlan>;
        fn verify_epoch_dkg_publication(publication: EpochDkgPublication) -> bool;
    }
}
