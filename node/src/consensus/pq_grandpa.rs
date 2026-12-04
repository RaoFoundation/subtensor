//! Post-quantum and rotating GRANDPA finality engine, block/justification import,
//! BFT round state machine, P2P notification protocol, and warp-sync verifier.
//!
//! Operates on a dedicated P2P notification protocol (`/bittensor/pq-grandpa/1`) so legacy
//! classical GRANDPA (`/paritytech/grandpa/1`) remains completely untouched on historical
//! chains and during pre-cutover sync.

use crate::pq_keystore::PqKeystore;
use codec::{Decode, DecodeAll, Encode};
use node_subtensor_runtime::opaque::{Block, Header};
use parking_lot::Mutex;
use sc_client_api::{
    AuxStore, Backend, BlockBackend, BlockchainEvents, ClientImportOperation, ExecutorProvider,
    FinalityNotifications, Finalizer, HeaderBackend, ImportNotifications, KeysIter, LockImportRun,
    MerkleValue, PairsIter, StorageEventStream, StorageProvider,
    execution_extensions::ExecutionExtensions,
};
use sc_consensus::{
    BlockCheckParams, BlockImport, BlockImportParams, ImportResult, JustificationImport,
};
use sc_network::service::traits::{NotificationEvent, NotificationService, ValidationResult};
use sc_network::{NetworkBackend, PeerId, ProtocolName};
use sc_network_sync::strategy::warp::{EncodedProof, VerificationResult, WarpSyncProvider};
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_blockchain::{BlockStatus, CachedHeaderMetadata, HeaderMetadata, Info};
use sp_consensus::Error as ConsensusError;
use sp_consensus_grandpa::{
    AuthorityId as LegacyGrandpaAuthorityId, AuthorityList as LegacyGrandpaAuthorityList,
    GRANDPA_ENGINE_ID as LEGACY_GRANDPA_ENGINE_ID,
};
use sp_core::storage::{ChildInfo, StorageData, StorageKey};
use sp_core::{ByteArray, H256};
use sp_keystore::KeystorePtr;
use sp_runtime::DigestItem;
use sp_runtime::traits::{Block as BlockT, Header as HeaderT, NumberFor, Zero};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use subtensor_pq_consensus::{
    AuthorityIdHash, AuthorityWeight, ConsensusKeyProfile, ConsensusRole, ConsensusSignature,
    GRANDPA_VOTE_CONTEXT, GrandpaAuthorityEntry, PQ_GRANDPA_ENGINE_ID, PqGrandpaApi,
    PqGrandpaConsensusLog, PqGrandpaEquivocationProof, PqGrandpaVote, PqGrandpaVoteKind,
    RoundNumber, SetId, SignedPqGrandpaVote, authority_set_entry_root, classical_domain_digest,
    grandpa_vote_message, rejects_legacy_public_keys, verify_grandpa_vote_entry,
};

const LOG_TARGET: &str = "pq-grandpa";

/// Dedicated P2P notification protocol for PQ and rotating GRANDPA finality gossip.
pub const PQ_GRANDPA_PROTOCOL_NAME: &str = "/bittensor/pq-grandpa/1";

/// Maximum notification payload size (1 MiB, comfortably accommodating 100-validator PQ commits).
pub const MAX_PQ_GRANDPA_NOTIFICATION_SIZE: u64 = 1024 * 1024;

/// Hard upper bound on precommits accepted in a single justification.
pub const MAX_JUSTIFICATION_PRECOMMITS: usize = 256;

/// Hard upper bound on ancestry headers attached to a single justification.
pub const MAX_ANCESTRY_HEADERS: usize = 64;

/// `AuxStore` key for the durable PQ GRANDPA voter write-ahead log (WAL).
pub const PQ_GRANDPA_WAL_KEY: &[u8] = b"pq-grandpa-voter-wal-v2";

/// `AuxStore` key indexing finalized PQ GRANDPA authority-set transitions with their full
/// authority entries so pruned full nodes can serve unified warp-sync proofs without reading
/// discarded historical state.
pub const PQ_WARP_TRANSITIONS_AUX_KEY: &[u8] = b"pq-grandpa-warp-transitions-v2";

/// `AuxStore` key prefix storing verified `(Header, PqGrandpaJustification<Header>)` fragments
/// retained across warp sync and pruning, keyed by `PQ_WARP_FRAGMENT_AUX_PREFIX ++ block_hash`.
pub const PQ_WARP_FRAGMENT_AUX_PREFIX: &[u8] = b"pq-grandpa-warp-fragment-v1:";

/// `AuxStore` key storing verified pre-cutover legacy GRANDPA warp fragments retained when a node
/// joins via warp sync, enabling it to serve genesis-to-cutover proofs to later joiners.
pub const PQ_WARP_LEGACY_FRAGMENTS_AUX_KEY: &[u8] = b"pq-grandpa-warp-legacy-fragments-v1";

/// 4-byte wire magic prefix distinguishing unified PQ warp-sync proofs from legacy GRANDPA proofs.
pub const PQ_WARP_SYNC_PROOF_MAGIC: &[u8; 4] = b"PQWS";

/// Maximum encoded size for a single network PQ warp-sync proof response (matches Substrate's 8 MiB).
const MAX_NETWORK_PQ_WARP_PROOF_SIZE: usize = 8 * 1024 * 1024;

/// Maximum duration to wait for a round to finalize before signing an authenticated round-change
/// vote (`PrimaryPropose` for `round + 1`) and requesting catch-up.
const ROUND_TIMEOUT: Duration = Duration::from_secs(12);

/// Number of voter ticks between periodic rebroadcasts of our durably persisted votes in the
/// active round so peers reconnecting or restarting at different rounds synchronize quickly.
const REBROADCAST_INTERVAL_TICKS: u64 = 3;

/// Register the `/bittensor/pq-grandpa/1` notification protocol configuration.
pub fn pq_grandpa_peers_set_config<B, N>(
    metrics: sc_network::service::NotificationMetrics,
    peer_store_handle: Arc<dyn sc_network::peer_store::PeerStoreProvider>,
) -> (N::NotificationProtocolConfig, Box<dyn NotificationService>)
where
    B: BlockT,
    N: NetworkBackend<B, <B as BlockT>::Hash>,
{
    N::notification_config(
        ProtocolName::from(PQ_GRANDPA_PROTOCOL_NAME),
        Vec::new(),
        MAX_PQ_GRANDPA_NOTIFICATION_SIZE,
        None,
        sc_network::config::SetConfig {
            in_peers: 25,
            out_peers: 25,
            reserved_nodes: Vec::new(),
            non_reserved_mode: sc_network::config::NonReservedPeerMode::Accept,
        },
        metrics,
        peer_store_handle,
    )
}

/// Self-contained finality justification signed by a `> 2/3` supermajority of PQ/rotating
/// GRANDPA validators.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PqGrandpaJustification<H> {
    /// GRANDPA voting round number.
    pub round: RoundNumber,
    /// Active monotonic authority-set ID.
    pub set_id: SetId,
    /// Hash of the finalized target block.
    pub target_hash: H256,
    /// Height of the finalized target block.
    pub target_number: u32,
    /// Supermajority signed precommits (`> 2/3` total weight).
    pub precommits: Vec<SignedPqGrandpaVote<H256, u32>>,
    /// Ancestor headers proving every precommit target descends from `(target_hash, target_number)`.
    pub votes_ancestries: Vec<H>,
}

impl<H> PqGrandpaJustification<H>
where
    H: HeaderT<Hash = H256, Number = u32>,
{
    /// Verify that this justification carries a valid `> 2/3` supermajority of distinct active
    /// authorities for `expected_set_id`, checking membership before any PQ signature verification.
    pub fn verify(
        &self,
        expected_set_id: SetId,
        authorities: &[(GrandpaAuthorityEntry, AuthorityWeight)],
    ) -> Result<(), String> {
        if self.set_id != expected_set_id {
            return Err(format!(
                "PQ GRANDPA justification set_id mismatch: expected {expected_set_id}, got {}",
                self.set_id
            ));
        }
        if authorities.is_empty() {
            return Err("PQ GRANDPA authority set is empty".to_string());
        }
        if self.precommits.len() > MAX_JUSTIFICATION_PRECOMMITS {
            return Err(format!(
                "PQ GRANDPA justification exceeds max precommits ({})",
                MAX_JUSTIFICATION_PRECOMMITS
            ));
        }
        if self.votes_ancestries.len() > MAX_ANCESTRY_HEADERS {
            return Err(format!(
                "PQ GRANDPA justification exceeds max ancestry headers ({})",
                MAX_ANCESTRY_HEADERS
            ));
        }

        let mut auth_map: BTreeMap<AuthorityIdHash, (&GrandpaAuthorityEntry, AuthorityWeight)> =
            BTreeMap::new();
        let mut total_weight: u128 = 0;
        for (entry, weight) in authorities {
            if *weight == 0 {
                return Err("PQ GRANDPA authority has zero voting weight".to_string());
            }
            if auth_map
                .insert(entry.authority_id(), (entry, *weight))
                .is_some()
            {
                return Err("duplicate authority in PQ GRANDPA authority set".to_string());
            }
            total_weight = total_weight.saturating_add(u128::from(*weight));
        }
        let threshold = total_weight
            .saturating_mul(2)
            .checked_div(3)
            .unwrap_or(0)
            .saturating_add(1);

        let mut ancestry_map: BTreeMap<H256, (H256, u32)> = BTreeMap::new();
        for header in &self.votes_ancestries {
            ancestry_map.insert(header.hash(), (*header.parent_hash(), *header.number()));
        }

        let mut seen: BTreeSet<AuthorityIdHash> = BTreeSet::new();
        let mut signed_weight: u128 = 0;

        for pc in &self.precommits {
            if pc.vote.kind != PqGrandpaVoteKind::Precommit {
                return Err("PQ GRANDPA justification contains a non-Precommit vote".to_string());
            }
            if !seen.insert(pc.authority_id) {
                return Err("duplicate authority precommit in PQ GRANDPA justification".to_string());
            }
            // Reject unknown authorities BEFORE performing expensive PQ signature verification.
            let Some((entry, weight)) = auth_map.get(&pc.authority_id) else {
                return Err(format!(
                    "unknown authority 0x{} in PQ GRANDPA justification",
                    hex::encode(pc.authority_id)
                ));
            };
            if !verify_grandpa_vote_entry(entry, self.round, self.set_id, pc) {
                return Err(format!(
                    "invalid PQ GRANDPA precommit signature for 0x{} (profile={:?})",
                    hex::encode(pc.authority_id),
                    pc.profile
                ));
            }
            if !is_descendant_or_eq(
                pc.vote.target_hash,
                pc.vote.target_number,
                self.target_hash,
                self.target_number,
                &ancestry_map,
            ) {
                return Err(format!(
                    "PQ GRANDPA precommit target {:?} (#{}) does not descend from {:?} (#{})",
                    pc.vote.target_hash,
                    pc.vote.target_number,
                    self.target_hash,
                    self.target_number
                ));
            }
            signed_weight = signed_weight.saturating_add(u128::from(*weight));
        }

        if signed_weight < threshold {
            return Err(format!(
                "PQ GRANDPA justification weight {signed_weight} below 2/3 threshold {threshold}"
            ));
        }
        Ok(())
    }
}

fn is_descendant_or_eq(
    mut current_hash: H256,
    mut current_number: u32,
    ancestor_hash: H256,
    ancestor_number: u32,
    ancestry_map: &BTreeMap<H256, (H256, u32)>,
) -> bool {
    if current_hash == ancestor_hash && current_number == ancestor_number {
        return true;
    }
    if current_number <= ancestor_number {
        return false;
    }
    let mut steps = 0usize;
    while current_number > ancestor_number && steps < MAX_ANCESTRY_HEADERS {
        let Some(&(parent_hash, hdr_number)) = ancestry_map.get(&current_hash) else {
            return false;
        };
        if hdr_number != current_number {
            return false;
        }
        let Some(prev_number) = current_number.checked_sub(1) else {
            return false;
        };
        current_hash = parent_hash;
        current_number = prev_number;
        steps = steps.saturating_add(1);
        if current_hash == ancestor_hash && current_number == ancestor_number {
            return true;
        }
    }
    false
}

/// Wire gossip messages exchanged over `/bittensor/pq-grandpa/1`.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum PqGrandpaMessage<H> {
    /// Signed prevote for `(round, set_id)`.
    Prevote {
        /// Voting round number.
        round: RoundNumber,
        /// Authority set identifier.
        set_id: SetId,
        /// Signed PQ/rotating prevote.
        vote: SignedPqGrandpaVote<H256, u32>,
    },
    /// Signed precommit for `(round, set_id)`.
    Precommit {
        /// Voting round number.
        round: RoundNumber,
        /// Authority set identifier.
        set_id: SetId,
        /// Signed PQ/rotating precommit.
        vote: SignedPqGrandpaVote<H256, u32>,
    },
    /// Complete supermajority finality commit.
    Commit(PqGrandpaJustification<H>),
    /// Request the latest known commit justification for `(round, set_id)`.
    CatchUpRequest {
        /// Requested minimum round.
        round: RoundNumber,
        /// Authority set identifier.
        set_id: SetId,
    },
    /// Response to a catch-up request carrying a verified justification.
    CatchUpResponse(PqGrandpaJustification<H>),
    /// Authenticated round-change vote (`PrimaryPropose` for `round = current_round + 1`)
    /// broadcast on local round timeout so `> 2/3` authorities can advance rounds safely
    /// in lockstep without discarding cross-round locks or requiring a prior commit.
    RoundChange {
        /// Proposed next round number.
        round: RoundNumber,
        /// Authority set identifier.
        set_id: SetId,
        /// Signed PQ/rotating `PrimaryPropose` vote for `(round, set_id)`.
        vote: SignedPqGrandpaVote<H256, u32>,
    },
}

/// Outcome of feeding a peer or local vote into [`PqGrandpaVoterState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoteIngestOutcome {
    /// Vote verified and recorded for the current round.
    Accepted,
    /// Identical vote was already recorded.
    Duplicate,
    /// Vote belonged to a different round/set or failed authorization/signature checks.
    Rejected(String),
    /// Authority signed two conflicting votes in the same `(set_id, round, stage)`.
    Equivocation(PqGrandpaEquivocationProof<H256, u32>),
}

/// Deterministic two-phase BFT round state machine for PQ/rotating GRANDPA finality,
/// with `O(|authorities|)`-bounded authenticated cross-round synchronization (`f + 1`
/// active-round catch-up and `> 2/3` quorum round-change) capable of bridging arbitrary
/// round gaps without a pre-existing commit.
pub struct PqGrandpaVoterState {
    set_id: SetId,
    round: RoundNumber,
    authorities: Vec<(GrandpaAuthorityEntry, AuthorityWeight)>,
    authority_map: BTreeMap<AuthorityIdHash, (GrandpaAuthorityEntry, AuthorityWeight)>,
    threshold: u128,
    f_plus_one_threshold: u128,
    prevotes: BTreeMap<AuthorityIdHash, SignedPqGrandpaVote<H256, u32>>,
    precommits: BTreeMap<AuthorityIdHash, SignedPqGrandpaVote<H256, u32>>,
    highest_active_round_by_auth: BTreeMap<AuthorityIdHash, RoundNumber>,
    highest_round_change_by_auth: BTreeMap<AuthorityIdHash, RoundNumber>,
    latest_future_prevotes:
        BTreeMap<AuthorityIdHash, (RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
    latest_future_precommits:
        BTreeMap<AuthorityIdHash, (RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
}

impl PqGrandpaVoterState {
    /// Initialize a new voting round for `(set_id, round, authorities)`.
    pub fn new(
        set_id: SetId,
        round: RoundNumber,
        authorities: Vec<(GrandpaAuthorityEntry, AuthorityWeight)>,
    ) -> Result<Self, String> {
        if authorities.is_empty() {
            return Err("cannot start PQ GRANDPA round with empty authorities".to_string());
        }
        let mut authority_map = BTreeMap::new();
        let mut total_weight: u128 = 0;
        for (entry, weight) in &authorities {
            if *weight == 0 {
                return Err("PQ GRANDPA authority has zero weight".to_string());
            }
            if authority_map
                .insert(entry.authority_id(), (entry.clone(), *weight))
                .is_some()
            {
                return Err("duplicate authority in PQ GRANDPA round".to_string());
            }
            total_weight = total_weight.saturating_add(u128::from(*weight));
        }
        let threshold = total_weight
            .saturating_mul(2)
            .checked_div(3)
            .unwrap_or(0)
            .saturating_add(1);
        let f_plus_one_threshold = total_weight.checked_div(3).unwrap_or(0).saturating_add(1);
        Ok(Self {
            set_id,
            round,
            authorities,
            authority_map,
            threshold,
            f_plus_one_threshold,
            prevotes: BTreeMap::new(),
            precommits: BTreeMap::new(),
            highest_active_round_by_auth: BTreeMap::new(),
            highest_round_change_by_auth: BTreeMap::new(),
            latest_future_prevotes: BTreeMap::new(),
            latest_future_precommits: BTreeMap::new(),
        })
    }

    /// Active authority set ID.
    pub fn set_id(&self) -> SetId {
        self.set_id
    }

    /// Active round number.
    pub fn round(&self) -> RoundNumber {
        self.round
    }

    /// Active authority entries and weights.
    pub fn authorities(&self) -> &[(GrandpaAuthorityEntry, AuthorityWeight)] {
        &self.authorities
    }

    /// Supermajority threshold weight (`floor(2W/3) + 1`).
    #[cfg(test)]
    pub fn threshold(&self) -> u128 {
        self.threshold
    }

    /// Honest-minority threshold weight (`floor(W/3) + 1`, strictly `> f`).
    #[cfg(test)]
    pub fn f_plus_one_threshold(&self) -> u128 {
        self.f_plus_one_threshold
    }

    /// Return bounded, verified active votes (`(round, signed_vote)`) held for `self.round` and
    /// any higher rounds (at most `2 * |authorities|` entries) to answer peer `CatchUpRequest`
    /// messages even before a commit exists and across arbitrary round gaps.
    pub fn catch_up_active_votes(
        &self,
        min_round_exclusive: RoundNumber,
    ) -> Vec<(RoundNumber, SignedPqGrandpaVote<H256, u32>)> {
        let mut out = Vec::new();
        let cap = MAX_JUSTIFICATION_PRECOMMITS.saturating_mul(2);
        if self.round > min_round_exclusive {
            for v in self.prevotes.values() {
                if out.len() >= cap {
                    return out;
                }
                out.push((self.round, v.clone()));
            }
            for v in self.precommits.values() {
                if out.len() >= cap {
                    return out;
                }
                out.push((self.round, v.clone()));
            }
        }
        for (r, v) in self.latest_future_prevotes.values() {
            if *r > min_round_exclusive && out.len() < cap {
                out.push((*r, v.clone()));
            }
        }
        for (r, v) in self.latest_future_precommits.values() {
            if *r > min_round_exclusive && out.len() < cap {
                out.push((*r, v.clone()));
            }
        }
        out
    }

    /// Advance to `next_round` under the same authority set, replaying any previously verified
    /// buffered `Prevote` / `Precommit` messages for `next_round` and returning any detected
    /// equivocations.
    pub fn advance_round(
        &mut self,
        next_round: RoundNumber,
    ) -> Vec<PqGrandpaEquivocationProof<H256, u32>> {
        self.round = next_round;
        self.prevotes.clear();
        self.precommits.clear();
        self.highest_active_round_by_auth
            .retain(|_, r| *r > next_round);
        self.highest_round_change_by_auth
            .retain(|_, r| *r > next_round);

        let mut replayed = Vec::new();
        self.latest_future_prevotes.retain(|_, (r, v)| {
            if *r == next_round {
                replayed.push(v.clone());
                false
            } else {
                *r > next_round
            }
        });
        self.latest_future_precommits.retain(|_, (r, v)| {
            if *r == next_round {
                replayed.push(v.clone());
                false
            } else {
                *r > next_round
            }
        });

        let mut equivocations = Vec::new();
        for signed in replayed {
            if let VoteIngestOutcome::Equivocation(proof) =
                self.ingest_vote(next_round, self.set_id, signed)
            {
                equivocations.push(proof);
            }
        }
        equivocations
    }

    /// Verify and record an authenticated future-round `Prevote`, `Precommit`, or
    /// `PrimaryPropose` (`RoundChange`) vote for ANY `round > self.round`.
    ///
    /// Memory is strictly `O(|authorities|)` regardless of round gap (at most one latest verified
    /// `Prevote` and one latest verified `Precommit` per authority), allowing resumed validators
    /// arbitrarily far behind to recover quorum before any commit exists while rejecting stale or
    /// unauthorized votes before PQ signature verification.
    ///
    /// Returns `Some(target_round)` when authenticated peer evidence justifies synchronizing
    /// immediately to `target_round > self.round`:
    /// - Either cumulative weight of authorities actively voting (`Prevote`/`Precommit`) in
    ///   rounds `>= target_round` reaches `f + 1` (`> 1/3`, guaranteeing at least one honest
    ///   authority is already at `>= target_round`), OR
    /// - Cumulative weight of authorities proposing/voting in rounds `>= target_round`
    ///   (including `PrimaryPropose` timeout votes) reaches `> 2/3` (`threshold`).
    pub fn observe_future_vote(
        &mut self,
        round: RoundNumber,
        set_id: SetId,
        signed: SignedPqGrandpaVote<H256, u32>,
    ) -> Option<RoundNumber> {
        if set_id != self.set_id || round <= self.round {
            return None;
        }
        let auth_id = signed.authority_id;
        // Membership check and monotonicity filter strictly precede PQ signature verification.
        let (entry, _weight) = self.authority_map.get(&auth_id)?;
        let already_at_or_above = match signed.vote.kind {
            PqGrandpaVoteKind::Prevote => self
                .latest_future_prevotes
                .get(&auth_id)
                .is_some_and(|(r, _)| *r >= round),
            PqGrandpaVoteKind::Precommit => self
                .latest_future_precommits
                .get(&auth_id)
                .is_some_and(|(r, _)| *r >= round),
            PqGrandpaVoteKind::PrimaryPropose => self
                .highest_round_change_by_auth
                .get(&auth_id)
                .is_some_and(|r| *r >= round),
        };
        if already_at_or_above {
            return None;
        }
        if !verify_grandpa_vote_entry(entry, round, set_id, &signed) {
            return None;
        }

        let rc_entry = self
            .highest_round_change_by_auth
            .entry(auth_id)
            .or_insert(0);
        if round > *rc_entry {
            *rc_entry = round;
        }

        match signed.vote.kind {
            PqGrandpaVoteKind::Prevote => {
                let act_entry = self
                    .highest_active_round_by_auth
                    .entry(auth_id)
                    .or_insert(0);
                if round > *act_entry {
                    *act_entry = round;
                }
                self.latest_future_prevotes.insert(auth_id, (round, signed));
            }
            PqGrandpaVoteKind::Precommit => {
                let act_entry = self
                    .highest_active_round_by_auth
                    .entry(auth_id)
                    .or_insert(0);
                if round > *act_entry {
                    *act_entry = round;
                }
                self.latest_future_precommits
                    .insert(auth_id, (round, signed));
            }
            PqGrandpaVoteKind::PrimaryPropose => {}
        }

        self.authenticated_sync_round()
    }

    /// Compute the highest round `r* > self.round` justified by either:
    /// 1. `>= f + 1` (`> 1/3`) verified active-vote weight (`Prevote`/`Precommit`) at `>= r*`, or
    /// 2. `>= 2f + 1` (`> 2/3`) verified round-change/vote weight at `>= r*`.
    pub fn authenticated_sync_round(&self) -> Option<RoundNumber> {
        let active_target = cumulative_round_at_threshold(
            &self.highest_active_round_by_auth,
            &self.authority_map,
            self.round,
            self.f_plus_one_threshold,
        );
        let quorum_target = cumulative_round_at_threshold(
            &self.highest_round_change_by_auth,
            &self.authority_map,
            self.round,
            self.threshold,
        );
        active_target.max(quorum_target)
    }

    /// Ingest a signed prevote or precommit, validating membership before PQ verification
    /// and emitting an equivocation proof on conflicting double-votes.
    pub fn ingest_vote(
        &mut self,
        round: RoundNumber,
        set_id: SetId,
        signed: SignedPqGrandpaVote<H256, u32>,
    ) -> VoteIngestOutcome {
        if set_id != self.set_id {
            return VoteIngestOutcome::Rejected(format!(
                "set_id mismatch: expected {}, got {set_id}",
                self.set_id
            ));
        }
        if round != self.round {
            return VoteIngestOutcome::Rejected(format!(
                "round mismatch: expected {}, got {round}",
                self.round
            ));
        }
        // Membership check strictly precedes PQ signature verification (DoS resistance).
        let Some((entry, _weight)) = self.authority_map.get(&signed.authority_id) else {
            return VoteIngestOutcome::Rejected(format!(
                "non-member authority 0x{}",
                hex::encode(signed.authority_id)
            ));
        };

        let bucket = match signed.vote.kind {
            PqGrandpaVoteKind::Prevote => &mut self.prevotes,
            PqGrandpaVoteKind::Precommit => &mut self.precommits,
            PqGrandpaVoteKind::PrimaryPropose => {
                return VoteIngestOutcome::Rejected(
                    "PrimaryPropose is not tallied as a prevote/precommit".to_string(),
                );
            }
        };

        if let Some(existing) = bucket.get(&signed.authority_id) {
            if existing.vote == signed.vote {
                return VoteIngestOutcome::Duplicate;
            }
            // Verify signature of conflicting vote before raising equivocation proof.
            if !verify_grandpa_vote_entry(entry, round, set_id, &signed) {
                return VoteIngestOutcome::Rejected(
                    "invalid conflicting vote signature".to_string(),
                );
            }
            return VoteIngestOutcome::Equivocation(PqGrandpaEquivocationProof {
                set_id,
                round,
                authority_id: signed.authority_id,
                profile: signed.profile,
                generation: signed.generation,
                revealed_public_key: signed.revealed_public_key,
                first_vote: existing.vote,
                first_signature: existing.signature.clone(),
                second_vote: signed.vote,
                second_signature: signed.signature,
            });
        }

        if !verify_grandpa_vote_entry(entry, round, set_id, &signed) {
            return VoteIngestOutcome::Rejected(format!(
                "invalid PQ GRANDPA signature for 0x{}",
                hex::encode(signed.authority_id)
            ));
        }
        bucket.insert(signed.authority_id, signed);
        VoteIngestOutcome::Accepted
    }

    /// Return the target `(hash, number)` backed by strict `> 2/3` prevote weight, if reached.
    #[cfg(test)]
    pub fn supermajority_prevote_target(&self) -> Option<(H256, u32)> {
        self.supermajority_prevote_target_with_ancestry(|_| None)
    }

    /// Return the highest-numbered block `(hash, number)` whose subtree has strict `> 2/3`
    /// prevote weight using `parent_of(hash) -> Option<(parent_hash, parent_number)>`.
    pub fn supermajority_prevote_target_with_ancestry<F>(&self, parent_of: F) -> Option<(H256, u32)>
    where
        F: Fn(H256) -> Option<(H256, u32)>,
    {
        supermajority_target_with_ancestry(
            &self.prevotes,
            &self.authority_map,
            self.threshold,
            parent_of,
        )
    }

    /// Return the target `(hash, number)` backed by strict `> 2/3` precommit weight, if reached.
    #[cfg(test)]
    pub fn supermajority_precommit_target(&self) -> Option<(H256, u32)> {
        self.supermajority_precommit_target_with_ancestry(|_| None)
    }

    /// Return the highest-numbered block `(hash, number)` whose subtree has strict `> 2/3`
    /// precommit weight using `parent_of(hash) -> Option<(parent_hash, parent_number)>`.
    pub fn supermajority_precommit_target_with_ancestry<F>(
        &self,
        parent_of: F,
    ) -> Option<(H256, u32)>
    where
        F: Fn(H256) -> Option<(H256, u32)>,
    {
        supermajority_target_with_ancestry(
            &self.precommits,
            &self.authority_map,
            self.threshold,
            parent_of,
        )
    }

    /// Build and self-verify a [`PqGrandpaJustification`] once `> 2/3` precommits converge.
    #[cfg(test)]
    pub fn try_build_justification<H>(
        &self,
        ancestries: Vec<H>,
    ) -> Option<PqGrandpaJustification<H>>
    where
        H: HeaderT<Hash = H256, Number = u32>,
    {
        let (target_hash, target_number) = self.supermajority_precommit_target()?;
        let precommits: Vec<_> = self
            .precommits
            .values()
            .filter(|pc| {
                pc.vote.kind == PqGrandpaVoteKind::Precommit
                    && pc.vote.target_hash == target_hash
                    && pc.vote.target_number == target_number
            })
            .cloned()
            .collect();
        let justification = PqGrandpaJustification {
            round: self.round,
            set_id: self.set_id,
            target_hash,
            target_number,
            precommits,
            votes_ancestries: ancestries,
        };
        if justification.verify(self.set_id, &self.authorities).is_ok() {
            Some(justification)
        } else {
            None
        }
    }

    /// Build and self-verify a [`PqGrandpaJustification`] once `> 2/3` precommits converge on
    /// a common ancestor via GHOST aggregation, collecting all required `votes_ancestries` headers.
    pub fn try_build_justification_with_ancestry<H, F>(
        &self,
        header_of: F,
    ) -> Option<PqGrandpaJustification<H>>
    where
        H: HeaderT<Hash = H256, Number = u32>,
        F: Fn(H256) -> Option<H>,
    {
        let (target_hash, target_number) =
            self.supermajority_precommit_target_with_ancestry(|h| {
                header_of(h).and_then(|hdr| {
                    hdr.number()
                        .checked_sub(1)
                        .map(|parent_num| (*hdr.parent_hash(), parent_num))
                })
            })?;

        let mut precommits = Vec::new();
        let mut ancestry_map: BTreeMap<H256, H> = BTreeMap::new();

        for pc in self.precommits.values() {
            if pc.vote.kind != PqGrandpaVoteKind::Precommit {
                continue;
            }
            if pc.vote.target_hash == target_hash && pc.vote.target_number == target_number {
                precommits.push(pc.clone());
                continue;
            }
            if pc.vote.target_number <= target_number {
                continue;
            }

            let mut chain: Vec<(H256, H)> = Vec::new();
            let mut cur_hash = pc.vote.target_hash;
            let mut cur_num = pc.vote.target_number;
            let mut reached = false;
            let mut steps = 0usize;

            while cur_num > target_number && steps < MAX_ANCESTRY_HEADERS {
                let Some(hdr) = header_of(cur_hash) else {
                    break;
                };
                if *hdr.number() != cur_num {
                    break;
                }
                let parent_hash = *hdr.parent_hash();
                let Some(parent_num) = cur_num.checked_sub(1) else {
                    break;
                };
                chain.push((cur_hash, hdr));
                cur_hash = parent_hash;
                cur_num = parent_num;
                steps = steps.saturating_add(1);
                if cur_hash == target_hash && cur_num == target_number {
                    reached = true;
                    break;
                }
            }

            if reached {
                precommits.push(pc.clone());
                for (h, hdr) in chain {
                    ancestry_map.entry(h).or_insert(hdr);
                }
            }
        }

        if ancestry_map.len() > MAX_ANCESTRY_HEADERS {
            return None;
        }
        let justification = PqGrandpaJustification {
            round: self.round,
            set_id: self.set_id,
            target_hash,
            target_number,
            precommits,
            votes_ancestries: ancestry_map.into_values().collect(),
        };
        if justification.verify(self.set_id, &self.authorities).is_ok() {
            Some(justification)
        } else {
            None
        }
    }
}

fn supermajority_target_with_ancestry<F>(
    votes: &BTreeMap<AuthorityIdHash, SignedPqGrandpaVote<H256, u32>>,
    authority_map: &BTreeMap<AuthorityIdHash, (GrandpaAuthorityEntry, AuthorityWeight)>,
    threshold: u128,
    parent_of: F,
) -> Option<(H256, u32)>
where
    F: Fn(H256) -> Option<(H256, u32)>,
{
    let mut tallies: BTreeMap<(u32, H256), u128> = BTreeMap::new();
    for (auth_id, signed) in votes {
        let Some((_, weight)) = authority_map.get(auth_id) else {
            continue;
        };
        let w = u128::from(*weight);
        let mut cur_hash = signed.vote.target_hash;
        let mut cur_num = signed.vote.target_number;
        let mut steps = 0usize;
        loop {
            let entry = tallies.entry((cur_num, cur_hash)).or_insert(0);
            *entry = entry.saturating_add(w);
            if steps >= MAX_ANCESTRY_HEADERS {
                break;
            }
            let Some((parent_hash, parent_num)) = parent_of(cur_hash) else {
                break;
            };
            if parent_num.saturating_add(1) != cur_num {
                break;
            }
            cur_hash = parent_hash;
            cur_num = parent_num;
            steps = steps.saturating_add(1);
        }
    }
    tallies.into_iter().rev().find_map(|((num, hash), weight)| {
        if weight >= threshold {
            Some((hash, num))
        } else {
            None
        }
    })
}

fn cumulative_round_at_threshold(
    highest_by_auth: &BTreeMap<AuthorityIdHash, RoundNumber>,
    authority_map: &BTreeMap<AuthorityIdHash, (GrandpaAuthorityEntry, AuthorityWeight)>,
    current_round: RoundNumber,
    threshold: u128,
) -> Option<RoundNumber> {
    let mut weight_by_round: BTreeMap<RoundNumber, u128> = BTreeMap::new();
    for (auth_id, &r) in highest_by_auth {
        if r <= current_round {
            continue;
        }
        if let Some((_, weight)) = authority_map.get(auth_id) {
            let entry = weight_by_round.entry(r).or_insert(0);
            *entry = entry.saturating_add(u128::from(*weight));
        }
    }
    let mut cumulative: u128 = 0;
    for (r, w) in weight_by_round.into_iter().rev() {
        cumulative = cumulative.saturating_add(w);
        if cumulative >= threshold {
            return Some(r);
        }
    }
    None
}

/// Check whether `(candidate_hash, candidate_number)` equals or descends from
/// `(ancestor_hash, ancestor_number)` using `parent_of(hash) -> Option<(parent_hash, parent_number)>`.
pub fn is_chain_descendant_or_eq<F>(
    mut current_hash: H256,
    mut current_number: u32,
    ancestor_hash: H256,
    ancestor_number: u32,
    parent_of: F,
) -> bool
where
    F: Fn(H256) -> Option<(H256, u32)>,
{
    if current_hash == ancestor_hash && current_number == ancestor_number {
        return true;
    }
    if current_number <= ancestor_number {
        return false;
    }
    let mut steps = 0usize;
    while current_number > ancestor_number && steps < MAX_ANCESTRY_HEADERS {
        let Some((parent_hash, parent_number)) = parent_of(current_hash) else {
            return false;
        };
        if parent_number.saturating_add(1) != current_number {
            return false;
        }
        current_hash = parent_hash;
        current_number = parent_number;
        steps = steps.saturating_add(1);
        if current_hash == ancestor_hash && current_number == ancestor_number {
            return true;
        }
    }
    false
}

/// Persisted cross-round BFT lock recorded atomically in `AuxStore` before broadcasting any
/// precommit. Prevents signing a prevote or precommit for a conflicting fork in a later round
/// unless unlocked by a verified `> 2/3` prevote quorum certificate in a strictly higher round.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct VoterLock {
    /// Round in which the validator locked on `(target_hash, target_number)`.
    pub round: RoundNumber,
    /// Locked block hash.
    pub target_hash: H256,
    /// Locked block number.
    pub target_number: u32,
}

/// Enforce cross-round BFT lock when choosing a prevote target: if locked on `lock`, only vote
/// on `candidate` when it equals or descends from `lock`; otherwise vote on `lock` itself.
pub fn select_safe_prevote_target<F>(
    candidate: (H256, u32),
    lock: Option<&VoterLock>,
    parent_of: F,
) -> (H256, u32)
where
    F: Fn(H256) -> Option<(H256, u32)>,
{
    let Some(lock) = lock else {
        return candidate;
    };
    if is_chain_descendant_or_eq(
        candidate.0,
        candidate.1,
        lock.target_hash,
        lock.target_number,
        parent_of,
    ) {
        candidate
    } else {
        (lock.target_hash, lock.target_number)
    }
}

/// Compute the next persisted [`VoterLock`] when precommitting on `pv_target` in `current_round`
/// (backed by a verified `> 2/3` prevote quorum in `current_round`):
/// - No existing lock -> lock on `(current_round, pv_target)`.
/// - `pv_target` equals or descends from `lock` -> strengthen/maintain lock at
///   `(current_round.max(lock.round), pv_target)`.
/// - `lock` strictly descends from `pv_target` (ancestor quorum!) -> **preserve `lock` unchanged**
///   so an ancestor quorum (and subsequent finalization of the ancestor) can NEVER weaken or clear
///   protection for a locked descendant that may already have a delayed commit elsewhere.
/// - `pv_target` is strictly disjoint from `lock`:
///   - Permitted ONLY when `current_round > lock.round` (a verified `> 2/3` prevote quorum on a
///     disjoint fork in a strictly higher round cannot form if `>= 1/3` honest validators stayed
///     locked on `lock`'s branch), updating the lock to `(current_round, pv_target)`.
///   - Forbidden when `current_round <= lock.round` -> returns `None`.
pub fn next_lock_for_precommit<F>(
    current_round: RoundNumber,
    pv_target: (H256, u32),
    current_lock: Option<&VoterLock>,
    parent_of: F,
) -> Option<VoterLock>
where
    F: Fn(H256) -> Option<(H256, u32)>,
{
    let Some(lock) = current_lock else {
        return Some(VoterLock {
            round: current_round,
            target_hash: pv_target.0,
            target_number: pv_target.1,
        });
    };
    if is_chain_descendant_or_eq(
        pv_target.0,
        pv_target.1,
        lock.target_hash,
        lock.target_number,
        &parent_of,
    ) {
        return Some(VoterLock {
            round: current_round.max(lock.round),
            target_hash: pv_target.0,
            target_number: pv_target.1,
        });
    }
    if is_chain_descendant_or_eq(
        lock.target_hash,
        lock.target_number,
        pv_target.0,
        pv_target.1,
        &parent_of,
    ) {
        // Ancestor quorum: precommitting on the common ancestor is safe ONLY if the stronger
        // descendant lock stays completely intact.
        return Some(lock.clone());
    }
    // Strictly disjoint fork: only a verified >2/3 prevote quorum in a strictly higher round
    // can safely unlock and move to the disjoint branch.
    if current_round > lock.round {
        Some(VoterLock {
            round: current_round,
            target_hash: pv_target.0,
            target_number: pv_target.1,
        })
    } else {
        None
    }
}

/// Durable write-ahead log persisted to `AuxStore` before broadcasting any local
/// PQ GRANDPA prevote, precommit, or round-change vote, preventing restart-induced
/// equivocation and preserving cross-round BFT locks across restarts.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PersistedVoterState {
    /// Active authority set ID.
    pub set_id: SetId,
    /// Active voting round within `set_id`.
    pub round: RoundNumber,
    /// Cross-round BFT lock (persisted atomically before any precommit is broadcast).
    pub lock: Option<VoterLock>,
    /// Local prevotes durably persisted for `(set_id, round)`.
    pub own_prevotes: Vec<SignedPqGrandpaVote<H256, u32>>,
    /// Local precommits durably persisted for `(set_id, round)`.
    pub own_precommits: Vec<SignedPqGrandpaVote<H256, u32>>,
    /// Local `PrimaryPropose` round-change votes durably persisted for `(set_id, round + 1)`.
    pub own_round_changes: Vec<SignedPqGrandpaVote<H256, u32>>,
}

impl PersistedVoterState {
    /// Create a fresh persisted voter record for `(set_id, round)`.
    pub fn new(set_id: SetId, round: RoundNumber) -> Self {
        Self {
            set_id,
            round,
            lock: None,
            own_prevotes: Vec::new(),
            own_precommits: Vec::new(),
            own_round_changes: Vec::new(),
        }
    }

    /// Build a candidate WAL for `next_round > self.round` that preserves any active `VoterLock`.
    pub fn advance_to_round(&self, next_round: RoundNumber) -> Self {
        Self {
            set_id: self.set_id,
            round: next_round,
            lock: self.lock.clone(),
            own_prevotes: Vec::new(),
            own_precommits: Vec::new(),
            own_round_changes: Vec::new(),
        }
    }

    /// Load the last persisted voter WAL from `AuxStore`.
    ///
    /// Fails closed (returns `Err`) on any `AuxStore` read error or SCALE decode error so a
    /// corrupted or unreadable WAL can never silently reset round/lock state and cause
    /// double-signing.
    pub fn load<C: AuxStore>(client: &C) -> Result<Option<Self>, String> {
        let maybe_bytes = client
            .get_aux(PQ_GRANDPA_WAL_KEY)
            .map_err(|e| format!("failed to read PQ GRANDPA WAL from AuxStore: {e}"))?;
        match maybe_bytes {
            None => Ok(None),
            Some(bytes) => Self::decode(&mut &bytes[..])
                .map(Some)
                .map_err(|e| format!("corrupt PQ GRANDPA WAL in AuxStore: {e}")),
        }
    }

    /// Atomically persist this voter WAL into `AuxStore`.
    pub fn save<C: AuxStore>(&self, client: &C) -> Result<(), String> {
        let encoded = self.encode();
        client
            .insert_aux(&[(PQ_GRANDPA_WAL_KEY, encoded.as_slice())], &[])
            .map_err(|e| format!("failed to persist PQ GRANDPA WAL: {e}"))
    }

    /// Look up an already-persisted local vote for `(kind, authority_id)` in this `(set_id, round)`.
    pub fn find_own_vote(
        &self,
        kind: PqGrandpaVoteKind,
        authority_id: &AuthorityIdHash,
    ) -> Option<&SignedPqGrandpaVote<H256, u32>> {
        let list = match kind {
            PqGrandpaVoteKind::Prevote => &self.own_prevotes,
            PqGrandpaVoteKind::Precommit => &self.own_precommits,
            PqGrandpaVoteKind::PrimaryPropose => &self.own_round_changes,
        };
        list.iter().find(|v| &v.authority_id == authority_id)
    }

    /// Record a newly signed local vote on a candidate WAL if none exists yet for `(kind, authority_id)`.
    /// If a vote was already persisted, returns the original persisted vote without overwriting it.
    pub fn record_own_vote(
        &mut self,
        vote: SignedPqGrandpaVote<H256, u32>,
    ) -> Result<SignedPqGrandpaVote<H256, u32>, String> {
        let list = match vote.vote.kind {
            PqGrandpaVoteKind::Prevote => &mut self.own_prevotes,
            PqGrandpaVoteKind::Precommit => &mut self.own_precommits,
            PqGrandpaVoteKind::PrimaryPropose => &mut self.own_round_changes,
        };
        if let Some(existing) = list.iter().find(|v| v.authority_id == vote.authority_id) {
            return Ok(existing.clone());
        }
        list.push(vote.clone());
        Ok(vote)
    }

    /// Transactionally persist `vote` (and optional `new_lock`) to `AuxStore` BEFORE mutating
    /// `self` in memory. If `AuxStore::insert_aux` fails, `self` remains completely untouched
    /// so no unpersisted vote can ever be cached or broadcast on a subsequent tick.
    pub fn persist_vote_atomically<C: AuxStore>(
        &mut self,
        client: &C,
        vote: SignedPqGrandpaVote<H256, u32>,
        new_lock: Option<VoterLock>,
    ) -> Result<SignedPqGrandpaVote<H256, u32>, String> {
        if let Some(existing) = self.find_own_vote(vote.vote.kind, &vote.authority_id) {
            return Ok(existing.clone());
        }
        let mut candidate = self.clone();
        if let Some(lock) = new_lock {
            candidate.lock = Some(lock);
        }
        let recorded = candidate.record_own_vote(vote)?;
        candidate.save(client)?;
        *self = candidate;
        Ok(recorded)
    }
}

/// One authority-set transition step in a unified mixed/PQ warp-sync proof.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PqWarpSyncFragment<H> {
    /// Block header emitting `PqGrandpaConsensusLog::ScheduledChange` (or the final tip header).
    pub header: H,
    /// Supermajority unified GRANDPA justification finalizing `header`.
    pub justification: PqGrandpaJustification<H>,
    /// Full authority entries for the newly scheduled set (only required when `header` schedules a change).
    pub next_authorities: Option<Vec<(GrandpaAuthorityEntry, AuthorityWeight)>>,
}

/// Complete chained proof from a trusted unified GRANDPA checkpoint to a finalized tip.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PqWarpSyncProof<H> {
    /// Ordered transition fragments.
    pub fragments: Vec<PqWarpSyncFragment<H>>,
    /// Whether this proof terminates at the finalized tip.
    pub is_finished: bool,
}

/// Verify a chained [`PqWarpSyncProof`] starting from a trusted checkpoint `(set_id, authorities)`.
///
/// Honors `ScheduledChange::delay` / `ForcedChange::delay`: when `delay == 0`, the new set
/// enacts immediately after the scheduling block is finalized by the old set; when `delay > 0`,
/// the old set remains active until a fragment finalizes the exact enactment block
/// `scheduled_number + delay`, after which the new set takes over.
///
/// Returns `(final_set_id, final_authorities, finalized_header)`.
pub fn verify_pq_warp_sync_proof<H>(
    initial_set_id: SetId,
    initial_authorities: &[(GrandpaAuthorityEntry, AuthorityWeight)],
    proof: &PqWarpSyncProof<H>,
) -> Result<(SetId, Vec<(GrandpaAuthorityEntry, AuthorityWeight)>, H), String>
where
    H: HeaderT<Hash = H256, Number = u32>,
{
    if proof.fragments.is_empty() {
        return Err("PQ warp sync proof contains no fragments".to_string());
    }

    let mut current_set_id = initial_set_id;
    let mut current_authorities = initial_authorities.to_vec();
    let mut pending_change: Option<(u32, SetId, Vec<(GrandpaAuthorityEntry, AuthorityWeight)>)> =
        None;
    let mut prev_number: Option<u32> = None;
    let mut last_header: Option<H> = None;

    for (idx, fragment) in proof.fragments.iter().enumerate() {
        let header_hash = fragment.header.hash();
        let header_number = *fragment.header.number();

        if let Some(prev) = prev_number
            && header_number <= prev
        {
            return Err(format!(
                "warp sync fragment {idx} block number {header_number} is not strictly greater than previous {prev}"
            ));
        }
        if let Some((enact_at, _, _)) = pending_change
            && header_number > enact_at
        {
            return Err(format!(
                "warp sync fragment {idx} skipped pending authority-set enactment block #{enact_at} (got #{header_number})"
            ));
        }

        if fragment.justification.target_hash != header_hash
            || fragment.justification.target_number != header_number
        {
            return Err(format!(
                "warp sync fragment {idx} justification target does not match header"
            ));
        }

        fragment
            .justification
            .verify(current_set_id, &current_authorities)
            .map_err(|e| format!("warp sync fragment {idx} justification invalid: {e}"))?;

        let scheduled = find_pq_grandpa_scheduled_change(fragment.header.digest());
        if let Some((next_set_id, digest_list, expected_root, delay)) = scheduled {
            if pending_change.is_some() {
                return Err(format!(
                    "warp sync fragment {idx} scheduled overlapping authority change before prior pending change enacted"
                ));
            }
            let expected_next_set = current_set_id
                .checked_add(1)
                .ok_or_else(|| "set_id overflow during warp sync".to_string())?;
            if next_set_id != expected_next_set {
                return Err(format!(
                    "warp sync fragment {idx} non-monotonic set_id: expected {expected_next_set}, got {next_set_id}"
                ));
            }
            let Some(next_auths) = &fragment.next_authorities else {
                return Err(format!(
                    "warp sync fragment {idx} scheduled set_id {next_set_id} without authority entries"
                ));
            };
            if next_auths.len() != digest_list.len() {
                return Err(format!(
                    "warp sync fragment {idx} next_authorities length mismatch"
                ));
            }
            for ((entry, weight), (digest_id, digest_weight)) in
                next_auths.iter().zip(digest_list.iter())
            {
                if entry.authority_id() != *digest_id || *weight != *digest_weight {
                    return Err(format!(
                        "warp sync fragment {idx} authority list does not match header digest"
                    ));
                }
            }
            let computed_root = authority_set_entry_root(next_auths);
            if computed_root != expected_root {
                return Err(format!(
                    "warp sync fragment {idx} pk_merkle_root mismatch: expected 0x{}, got 0x{}",
                    hex::encode(expected_root),
                    hex::encode(computed_root)
                ));
            }
            let enact_at = header_number
                .checked_add(delay)
                .ok_or_else(|| "warp sync enactment block number overflow".to_string())?;
            if delay == 0 {
                current_set_id = next_set_id;
                current_authorities = next_auths.clone();
            } else {
                pending_change = Some((enact_at, next_set_id, next_auths.clone()));
            }
        } else if fragment.next_authorities.is_some() {
            return Err(format!(
                "warp sync fragment {idx} supplied next_authorities without ScheduledChange digest"
            ));
        }

        if let Some((enact_at, next_set_id, next_auths)) = pending_change.as_ref()
            && header_number == *enact_at
        {
            current_set_id = *next_set_id;
            current_authorities = next_auths.clone();
            pending_change = None;
        }

        prev_number = Some(header_number);
        last_header = Some(fragment.header.clone());
    }

    let final_header = last_header.ok_or_else(|| "missing final warp sync header".to_string())?;
    Ok((current_set_id, current_authorities, final_header))
}

/// Extract a `PqGrandpaConsensusLog` authority-set change digest from a block header, if present.
///
/// Returns `(next_set_id, next_authorities, pk_merkle_root, delay)`.
pub fn find_pq_grandpa_scheduled_change(
    digest: &sp_runtime::Digest,
) -> Option<(
    SetId,
    Vec<(AuthorityIdHash, AuthorityWeight)>,
    [u8; 32],
    u32,
)> {
    digest.logs().iter().find_map(|item| match item {
        DigestItem::Consensus(engine_id, data) if *engine_id == PQ_GRANDPA_ENGINE_ID => {
            match PqGrandpaConsensusLog::decode(&mut &data[..]).ok()? {
                PqGrandpaConsensusLog::ScheduledChange {
                    set_id,
                    next_authorities,
                    pk_merkle_root,
                    delay,
                }
                | PqGrandpaConsensusLog::ForcedChange {
                    set_id,
                    next_authorities,
                    pk_merkle_root,
                    delay,
                    ..
                } => Some((set_id, next_authorities, pk_merkle_root, delay)),
            }
        }
        _ => None,
    })
}

/// Network warp-sync envelope transmitted after the 4-byte [`PQ_WARP_SYNC_PROOF_MAGIC`] prefix.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PqNetworkWarpSyncProof<H> {
    /// Active authority entries at the start of `proof`. Cryptographically authenticated either
    /// against the `pk_merkle_root` cached from the preceding transition header (including the
    /// classical-to-PQ cutover block) or against the genesis authority list (for PQ genesis chains,
    /// where `Registered` entries are rejected).
    pub initial_entries: Vec<(GrandpaAuthorityEntry, AuthorityWeight)>,
    /// Ordered transition + tip fragments verified by [`verify_pq_warp_sync_proof`].
    pub proof: PqWarpSyncProof<H>,
}

/// Pruning-safe metadata persisted in `AuxStore` for every finalized PQ GRANDPA authority-set
/// transition (including the classical-to-PQ cutover block and, on pure PQ-genesis chains,
/// block `#0`).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PqWarpTransitionRecord {
    /// Authority-set ID active immediately after `block_number` is finalized.
    pub next_set_id: SetId,
    /// Finalized block number enacting `next_set_id` (`0` for a pure PQ-genesis record).
    pub block_number: u32,
    /// Canonical block hash at `block_number`.
    pub block_hash: H256,
    /// Full authority entries active for `next_set_id`.
    pub next_authorities: Vec<(GrandpaAuthorityEntry, AuthorityWeight)>,
}

fn merged_pq_warp_transitions<A: AuxStore>(
    aux: &A,
    record: PqWarpTransitionRecord,
) -> Option<Vec<u8>> {
    let mut transitions = load_pq_warp_transitions(aux);
    if transitions.iter().any(|existing| {
        existing.block_number == record.block_number && existing.next_set_id == record.next_set_id
    }) {
        return None;
    }
    transitions.push(record);
    transitions.sort_by_key(|r| (r.block_number, r.next_set_id));
    transitions.dedup_by_key(|r| (r.block_number, r.next_set_id));
    Some(transitions.encode())
}

/// Persist a finalized PQ GRANDPA transition record in `AuxStore` so
/// [`UnifiedWarpSyncProvider::generate`] can construct compact chained proofs even after
/// historical state pruning discards earlier blocks.
pub fn record_pq_warp_transition<A: AuxStore>(aux: &A, record: PqWarpTransitionRecord) {
    let next_set_id = record.next_set_id;
    let block_number = record.block_number;
    let Some(encoded) = merged_pq_warp_transitions(aux, record) else {
        return;
    };
    if let Err(e) = aux.insert_aux(&[(PQ_WARP_TRANSITIONS_AUX_KEY, encoded.as_slice())], &[]) {
        log::warn!(
            target: LOG_TARGET,
            "Failed to persist PQ warp-sync transition ({next_set_id}, #{block_number}): {e}"
        );
    }
}

fn build_pq_warp_transition_record<C>(
    client: &C,
    block_hash: H256,
) -> Option<PqWarpTransitionRecord>
where
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block>,
    C::Api: PqGrandpaApi<Block>,
{
    let header = client.header(block_hash).ok().flatten()?;
    let (next_set_id, _, _, _) = find_pq_grandpa_scheduled_change(header.digest())?;
    let next_authorities = client.runtime_api().grandpa_authorities(block_hash).ok()?;
    Some(PqWarpTransitionRecord {
        next_set_id,
        block_number: *header.number(),
        block_hash,
        next_authorities,
    })
}

fn record_pq_warp_transition_for_block<C>(client: &C, block_hash: H256)
where
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block> + AuxStore,
    C::Api: PqGrandpaApi<Block>,
{
    if let Some(record) = build_pq_warp_transition_record(client, block_hash) {
        record_pq_warp_transition(client, record);
    }
}

/// Load all persisted finalized PQ GRANDPA transition records from `AuxStore`.
pub fn load_pq_warp_transitions<A: AuxStore>(aux: &A) -> Vec<PqWarpTransitionRecord> {
    let Ok(Some(raw)) = aux.get_aux(PQ_WARP_TRANSITIONS_AUX_KEY) else {
        return Vec::new();
    };
    Vec::<PqWarpTransitionRecord>::decode_all(&mut raw.as_slice()).unwrap_or_default()
}

/// Verified PQ warp-sync header and justification persisted in `AuxStore` so nodes that joined via
/// warp sync (skipping historical block justifications) can serve subsequent warp-sync joiners
/// across every skipped PQ authority handoff even after state pruning.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PqStoredWarpFragment {
    /// Authenticated finalized block header.
    pub header: Header,
    /// Authenticated `PQGP` supermajority justification finalizing `header`.
    pub justification: PqGrandpaJustification<Header>,
}

fn pq_warp_fragment_aux_key(block_hash: H256) -> Vec<u8> {
    let mut key = Vec::with_capacity(PQ_WARP_FRAGMENT_AUX_PREFIX.len().saturating_add(32));
    key.extend_from_slice(PQ_WARP_FRAGMENT_AUX_PREFIX);
    key.extend_from_slice(block_hash.as_bytes());
    key
}

/// Load a persisted verified PQ warp fragment `(header, justification)` for `block_hash`.
pub fn load_pq_warp_fragment<A: AuxStore>(
    aux: &A,
    block_hash: H256,
) -> Option<PqStoredWarpFragment> {
    let key = pq_warp_fragment_aux_key(block_hash);
    let raw = aux.get_aux(&key).ok().flatten()?;
    PqStoredWarpFragment::decode_all(&mut raw.as_slice()).ok()
}

/// SCALE-encoded pre-cutover legacy GRANDPA warp fragment retained across warp sync so a node
/// that joined past cutover can still serve genesis-to-cutover proofs to subsequent joiners.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
struct StoredLegacyWarpFragment {
    block_hash: H256,
    block_number: u32,
    encoded_fragment: Vec<u8>,
}

fn load_stored_legacy_warp_fragments<A: AuxStore>(aux: &A) -> Vec<StoredLegacyWarpFragment> {
    let Ok(Some(raw)) = aux.get_aux(PQ_WARP_LEGACY_FRAGMENTS_AUX_KEY) else {
        return Vec::new();
    };
    Vec::<StoredLegacyWarpFragment>::decode_all(&mut raw.as_slice()).unwrap_or_default()
}

/// Load persisted verified pre-cutover legacy GRANDPA warp fragments retained across warp sync.
pub fn load_legacy_warp_fragments<A: AuxStore>(
    aux: &A,
) -> Vec<sc_consensus_grandpa::warp_proof::WarpSyncFragment<Block>> {
    load_stored_legacy_warp_fragments(aux)
        .into_iter()
        .filter_map(|stored| {
            sc_consensus_grandpa::warp_proof::WarpSyncFragment::<Block>::decode_all(
                &mut stored.encoded_fragment.as_slice(),
            )
            .ok()
        })
        .collect()
}

/// Buffered, cryptographically verified warp-sync transition history accumulated during
/// [`UnifiedWarpSyncProvider::verify`] and atomically persisted to `AuxStore` when
/// [`PqGrandpaBlockImport::import_block`] accepts the warp target block.
#[derive(Clone, Debug, Default)]
pub struct VerifiedWarpHistorySnapshot {
    legacy_fragments: Vec<StoredLegacyWarpFragment>,
    pq_transitions: Vec<PqWarpTransitionRecord>,
    pq_fragments: BTreeMap<H256, PqStoredWarpFragment>,
    terminal_target: Option<H256>,
}

#[derive(Clone, Debug, Default)]
struct PendingWarpSyncState {
    verified_pq_root: Option<(SetId, [u8; 32])>,
    cutover_block: Option<(SetId, u32, H256)>,
    history: VerifiedWarpHistorySnapshot,
}

/// Shared handle linking [`UnifiedWarpSyncProvider`] (verification) and [`PqGrandpaBlockImport`]
/// (warp target acceptance) so verified warp transition chains and justifications are persisted
/// durably when — and only when — the warp target block is accepted.
#[derive(Clone, Default)]
pub struct SharedWarpSyncHistory {
    inner: Arc<Mutex<PendingWarpSyncState>>,
}

impl SharedWarpSyncHistory {
    /// Create a fresh shared warp-sync history handle.
    pub fn new() -> Self {
        Self::default()
    }

    fn peek_for_target(&self, target_hash: H256) -> Option<VerifiedWarpHistorySnapshot> {
        let guard = self.inner.lock();
        if guard.history.terminal_target == Some(target_hash) {
            Some(guard.history.clone())
        } else {
            None
        }
    }

    fn clear_if_target(&self, target_hash: H256) {
        let mut guard = self.inner.lock();
        if guard.history.terminal_target == Some(target_hash) {
            guard.cutover_block = None;
            guard.history = VerifiedWarpHistorySnapshot::default();
        }
    }
}

/// Atomically persist all verified transition records, PQ justifications, and pre-cutover legacy
/// fragments captured during a completed warp sync into `AuxStore`.
pub fn persist_verified_warp_history<A: AuxStore>(aux: &A, snapshot: &VerifiedWarpHistorySnapshot) {
    let mut owned_entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();

    if !snapshot.pq_transitions.is_empty() {
        let mut merged = load_pq_warp_transitions(aux);
        for rec in &snapshot.pq_transitions {
            if !merged.iter().any(|existing| {
                existing.block_number == rec.block_number && existing.next_set_id == rec.next_set_id
            }) {
                merged.push(rec.clone());
            }
        }
        merged.sort_by_key(|r| (r.block_number, r.next_set_id));
        merged.dedup_by_key(|r| (r.block_number, r.next_set_id));
        owned_entries.push((PQ_WARP_TRANSITIONS_AUX_KEY.to_vec(), merged.encode()));
    }

    for (hash, frag) in &snapshot.pq_fragments {
        owned_entries.push((pq_warp_fragment_aux_key(*hash), frag.encode()));
    }

    if !snapshot.legacy_fragments.is_empty() {
        let mut merged_legacy = load_stored_legacy_warp_fragments(aux);
        for frag in &snapshot.legacy_fragments {
            if !merged_legacy
                .iter()
                .any(|existing| existing.block_hash == frag.block_hash)
            {
                merged_legacy.push(frag.clone());
            }
        }
        merged_legacy.sort_by_key(|f| f.block_number);
        owned_entries.push((
            PQ_WARP_LEGACY_FRAGMENTS_AUX_KEY.to_vec(),
            merged_legacy.encode(),
        ));
    }

    if owned_entries.is_empty() {
        return;
    }
    let refs: Vec<(&[u8], &[u8])> = owned_entries
        .iter()
        .map(|(k, v)| (k.as_slice(), v.as_slice()))
        .collect();
    if let Err(e) = aux.insert_aux(&refs, &[]) {
        log::warn!(
            target: LOG_TARGET,
            "Failed to persist verified warp-sync transition history ({} entries): {e}",
            refs.len()
        );
    }
}

fn generate_persisted_legacy_pre_cutover_proof<A: AuxStore>(
    aux: &A,
    start_num: u32,
    finalized_number: u32,
) -> Result<EncodedProof, Box<dyn std::error::Error + Send + Sync>> {
    let stored = load_legacy_warp_fragments(aux);
    let mut fragments = Vec::new();
    let mut encoded_len = 0usize;
    let mut limit_reached = false;
    for frag in stored {
        let num = *frag.header.number();
        if num <= start_num || num > finalized_number {
            continue;
        }
        let frag_size = frag.encoded_size();
        if encoded_len.saturating_add(frag_size)
            >= MAX_NETWORK_PQ_WARP_PROOF_SIZE.saturating_sub(128)
            && !fragments.is_empty()
        {
            limit_reached = true;
            break;
        }
        encoded_len = encoded_len.saturating_add(frag_size);
        fragments.push(frag);
    }
    let last_num = fragments
        .last()
        .map(|f| *f.header.number())
        .ok_or("no persisted legacy pre-cutover warp fragments available after start block")?;
    let is_finished = !limit_reached && last_num >= finalized_number;
    Ok(EncodedProof((fragments, is_finished).encode()))
}

fn generate_legacy_pre_cutover_proof<P: WarpSyncProvider<Block>, A: AuxStore>(
    legacy: &P,
    aux: &A,
    start: H256,
    start_num: u32,
    finalized_number: u32,
) -> Result<EncodedProof, Box<dyn std::error::Error + Send + Sync>> {
    if let Ok(EncodedProof(raw)) = legacy.generate(start)
        && let Ok((fragments, mut is_finished)) = <(
            Vec<sc_consensus_grandpa::warp_proof::WarpSyncFragment<Block>>,
            bool,
        )>::decode_all(&mut raw.as_slice())
        && let Some(last) = fragments.last()
    {
        if *last.header.number() < finalized_number {
            is_finished = false;
        }
        return Ok(EncodedProof((fragments, is_finished).encode()));
    }
    generate_persisted_legacy_pre_cutover_proof(aux, start_num, finalized_number)
}

fn entries_to_legacy_authority_list(
    entries: &[(GrandpaAuthorityEntry, AuthorityWeight)],
) -> Result<LegacyGrandpaAuthorityList, String> {
    entries
        .iter()
        .map(|(entry, weight)| {
            let id = LegacyGrandpaAuthorityId::from_slice(&entry.authority_id())
                .map_err(|()| "authority ID is not 32 bytes".to_string())?;
            Ok((id, *weight))
        })
        .collect()
}

/// Unified network [`WarpSyncProvider`] bridging legacy classical GRANDPA warp sync and
/// post-cutover unified PQ/rotating GRANDPA warp sync (`PqWarpSyncProof`).
///
/// - Pre-cutover (`UnifiedGrandpaActive == false`): delegates 100% unchanged to `legacy`.
/// - Crossing cutover: serves legacy proof up to the cutover block (`is_finished = false`),
///   caches the cutover header's `pk_merkle_root`, then continues with `PQWS`-tagged
///   [`PqNetworkWarpSyncProof`] frames authenticated against `pk_merkle_root` through the PQ tip.
/// - Pure PQ/mixed genesis chains: serves and verifies `PQWS` proofs directly from genesis,
///   rejecting any unauthenticated `GrandpaAuthorityEntry::Registered` entry.
pub struct UnifiedWarpSyncProvider<P, C> {
    legacy: P,
    client: Arc<C>,
    warp_history: SharedWarpSyncHistory,
}

impl<P, C> UnifiedWarpSyncProvider<P, C> {
    /// Wrap a legacy GRANDPA warp-sync provider with unified PQ warp-sync generation & verification.
    #[cfg(test)]
    pub fn new(legacy: P, client: Arc<C>) -> Self {
        Self::new_with_history(legacy, client, SharedWarpSyncHistory::new())
    }

    /// Wrap a legacy GRANDPA warp-sync provider sharing a [`SharedWarpSyncHistory`] handle with
    /// [`PqGrandpaBlockImport`] so verified transition chains and justifications are durably
    /// persisted when the warp target block is accepted.
    pub fn new_with_history(
        legacy: P,
        client: Arc<C>,
        warp_history: SharedWarpSyncHistory,
    ) -> Self {
        Self {
            legacy,
            client,
            warp_history,
        }
    }
}

impl<P, C> WarpSyncProvider<Block> for UnifiedWarpSyncProvider<P, C>
where
    P: WarpSyncProvider<Block>,
    C: ProvideRuntimeApi<Block>
        + HeaderBackend<Block>
        + BlockBackend<Block>
        + AuxStore
        + Send
        + Sync
        + 'static,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
{
    fn generate(
        &self,
        start: H256,
    ) -> Result<EncodedProof, Box<dyn std::error::Error + Send + Sync>> {
        let info = self.client.info();
        let finalized_hash = info.finalized_hash;
        let finalized_number = info.finalized_number;

        // Pure classical chain: preserve legacy warp sync byte-for-byte.
        // (`finalized_hash` is always unpruned on any full node.)
        if !is_pq_grandpa_active_at(&self.client, finalized_hash).unwrap_or(false) {
            return self.legacy.generate(start);
        }

        let transitions = load_pq_warp_transitions(&*self.client);

        // Validate `start` header and canonical finalized chain. On a warp-synced node whose
        // historical gap-sync has not yet backfilled `start`, fall back to authenticated headers
        // retained in `AuxStore` (persisted PQ/legacy warp fragments or transition records).
        let (start_num, start_has_pq_change) = if let Some(start_header) = self
            .client
            .header(start)
            .map_err(|e| format!("failed to read warp start header: {e}"))?
        {
            let start_num = *start_header.number();
            if start_num > finalized_number {
                return Err("warp sync start block is not finalized".into());
            }
            if self
                .client
                .hash(start_num)
                .map_err(|e| format!("failed to verify canonical start block: {e}"))?
                != Some(start)
            {
                return Err("warp sync start block is not on the canonical finalized chain".into());
            }
            (
                start_num,
                find_pq_grandpa_scheduled_change(start_header.digest()).is_some(),
            )
        } else if let Some(frag) = load_pq_warp_fragment(&*self.client, start) {
            let start_num = *frag.header.number();
            if start_num > finalized_number {
                return Err("warp sync start block is not finalized".into());
            }
            if let Some(canonical) = self
                .client
                .hash(start_num)
                .map_err(|e| format!("failed to verify canonical start block: {e}"))?
                && canonical != start
            {
                return Err("warp sync start block is not on the canonical finalized chain".into());
            }
            (
                start_num,
                find_pq_grandpa_scheduled_change(frag.header.digest()).is_some(),
            )
        } else if let Some(rec) = transitions.iter().find(|r| r.block_hash == start) {
            if rec.block_number > finalized_number {
                return Err("warp sync start block is not finalized".into());
            }
            if let Some(canonical) = self
                .client
                .hash(rec.block_number)
                .map_err(|e| format!("failed to verify canonical start block: {e}"))?
                && canonical != start
            {
                return Err("warp sync start block is not on the canonical finalized chain".into());
            }
            (rec.block_number, true)
        } else if let Some(legacy_frag) = load_legacy_warp_fragments(&*self.client)
            .into_iter()
            .find(|f| f.header.hash() == start)
        {
            let start_num = *legacy_frag.header.number();
            if start_num > finalized_number {
                return Err("warp sync start block is not finalized".into());
            }
            if let Some(canonical) = self
                .client
                .hash(start_num)
                .map_err(|e| format!("failed to verify canonical start block: {e}"))?
                && canonical != start
            {
                return Err("warp sync start block is not on the canonical finalized chain".into());
            }
            (
                start_num,
                find_pq_grandpa_scheduled_change(legacy_frag.header.digest()).is_some(),
            )
        } else {
            return Err("missing warp sync start header".into());
        };

        // Resolve whether `start` is pre-cutover or post-cutover (and its initial PQ authority
        // entries) from pruning-safe `AuxStore` transition records first, avoiding historical
        // trie state reads that fail once state pruning discards blocks > 256 behind tip.
        let latest_prior = transitions.iter().rfind(|r| {
            r.block_number <= start_num && (r.block_number != start_num || r.block_hash == start)
        });

        let initial_entries = if let Some(record) = latest_prior {
            record.next_authorities.clone()
        } else if start_has_pq_change {
            self.client
                .runtime_api()
                .grandpa_authorities(start)
                .map_err(|e| {
                    format!(
                        "missing recorded PQ warp-sync transition metadata for pruned block #{start_num}: {e}"
                    )
                })?
        } else {
            match is_pq_grandpa_active_at(&self.client, start) {
                Ok(true) => self
                    .client
                    .runtime_api()
                    .grandpa_authorities(start)
                    .map_err(|e| format!("failed to fetch initial PQ GRANDPA authorities: {e}"))?,
                Ok(false) => {
                    return generate_legacy_pre_cutover_proof(
                        &self.legacy,
                        &*self.client,
                        start,
                        start_num,
                        finalized_number,
                    );
                }
                Err(_)
                    if transitions
                        .first()
                        .is_some_and(|first| start_num < first.block_number) =>
                {
                    return generate_legacy_pre_cutover_proof(
                        &self.legacy,
                        &*self.client,
                        start,
                        start_num,
                        finalized_number,
                    );
                }
                Err(e) => {
                    return Err(format!(
                        "cannot determine PQ warp-sync state at pruned block #{start_num}: {e}"
                    )
                    .into());
                }
            }
        };

        let mut fragments = Vec::new();
        let mut encoded_len = initial_entries.encoded_size();
        let mut size_limit_reached = false;

        for transition in &transitions {
            let transition_num = transition.block_number;
            if transition_num <= start_num || transition_num > finalized_number {
                continue;
            }
            if let Some(canonical_hash) = self
                .client
                .hash(transition_num)
                .map_err(|e| format!("failed to look up transition #{transition_num}: {e}"))?
                && canonical_hash != transition.block_hash
            {
                continue;
            }

            // Prefer canonical DB `(header, PQGP justification)` when present; fall back to
            // verified `AuxStore` warp fragments retained when this node joined via warp sync
            // (where skipped blocks never received historical `PQGP` justifications in DB).
            let db_header = self
                .client
                .header(transition.block_hash)
                .map_err(|e| format!("failed to read transition header #{transition_num}: {e}"))?;
            let db_just = self
                .client
                .justifications(transition.block_hash)
                .map_err(|e| format!("failed to read justifications for #{transition_num}: {e}"))?
                .and_then(|j| j.into_justification(PQ_GRANDPA_ENGINE_ID));

            let (header, justification) = match (db_header, db_just) {
                (Some(header), Some(raw_just)) => {
                    let justification = PqGrandpaJustification::<Header>::decode_all(
                        &mut &raw_just[..],
                    )
                    .map_err(|e| {
                        format!("failed to decode PQ GRANDPA justification #{transition_num}: {e}")
                    })?;
                    (header, justification)
                }
                _ => {
                    let Some(stored) = load_pq_warp_fragment(&*self.client, transition.block_hash)
                    else {
                        return Err(format!(
                            "missing retained PQ GRANDPA justification for transition block #{transition_num}"
                        )
                        .into());
                    };
                    if stored.header.hash() != transition.block_hash
                        || *stored.header.number() != transition_num
                    {
                        return Err(format!(
                            "corrupted retained PQ warp fragment for transition block #{transition_num}"
                        )
                        .into());
                    }
                    (stored.header, stored.justification)
                }
            };

            if find_pq_grandpa_scheduled_change(header.digest()).is_none() {
                continue;
            }

            let frag = PqWarpSyncFragment {
                header,
                justification,
                next_authorities: Some(transition.next_authorities.clone()),
            };
            let frag_size = frag.encoded_size();
            if encoded_len.saturating_add(frag_size)
                >= MAX_NETWORK_PQ_WARP_PROOF_SIZE.saturating_sub(128)
                && !fragments.is_empty()
            {
                size_limit_reached = true;
                break;
            }
            encoded_len = encoded_len.saturating_add(frag_size);
            fragments.push(frag);
        }

        let is_finished = if size_limit_reached {
            false
        } else {
            let last_frag_num = fragments
                .last()
                .map(|f| *f.header.number())
                .unwrap_or(start_num);
            if finalized_number > last_frag_num {
                let header = self
                    .client
                    .header(finalized_hash)
                    .map_err(|e| format!("failed to read finalized tip header: {e}"))?
                    .ok_or_else(|| "missing finalized tip header".to_string())?;
                let justification = if let Some(raw_just) = self
                    .client
                    .justifications(finalized_hash)
                    .map_err(|e| format!("failed to read tip justifications: {e}"))?
                    .and_then(|j| j.into_justification(PQ_GRANDPA_ENGINE_ID))
                {
                    PqGrandpaJustification::<Header>::decode_all(&mut &raw_just[..])
                        .map_err(|e| format!("failed to decode finalized tip justification: {e}"))?
                } else if let Some(stored) = load_pq_warp_fragment(&*self.client, finalized_hash)
                    && stored.header.hash() == finalized_hash
                {
                    stored.justification
                } else {
                    return Err(
                        "missing retained PQ GRANDPA justification for finalized tip".into(),
                    );
                };
                let next_authorities =
                    if find_pq_grandpa_scheduled_change(header.digest()).is_some() {
                        Some(
                            self.client
                                .runtime_api()
                                .grandpa_authorities(finalized_hash)
                                .map_err(|e| format!("failed to fetch tip authorities: {e}"))?,
                        )
                    } else {
                        None
                    };
                let frag = PqWarpSyncFragment {
                    header,
                    justification,
                    next_authorities,
                };
                if encoded_len.saturating_add(frag.encoded_size())
                    >= MAX_NETWORK_PQ_WARP_PROOF_SIZE.saturating_sub(128)
                    && !fragments.is_empty()
                {
                    false
                } else {
                    fragments.push(frag);
                    true
                }
            } else {
                true
            }
        };

        if fragments.is_empty() {
            return Err("no PQ GRANDPA warp sync fragments available after start block".into());
        }

        let net_proof = PqNetworkWarpSyncProof {
            initial_entries,
            proof: PqWarpSyncProof {
                fragments,
                is_finished,
            },
        };
        let mut out = Vec::with_capacity(
            PQ_WARP_SYNC_PROOF_MAGIC
                .len()
                .saturating_add(net_proof.encoded_size()),
        );
        out.extend_from_slice(PQ_WARP_SYNC_PROOF_MAGIC);
        net_proof.encode_to(&mut out);
        Ok(EncodedProof(out))
    }

    fn verify(
        &self,
        proof: &EncodedProof,
        set_id: SetId,
        authorities: LegacyGrandpaAuthorityList,
    ) -> Result<VerificationResult<Block>, Box<dyn std::error::Error + Send + Sync>> {
        if let Some(payload) = proof.0.strip_prefix(PQ_WARP_SYNC_PROOF_MAGIC) {
            let net_proof = PqNetworkWarpSyncProof::<Header>::decode_all(&mut &payload[..])
                .map_err(|e| format!("invalid PQ network warp-sync proof SCALE: {e}"))?;

            if net_proof.initial_entries.len() != authorities.len() {
                return Err("PQ warp-sync initial_entries length mismatch".into());
            }
            for ((entry, weight), (expected_id, expected_weight)) in
                net_proof.initial_entries.iter().zip(authorities.iter())
            {
                if entry.authority_id().as_slice() != expected_id.as_slice()
                    || weight != expected_weight
                {
                    return Err("PQ warp-sync initial_entries ID/weight mismatch".into());
                }
            }

            // Authenticate `initial_entries`: either match the cryptographically verified
            // `pk_merkle_root` cached from the preceding transition header (including the legacy
            // cutover block), or — on a PQ genesis start with no cached root — forbid any
            // unauthenticated `Registered` record and enforce strict on-curve/off-curve matching.
            let cached = self.warp_history.inner.lock().verified_pq_root;
            if let Some((cached_set_id, expected_root)) = cached
                && cached_set_id == set_id
            {
                let got_root = authority_set_entry_root(&net_proof.initial_entries);
                if got_root != expected_root {
                    return Err(
                        "PQ warp-sync initial_entries Merkle root mismatch against cached transition"
                            .into(),
                    );
                }
            } else {
                for (entry, _) in &net_proof.initial_entries {
                    match entry {
                        GrandpaAuthorityEntry::ClassicalEd25519 { authority_id } => {
                            if rejects_legacy_public_keys(authority_id) {
                                return Err(
                                    "off-curve ID claimed as ClassicalEd25519 at PQ warp genesis"
                                        .into(),
                                );
                            }
                        }
                        GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id } => {
                            if !rejects_legacy_public_keys(authority_id) {
                                return Err(
                                    "on-curve ID claimed as UnregisteredOffCurve at PQ warp genesis"
                                        .into(),
                                );
                            }
                        }
                        GrandpaAuthorityEntry::Registered(_) => {
                            return Err(
                                "unauthenticated Registered GRANDPA entry rejected without prior verified pk_merkle_root"
                                    .into(),
                            );
                        }
                    }
                }
            }

            let (final_set_id, final_entries, final_header) =
                verify_pq_warp_sync_proof(set_id, &net_proof.initial_entries, &net_proof.proof)
                    .map_err(|e| format!("PQ warp-sync verification failed: {e}"))?;
            let final_list = entries_to_legacy_authority_list(&final_entries)?;

            // Retain the authenticated transition chain and justifications in memory until
            // `PqGrandpaBlockImport::import_block` accepts the warp target block and persists
            // them atomically into `AuxStore`.
            {
                let mut state = self.warp_history.inner.lock();
                if set_id == 0
                    && state.cutover_block.is_none()
                    && !matches!(state.verified_pq_root, Some((0, _)))
                {
                    state.history = VerifiedWarpHistorySnapshot::default();
                    let genesis_hash = self.client.info().genesis_hash;
                    state.history.pq_transitions.push(PqWarpTransitionRecord {
                        next_set_id: 0,
                        block_number: 0,
                        block_hash: genesis_hash,
                        next_authorities: net_proof.initial_entries.clone(),
                    });
                } else if let Some((cut_set_id, cut_num, cut_hash)) = state.cutover_block
                    && cut_set_id == set_id
                    && !state
                        .history
                        .pq_transitions
                        .iter()
                        .any(|r| r.block_number == cut_num && r.next_set_id == cut_set_id)
                {
                    state.history.pq_transitions.push(PqWarpTransitionRecord {
                        next_set_id: cut_set_id,
                        block_number: cut_num,
                        block_hash: cut_hash,
                        next_authorities: net_proof.initial_entries.clone(),
                    });
                }

                for frag in &net_proof.proof.fragments {
                    let frag_hash = frag.header.hash();
                    let frag_num = *frag.header.number();
                    state.history.pq_fragments.insert(
                        frag_hash,
                        PqStoredWarpFragment {
                            header: frag.header.clone(),
                            justification: frag.justification.clone(),
                        },
                    );
                    if let Some((next_set_id, _, _, _)) =
                        find_pq_grandpa_scheduled_change(frag.header.digest())
                        && let Some(next_auths) = &frag.next_authorities
                        && !state
                            .history
                            .pq_transitions
                            .iter()
                            .any(|r| r.block_number == frag_num && r.next_set_id == next_set_id)
                    {
                        state.history.pq_transitions.push(PqWarpTransitionRecord {
                            next_set_id,
                            block_number: frag_num,
                            block_hash: frag_hash,
                            next_authorities: next_auths.clone(),
                        });
                    }
                }

                state.verified_pq_root =
                    Some((final_set_id, authority_set_entry_root(&final_entries)));
                if net_proof.proof.is_finished {
                    state.history.terminal_target = Some(final_header.hash());
                }
            }

            if net_proof.proof.is_finished {
                return Ok(VerificationResult::Complete(
                    final_set_id,
                    final_list,
                    final_header,
                ));
            }
            return Ok(VerificationResult::Partial(
                final_set_id,
                final_list,
                final_header.hash(),
            ));
        }

        // Legacy classical GRANDPA warp-sync proof.
        let result = self.legacy.verify(proof, set_id, authorities)?;
        if let Ok((fragments, _)) = <(
            Vec<sc_consensus_grandpa::warp_proof::WarpSyncFragment<Block>>,
            bool,
        )>::decode_all(&mut proof.0.as_slice())
        {
            let mut state = self.warp_history.inner.lock();
            if set_id == 0 && !state.history.legacy_fragments.is_empty() {
                state.cutover_block = None;
                state.verified_pq_root = None;
                state.history = VerifiedWarpHistorySnapshot::default();
            }
            for frag in &fragments {
                let h = frag.header.hash();
                let num = *frag.header.number();
                if !state
                    .history
                    .legacy_fragments
                    .iter()
                    .any(|existing| existing.block_hash == h)
                {
                    state
                        .history
                        .legacy_fragments
                        .push(StoredLegacyWarpFragment {
                            block_hash: h,
                            block_number: num,
                            encoded_fragment: frag.encode(),
                        });
                }
            }
            if let Some(last) = fragments.last()
                && let Some((pq_next_set_id, _, pk_merkle_root, _)) =
                    find_pq_grandpa_scheduled_change(last.header.digest())
            {
                state.verified_pq_root = Some((pq_next_set_id, pk_merkle_root));
                state.cutover_block =
                    Some((pq_next_set_id, *last.header.number(), last.header.hash()));
            }
            if let VerificationResult::Complete(_, _, ref header) = result {
                state.history.terminal_target = Some(header.hash());
            }
        }
        Ok(result)
    }

    fn current_authorities(&self) -> LegacyGrandpaAuthorityList {
        let finalized_hash = self.client.info().finalized_hash;
        if is_pq_grandpa_active_at(&self.client, finalized_hash).unwrap_or(false)
            && let Ok(entries) = self
                .client
                .runtime_api()
                .grandpa_authorities(finalized_hash)
            && let Ok(list) = entries_to_legacy_authority_list(&entries)
        {
            return list;
        }
        self.legacy.current_authorities()
    }
}

/// Block and justification import wrapper that validates `PQ_GRANDPA_ENGINE_ID` justifications
/// while transparently forwarding all legacy GRANDPA and block-import traffic to `inner`.
pub struct PqGrandpaBlockImport<Inner, C, BE> {
    inner: Inner,
    client: Arc<C>,
    warp_history: SharedWarpSyncHistory,
    _backend: std::marker::PhantomData<fn() -> BE>,
}

impl<Inner: Clone, C, BE> Clone for PqGrandpaBlockImport<Inner, C, BE> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            client: Arc::clone(&self.client),
            warp_history: self.warp_history.clone(),
            _backend: std::marker::PhantomData,
        }
    }
}

impl<Inner, C, BE> PqGrandpaBlockImport<Inner, C, BE> {
    /// Wrap an existing block/justification import together with a [`SharedWarpSyncHistory`]
    /// shared with [`UnifiedWarpSyncProvider`] so verified warp transition history and
    /// justifications are atomically persisted into `AuxStore` when a warp target is accepted.
    pub fn new_with_warp_history(
        inner: Inner,
        client: Arc<C>,
        warp_history: SharedWarpSyncHistory,
    ) -> Self {
        Self {
            inner,
            client,
            warp_history,
            _backend: std::marker::PhantomData,
        }
    }
}

fn grandpa_state_hash_for_block<C>(
    client: &Arc<C>,
    hash: H256,
    number: u32,
) -> Result<H256, ConsensusError>
where
    C: HeaderBackend<Block>,
{
    if number == 0 {
        return Ok(hash);
    }
    let header = client
        .header(hash)
        .map_err(|e| ConsensusError::ClientImport(format!("failed to read header {hash:?}: {e}")))?
        .ok_or_else(|| ConsensusError::ClientImport(format!("missing header {hash:?}")))?;
    Ok(*header.parent_hash())
}

/// Query whether unified mixed/PQ GRANDPA is active at `at`, returning `Ok(false)` on
/// pre-upgrade historical runtimes that did not yet implement `PqGrandpaApi`.
pub fn is_pq_grandpa_active_at<C>(client: &Arc<C>, at: H256) -> Result<bool, ConsensusError>
where
    C: ProvideRuntimeApi<Block>,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
{
    let api = client.runtime_api();
    let has_api = api
        .has_api::<dyn PqGrandpaApi<Block>>(at)
        .map_err(|e| ConsensusError::ClientImport(format!("has_api(PqGrandpaApi) failed: {e}")))?;
    if !has_api {
        return Ok(false);
    }
    api.is_unified_grandpa_active(at)
        .map_err(|e| ConsensusError::ClientImport(format!("is_unified_grandpa_active failed: {e}")))
}

/// Synchronously enforce the PQ GRANDPA cutover at the legacy finalization boundary: reject any
/// legacy classical GRANDPA finalization targeting a block whose pre-state (`parent_hash`, or
/// genesis at `#0`) already has `PqGrandpaActive == true`.
pub fn ensure_legacy_grandpa_finality_allowed<C>(
    client: &Arc<C>,
    hash: H256,
) -> sp_blockchain::Result<()>
where
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block>,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
{
    let header = client
        .header(hash)?
        .ok_or_else(|| sp_blockchain::Error::UnknownBlock(format!("{hash:?}")))?;
    let state_hash = if *header.number() == 0 {
        hash
    } else {
        let parent_hash = *header.parent_hash();
        // During classical warp-sync target import, parent `#T-1` is not yet in the database
        // (only genesis and finalized target `#T` exist). Fall back to `finalized_hash` only when
        // the parent header itself is absent from the header database; otherwise strictly check
        // the block's pre-state.
        if client.header(parent_hash)?.is_some() {
            parent_hash
        } else {
            client.info().finalized_hash
        }
    };
    let pq_active = is_pq_grandpa_active_at(client, state_hash).map_err(|e| {
        sp_blockchain::Error::Application(Box::new(std::io::Error::other(e.to_string())))
    })?;
    if pq_active {
        return Err(sp_blockchain::Error::Application(Box::new(
            std::io::Error::other(
                "rejected legacy GRANDPA finalization while UnifiedGrandpaActive is true",
            ),
        )));
    }
    Ok(())
}

/// Client wrapper passed into legacy `sc_consensus_grandpa::block_import` and
/// `sc_consensus_grandpa::run_grandpa_voter` so even direct legacy voter commit finalization
/// (`Finalizer::apply_finality` / `Finalizer::finalize_block`) is synchronously blocked for any
/// block whose pre-state has `PqGrandpaActive == true`.
pub struct PqGatedGrandpaClient<C> {
    inner: Arc<C>,
}

impl<C> Clone for PqGatedGrandpaClient<C> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<C> PqGatedGrandpaClient<C> {
    /// Wrap `inner` with synchronous PQ GRANDPA cutover enforcement on all legacy finalization.
    pub fn new(inner: Arc<C>) -> Self {
        Self { inner }
    }
}

impl<C, BE> LockImportRun<Block, BE> for PqGatedGrandpaClient<C>
where
    BE: Backend<Block>,
    C: LockImportRun<Block, BE>,
{
    fn lock_import_and_run<R, Err, F>(&self, f: F) -> Result<R, Err>
    where
        F: FnOnce(&mut ClientImportOperation<Block, BE>) -> Result<R, Err>,
        Err: From<sp_blockchain::Error>,
    {
        self.inner.lock_import_and_run(f)
    }
}

impl<C, BE> Finalizer<Block, BE> for PqGatedGrandpaClient<C>
where
    BE: Backend<Block>,
    C: Finalizer<Block, BE> + ProvideRuntimeApi<Block> + HeaderBackend<Block> + AuxStore,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
{
    fn apply_finality(
        &self,
        operation: &mut ClientImportOperation<Block, BE>,
        block: H256,
        justification: Option<sp_runtime::Justification>,
        notify: bool,
    ) -> sp_blockchain::Result<()> {
        ensure_legacy_grandpa_finality_allowed(&self.inner, block)?;
        self.inner
            .apply_finality(operation, block, justification, notify)?;
        // Persist classical->PQ cutover metadata atomically in `AuxStore` while `block`'s state
        // is freshly imported so pruned full nodes can serve post-cutover warp proofs forever.
        if let Some(record) = build_pq_warp_transition_record(&*self.inner, block)
            && let Some(encoded) = merged_pq_warp_transitions(&*self.inner, record)
        {
            sc_client_api::backend::apply_aux(
                operation,
                &[(PQ_WARP_TRANSITIONS_AUX_KEY, encoded.as_slice())],
                &[],
            )?;
        }
        Ok(())
    }

    fn finalize_block(
        &self,
        block: H256,
        justification: Option<sp_runtime::Justification>,
        notify: bool,
    ) -> sp_blockchain::Result<()> {
        ensure_legacy_grandpa_finality_allowed(&self.inner, block)?;
        self.inner.finalize_block(block, justification, notify)?;
        record_pq_warp_transition_for_block(&*self.inner, block);
        Ok(())
    }
}

impl<C: AuxStore> AuxStore for PqGatedGrandpaClient<C> {
    fn insert_aux<
        'a,
        'b: 'a,
        'c: 'a,
        I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
        D: IntoIterator<Item = &'a &'b [u8]>,
    >(
        &self,
        insert: I,
        delete: D,
    ) -> sp_blockchain::Result<()> {
        self.inner.insert_aux(insert, delete)
    }

    fn get_aux(&self, key: &[u8]) -> sp_blockchain::Result<Option<Vec<u8>>> {
        self.inner.get_aux(key)
    }
}

impl<C: HeaderMetadata<Block, Error = sp_blockchain::Error>> HeaderMetadata<Block>
    for PqGatedGrandpaClient<C>
{
    type Error = sp_blockchain::Error;

    fn header_metadata(&self, hash: H256) -> Result<CachedHeaderMetadata<Block>, Self::Error> {
        self.inner.header_metadata(hash)
    }

    fn insert_header_metadata(&self, hash: H256, header_metadata: CachedHeaderMetadata<Block>) {
        self.inner.insert_header_metadata(hash, header_metadata)
    }

    fn remove_header_metadata(&self, hash: H256) {
        self.inner.remove_header_metadata(hash)
    }
}

impl<C: HeaderBackend<Block>> HeaderBackend<Block> for PqGatedGrandpaClient<C> {
    fn header(&self, hash: H256) -> sp_blockchain::Result<Option<Header>> {
        self.inner.header(hash)
    }

    fn info(&self) -> Info<Block> {
        self.inner.info()
    }

    fn status(&self, hash: H256) -> sp_blockchain::Result<BlockStatus> {
        self.inner.status(hash)
    }

    fn number(&self, hash: H256) -> sp_blockchain::Result<Option<u32>> {
        self.inner.number(hash)
    }

    fn hash(&self, number: u32) -> sp_blockchain::Result<Option<H256>> {
        self.inner.hash(number)
    }
}

impl<C: BlockchainEvents<Block>> BlockchainEvents<Block> for PqGatedGrandpaClient<C> {
    fn import_notification_stream(&self) -> ImportNotifications<Block> {
        self.inner.import_notification_stream()
    }

    fn every_import_notification_stream(&self) -> ImportNotifications<Block> {
        self.inner.every_import_notification_stream()
    }

    fn finality_notification_stream(&self) -> FinalityNotifications<Block> {
        self.inner.finality_notification_stream()
    }

    fn storage_changes_notification_stream(
        &self,
        filter_keys: Option<&[StorageKey]>,
        child_filter_keys: Option<&[(StorageKey, Option<Vec<StorageKey>>)]>,
    ) -> sp_blockchain::Result<StorageEventStream<H256>> {
        self.inner
            .storage_changes_notification_stream(filter_keys, child_filter_keys)
    }
}

impl<C: ProvideRuntimeApi<Block>> ProvideRuntimeApi<Block> for PqGatedGrandpaClient<C> {
    type Api = C::Api;

    fn runtime_api(&self) -> sp_api::ApiRef<'_, Self::Api> {
        self.inner.runtime_api()
    }
}

impl<C: ExecutorProvider<Block>> ExecutorProvider<Block> for PqGatedGrandpaClient<C> {
    type Executor = C::Executor;

    fn executor(&self) -> &Self::Executor {
        self.inner.executor()
    }

    fn execution_extensions(&self) -> &ExecutionExtensions<Block> {
        self.inner.execution_extensions()
    }
}

#[async_trait::async_trait]
impl<C> BlockImport<Block> for PqGatedGrandpaClient<C>
where
    C: Send + Sync,
    for<'a> &'a C: BlockImport<Block, Error = ConsensusError>,
{
    type Error = ConsensusError;

    async fn check_block(
        &self,
        block: BlockCheckParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        (&*self.inner).check_block(block).await
    }

    async fn import_block(
        &self,
        block: BlockImportParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        (&*self.inner).import_block(block).await
    }
}

#[async_trait::async_trait]
impl<C> BlockImport<Block> for &PqGatedGrandpaClient<C>
where
    C: Send + Sync,
    for<'a> &'a C: BlockImport<Block, Error = ConsensusError>,
{
    type Error = ConsensusError;

    async fn check_block(
        &self,
        block: BlockCheckParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        (&*self.inner).check_block(block).await
    }

    async fn import_block(
        &self,
        block: BlockImportParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        (&*self.inner).import_block(block).await
    }
}

impl<C, BE> StorageProvider<Block, BE> for PqGatedGrandpaClient<C>
where
    BE: Backend<Block>,
    C: StorageProvider<Block, BE>,
{
    fn storage(&self, hash: H256, key: &StorageKey) -> sp_blockchain::Result<Option<StorageData>> {
        self.inner.storage(hash, key)
    }

    fn storage_hash(&self, hash: H256, key: &StorageKey) -> sp_blockchain::Result<Option<H256>> {
        self.inner.storage_hash(hash, key)
    }

    fn storage_keys(
        &self,
        hash: H256,
        prefix: Option<&StorageKey>,
        start_key: Option<&StorageKey>,
    ) -> sp_blockchain::Result<KeysIter<BE::State, Block>> {
        self.inner.storage_keys(hash, prefix, start_key)
    }

    fn storage_pairs(
        &self,
        hash: H256,
        prefix: Option<&StorageKey>,
        start_key: Option<&StorageKey>,
    ) -> sp_blockchain::Result<PairsIter<BE::State, Block>> {
        self.inner.storage_pairs(hash, prefix, start_key)
    }

    fn child_storage(
        &self,
        hash: H256,
        child_info: &ChildInfo,
        key: &StorageKey,
    ) -> sp_blockchain::Result<Option<StorageData>> {
        self.inner.child_storage(hash, child_info, key)
    }

    fn child_storage_keys(
        &self,
        hash: H256,
        child_info: ChildInfo,
        prefix: Option<&StorageKey>,
        start_key: Option<&StorageKey>,
    ) -> sp_blockchain::Result<KeysIter<BE::State, Block>> {
        self.inner
            .child_storage_keys(hash, child_info, prefix, start_key)
    }

    fn child_storage_hash(
        &self,
        hash: H256,
        child_info: &ChildInfo,
        key: &StorageKey,
    ) -> sp_blockchain::Result<Option<H256>> {
        self.inner.child_storage_hash(hash, child_info, key)
    }

    fn closest_merkle_value(
        &self,
        hash: H256,
        key: &StorageKey,
    ) -> sp_blockchain::Result<Option<MerkleValue<H256>>> {
        self.inner.closest_merkle_value(hash, key)
    }

    fn child_closest_merkle_value(
        &self,
        hash: H256,
        child_info: &ChildInfo,
        key: &StorageKey,
    ) -> sp_blockchain::Result<Option<MerkleValue<H256>>> {
        self.inner.child_closest_merkle_value(hash, child_info, key)
    }
}

#[async_trait::async_trait]
impl<Inner, C, BE> BlockImport<Block> for PqGrandpaBlockImport<Inner, C, BE>
where
    Inner: BlockImport<Block, Error = ConsensusError> + Send + Sync,
    C: ProvideRuntimeApi<Block>
        + HeaderBackend<Block>
        + Finalizer<Block, BE>
        + AuxStore
        + Send
        + Sync
        + 'static,
    for<'a> &'a C: BlockImport<Block, Error = ConsensusError>,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
    BE: Backend<Block> + Send + Sync + 'static,
{
    type Error = ConsensusError;

    async fn check_block(
        &self,
        block: BlockCheckParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        self.inner.check_block(block).await
    }

    async fn import_block(
        &self,
        mut block: BlockImportParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        let block_number = *block.header.number();
        let parent_hash = *block.header.parent_hash();
        let has_legacy_just = block
            .justifications
            .as_ref()
            .and_then(|j| j.get(LEGACY_GRANDPA_ENGINE_ID))
            .is_some();
        let pq_justification = block
            .justifications
            .as_ref()
            .and_then(|j| j.get(PQ_GRANDPA_ENGINE_ID).cloned());

        let skips_parent_state = matches!(
            block.state_action,
            sc_consensus::StateAction::Skip
                | sc_consensus::StateAction::ApplyChanges(sc_consensus::StorageChanges::Import(_))
        );
        if skips_parent_state {
            // Warp/state sync target import (`block.with_state()`) has already been verified by
            // `UnifiedWarpSyncProvider::verify` and carries the target block's retained `PQGP`
            // justification so peers can later serve it. Historical gap-sync backfill
            // (`StateAction::Skip` with `block_number <= finalized_number`) imports already-finalized
            // hash-linked ancestors. Still reject any unverified `PQGP` justification on
            // `StateAction::Skip` blocks above `finalized_number`.
            let is_allowed_stateless_import = block.with_state()
                || (matches!(block.state_action, sc_consensus::StateAction::Skip)
                    && block_number <= self.client.info().finalized_number);
            if pq_justification.is_some() && !is_allowed_stateless_import {
                return Err(ConsensusError::ClientImport(
                    "rejected PQ GRANDPA justification on state-skipped block above finalized head"
                        .to_string(),
                ));
            }
            let target_hash = block.post_hash();
            let pending_for_target = if block.with_state() {
                self.warp_history.peek_for_target(target_hash)
            } else {
                None
            };
            // Attach the verified `PQGP` justification onto the warp target block if the network
            // target-block response did not carry it, ensuring canonical DB justifications exist.
            if let Some(ref snapshot) = pending_for_target
                && let Some(target_frag) = snapshot.pq_fragments.get(&target_hash)
            {
                let encoded_just = target_frag.justification.encode();
                match &mut block.justifications {
                    Some(justs) => {
                        if justs.get(PQ_GRANDPA_ENGINE_ID).is_none() {
                            justs.append((PQ_GRANDPA_ENGINE_ID, encoded_just));
                        }
                    }
                    None => {
                        block.justifications = Some(sp_runtime::Justifications::from((
                            PQ_GRANDPA_ENGINE_ID,
                            encoded_just,
                        )));
                    }
                }
            } else if matches!(block.state_action, sc_consensus::StateAction::Skip)
                && block_number <= self.client.info().finalized_number
                && block.justifications.is_none()
            {
                // During historical gap-sync backfill, `GrandpaBlockImport` requires a
                // justification on any ancestor containing an authority set change. Re-attach our
                // verified persisted warp fragment justification (`PQGP` or pre-cutover `FRNK`) so
                // gap-syncing from a previously warp-synced peer never stalls.
                if let Some(stored) = load_pq_warp_fragment(&*self.client, target_hash)
                    && stored.header.hash() == target_hash
                {
                    block.justifications = Some(sp_runtime::Justifications::from((
                        PQ_GRANDPA_ENGINE_ID,
                        stored.justification.encode(),
                    )));
                } else if let Some(legacy_frag) = load_legacy_warp_fragments(&*self.client)
                    .into_iter()
                    .find(|f| f.header.hash() == target_hash)
                {
                    block.justifications = Some(sp_runtime::Justifications::from((
                        LEGACY_GRANDPA_ENGINE_ID,
                        legacy_frag.justification.encode(),
                    )));
                }
            }
            let res = self.inner.import_block(block).await?;
            // Persist the verified warp-sync transition chain, PQ justifications, and pre-cutover
            // legacy fragments into `AuxStore` only after the warp target block is accepted.
            if matches!(res, ImportResult::Imported(_)) {
                if let Some(snapshot) = pending_for_target {
                    persist_verified_warp_history(&*self.client, &snapshot);
                    self.warp_history.clear_if_target(target_hash);
                }
                if is_allowed_stateless_import && self.client.info().finalized_hash == target_hash {
                    record_pq_warp_transition_for_block(&*self.client, target_hash);
                }
            }
            return Ok(res);
        }

        let unified_active = if block_number.is_zero() {
            false
        } else {
            is_pq_grandpa_active_at(&self.client, parent_hash)?
        };

        if !unified_active {
            if pq_justification.is_some() {
                return Err(ConsensusError::ClientImport(
                    "rejected PQ GRANDPA justification while UnifiedGrandpaActive is false"
                        .to_string(),
                ));
            }
            let post_hash = block.post_hash();
            let has_pq_change = find_pq_grandpa_scheduled_change(block.header.digest()).is_some();
            let res = self.inner.import_block(block).await?;
            if has_pq_change && self.client.info().finalized_number >= block_number {
                record_pq_warp_transition_for_block(&*self.client, post_hash);
            }
            return Ok(res);
        }

        // Unified mixed/PQ GRANDPA is active at `parent_hash`: reject any legacy FRNK
        // justification, verify any PQGP justification, and import directly into `self.client`
        // (bypassing retired legacy `GrandpaBlockImport` so subsequent `AdminUtils` GRANDPA
        // swaps never conflict with legacy `AuthoritySet::pending_standard_changes`).
        if has_legacy_just {
            return Err(ConsensusError::ClientImport(
                "rejected legacy GRANDPA justification in imported block while UnifiedGrandpaActive is true"
                    .to_string(),
            ));
        }

        let post_hash = block.post_hash();
        let verified_just = if let Some(encoded) = pq_justification {
            let justification = PqGrandpaJustification::<Header>::decode(&mut &encoded[..])
                .map_err(|e| {
                    ConsensusError::ClientImport(format!("invalid PQ GRANDPA justification: {e}"))
                })?;
            if justification.target_hash != post_hash || justification.target_number != block_number
            {
                return Err(ConsensusError::ClientImport(
                    "PQ GRANDPA justification target mismatch during block import".to_string(),
                ));
            }
            let api = self.client.runtime_api();
            let set_id = api
                .grandpa_set_id(parent_hash)
                .map_err(|e| ConsensusError::ClientImport(format!("grandpa_set_id failed: {e}")))?;
            let authorities = api.grandpa_authorities(parent_hash).map_err(|e| {
                ConsensusError::ClientImport(format!("grandpa_authorities failed: {e}"))
            })?;
            justification
                .verify(set_id, &authorities)
                .map_err(ConsensusError::ClientImport)?;
            Some(encoded)
        } else {
            None
        };

        // Strip justifications so `Client::import_block` doesn't attempt legacy processing;
        // apply verified `PQGP` finality immediately after block import succeeds.
        let scheduled_transition = find_pq_grandpa_scheduled_change(block.header.digest())
            .map(|(next_set_id, _, _, delay)| (next_set_id, delay));
        let _ = block.justifications.take();
        let mut result = (&*self.client).import_block(block).await?;
        let mut finalized_now = false;
        if let (ImportResult::Imported(_), Some(encoded)) = (&result, verified_just)
            && self.client.info().finalized_number < block_number
        {
            match self
                .client
                .finalize_block(post_hash, Some((PQ_GRANDPA_ENGINE_ID, encoded)), true)
            {
                Ok(()) => {
                    finalized_now = true;
                    if scheduled_transition.is_some() {
                        record_pq_warp_transition_for_block(&*self.client, post_hash);
                    }
                }
                Err(e) => {
                    log::debug!(
                        target: LOG_TARGET,
                        "PQ GRANDPA post-import finalize_block #{block_number} skipped: {e}"
                    );
                }
            }
        }
        if scheduled_transition.is_some_and(|(_, delay)| delay == 0)
            && !finalized_now
            && self.client.info().finalized_number < block_number
            && let ImportResult::Imported(ref mut aux) = result
        {
            aux.needs_justification = true;
        }
        Ok(result)
    }
}

#[async_trait::async_trait]
impl<Inner, C, BE> JustificationImport<Block> for PqGrandpaBlockImport<Inner, C, BE>
where
    Inner: JustificationImport<Block, Error = ConsensusError> + Send + Sync,
    C: ProvideRuntimeApi<Block>
        + HeaderBackend<Block>
        + Finalizer<Block, BE>
        + AuxStore
        + Send
        + Sync
        + 'static,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
    BE: sc_client_api::Backend<Block> + Send + Sync + 'static,
{
    type Error = ConsensusError;

    async fn on_start(&mut self) -> Vec<(H256, NumberFor<Block>)> {
        self.inner.on_start().await
    }

    async fn import_justification(
        &mut self,
        hash: H256,
        number: NumberFor<Block>,
        justification: sp_runtime::Justification,
    ) -> Result<(), Self::Error> {
        // Always evaluate finality set membership against the block's pre-state (`parent_hash`,
        // or genesis at `#0`) so set `S` finalizes transition block `H_enact` itself before
        // set `S + 1` takes over on blocks after `H_enact`.
        let state_hash = grandpa_state_hash_for_block(&self.client, hash, number)?;
        let pq_active = is_pq_grandpa_active_at(&self.client, state_hash)?;

        if justification.0 != PQ_GRANDPA_ENGINE_ID {
            if pq_active {
                return Err(ConsensusError::ClientImport(
                    "rejected legacy GRANDPA justification while PqGrandpaActive is true"
                        .to_string(),
                ));
            }
            self.inner
                .import_justification(hash, number, justification)
                .await?;
            record_pq_warp_transition_for_block(&*self.client, hash);
            return Ok(());
        }
        if !pq_active {
            return Err(ConsensusError::ClientImport(
                "rejected PQ GRANDPA justification while PqGrandpaActive is false".to_string(),
            ));
        }

        let decoded =
            PqGrandpaJustification::<Header>::decode(&mut &justification.1[..]).map_err(|e| {
                ConsensusError::ClientImport(format!(
                    "failed to decode PQ GRANDPA justification: {e}"
                ))
            })?;
        if decoded.target_hash != hash || decoded.target_number != number {
            return Err(ConsensusError::ClientImport(
                "PQ GRANDPA justification target mismatch".to_string(),
            ));
        }
        let api = self.client.runtime_api();
        let set_id = api
            .grandpa_set_id(state_hash)
            .map_err(|e| ConsensusError::ClientImport(format!("grandpa_set_id failed: {e}")))?;
        let authorities = api.grandpa_authorities(state_hash).map_err(|e| {
            ConsensusError::ClientImport(format!("grandpa_authorities failed: {e}"))
        })?;
        decoded
            .verify(set_id, &authorities)
            .map_err(ConsensusError::ClientImport)?;
        if self.client.info().finalized_number < number {
            self.client
                .finalize_block(hash, Some(justification), true)
                .map_err(|e| ConsensusError::ClientImport(format!("finalize_block failed: {e}")))?;
            record_pq_warp_transition_for_block(&*self.client, hash);
        } else if self.client.hash(number).ok().flatten() != Some(hash) {
            return Err(ConsensusError::ClientImport(format!(
                "PQ GRANDPA justification #{number} conflicts with finalized canonical block"
            )));
        }
        Ok(())
    }
}

/// Parameters for running the live unified mixed/PQ GRANDPA finality voter task.
pub struct PqGrandpaVoterParams<C> {
    /// Full Substrate client.
    pub client: Arc<C>,
    /// Node PQ/rotating consensus keystore.
    pub pq_keystore: Arc<PqKeystore>,
    /// Unwrapped classical Substrate keystore so untouched legacy `Ed25519` GRANDPA validators
    /// continue voting seamlessly inside mixed classical + PQ/rotating GRANDPA rounds.
    pub classical_keystore: KeystorePtr,
    /// Notification service bound to `/bittensor/pq-grandpa/1`.
    pub notification_service: Box<dyn NotificationService>,
    /// Whether this node is configured as an authority.
    pub is_authority: bool,
    /// Round polling interval (defaults to 1,000 ms).
    pub round_interval: Duration,
}

/// Check whether this node holds the local signing key for `entry` (classical Ed25519 in
/// `classical_keystore` OR PQ/rotating in `pq_keystore`).
fn has_local_grandpa_key(
    entry: &GrandpaAuthorityEntry,
    pq_keystore: &PqKeystore,
    classical_keystore: &KeystorePtr,
) -> bool {
    match entry {
        GrandpaAuthorityEntry::ClassicalEd25519 { authority_id } => {
            classical_keystore.has_keys(&[(authority_id.to_vec(), sp_runtime::key_types::GRANDPA)])
        }
        GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id } => {
            pq_keystore.has_key(ConsensusRole::Grandpa, authority_id)
        }
        GrandpaAuthorityEntry::Registered(rec) => {
            pq_keystore.has_key(ConsensusRole::Grandpa, &rec.authority_id)
        }
    }
}

/// Sign a unified mixed/PQ GRANDPA vote for `entry` using the appropriate local keystore.
fn sign_local_grandpa_vote(
    entry: &GrandpaAuthorityEntry,
    vote: PqGrandpaVote<H256, u32>,
    round: RoundNumber,
    set_id: SetId,
    pq_keystore: &PqKeystore,
    classical_keystore: &KeystorePtr,
) -> Result<SignedPqGrandpaVote<H256, u32>, String> {
    match entry {
        GrandpaAuthorityEntry::ClassicalEd25519 { authority_id } => {
            let msg = grandpa_vote_message(
                &vote,
                round,
                set_id,
                authority_id,
                ConsensusKeyProfile::ClassicalEd25519,
                0,
            );
            let digest = classical_domain_digest(GRANDPA_VOTE_CONTEXT, &msg);
            let pub_key = sp_core::ed25519::Public::from_raw(*authority_id);
            let raw_sig = classical_keystore
                .ed25519_sign(sp_runtime::key_types::GRANDPA, &pub_key, &digest)
                .map_err(|e| format!("classical Ed25519 GRANDPA signing error: {e}"))?
                .ok_or_else(|| "classical Ed25519 GRANDPA key missing from keystore".to_string())?;
            let signature = ConsensusSignature::try_from(raw_sig.0.to_vec())
                .map_err(|_| "Ed25519 signature exceeds protocol bound".to_string())?;
            Ok(SignedPqGrandpaVote {
                vote,
                authority_id: *authority_id,
                profile: ConsensusKeyProfile::ClassicalEd25519,
                generation: 0,
                revealed_public_key: None,
                signature,
            })
        }
        GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id } => {
            pq_keystore.sign_grandpa_vote(authority_id, 0, vote, round, set_id, true)
        }
        GrandpaAuthorityEntry::Registered(rec) => pq_keystore.sign_grandpa_vote(
            &rec.authority_id,
            rec.generation,
            vote,
            round,
            set_id,
            rec.active_public_key.is_none(),
        ),
    }
}

/// Maximum inbound `CatchUpRequest` messages served per voter tick across all peers.
const MAX_CATCH_UP_RESPONSES_PER_TICK: usize = 4;

/// Maximum tracked peer entries in `VoterContext::catch_up_last_served`.
const MAX_TRACKED_CATCH_UP_PEERS: usize = 256;

struct VoterContext {
    connected_peers: HashSet<PeerId>,
    voter_state: Option<PqGrandpaVoterState>,
    wal: Option<PersistedVoterState>,
    last_commit: Option<PqGrandpaJustification<Header>>,
    prevoted_round: Option<(SetId, RoundNumber)>,
    precommitted_round: Option<(SetId, RoundNumber)>,
    round_changed_round: Option<(SetId, RoundNumber)>,
    round_started_at: tokio::time::Instant,
    ticks_in_round: u64,
    catch_up_cooldown: Duration,
    catch_up_last_served: HashMap<PeerId, tokio::time::Instant>,
    catch_up_responses_this_tick: usize,
}

impl VoterContext {
    fn new(catch_up_cooldown: Duration) -> Self {
        Self {
            connected_peers: HashSet::new(),
            voter_state: None,
            wal: None,
            last_commit: None,
            prevoted_round: None,
            precommitted_round: None,
            round_changed_round: None,
            round_started_at: tokio::time::Instant::now(),
            ticks_in_round: 0,
            catch_up_cooldown,
            catch_up_last_served: HashMap::new(),
            catch_up_responses_this_tick: 0,
        }
    }

    /// Enforce per-peer cooldown (`round_interval`) and per-tick aggregate outbound budget
    /// before encoding or sending a `CatchUpResponse` / active-vote catch-up burst.
    fn allow_catch_up_response(&mut self, peer: PeerId, now: tokio::time::Instant) -> bool {
        if self.catch_up_responses_this_tick >= MAX_CATCH_UP_RESPONSES_PER_TICK {
            return false;
        }
        if let Some(last) = self.catch_up_last_served.get(&peer)
            && now.saturating_duration_since(*last) < self.catch_up_cooldown
        {
            return false;
        }
        if self.catch_up_last_served.len() >= MAX_TRACKED_CATCH_UP_PEERS
            && !self.catch_up_last_served.contains_key(&peer)
        {
            self.catch_up_last_served
                .retain(|_, ts| now.saturating_duration_since(*ts) < self.catch_up_cooldown);
            if self.catch_up_last_served.len() >= MAX_TRACKED_CATCH_UP_PEERS {
                return false;
            }
        }
        self.catch_up_last_served.insert(peer, now);
        self.catch_up_responses_this_tick = self.catch_up_responses_this_tick.saturating_add(1);
        true
    }

    /// Reset per-tick catch-up response budget and prune expired peer cooldown timestamps.
    fn reset_tick_budgets(&mut self, now: tokio::time::Instant) {
        self.catch_up_responses_this_tick = 0;
        self.catch_up_last_served
            .retain(|_, ts| now.saturating_duration_since(*ts) < self.catch_up_cooldown);
    }

    /// Advance to `next_round > state.round()` transactionally: persist the new round WAL
    /// (strictly preserving any active `VoterLock` unless `clear_lock` is true) BEFORE updating
    /// in-memory state, then replay any verified buffered votes for `next_round`.
    fn advance_round<C>(
        &mut self,
        client: &Arc<C>,
        next_round: RoundNumber,
        clear_lock: bool,
    ) -> bool
    where
        C: ProvideRuntimeApi<Block> + HeaderBackend<Block> + AuxStore,
        C::Api: PqGrandpaApi<Block>,
    {
        let Some(current_round) = self.voter_state.as_ref().map(|s| s.round()) else {
            return false;
        };
        if next_round <= current_round {
            return false;
        }
        let Some(current_wal) = self.wal.as_ref() else {
            return false;
        };
        let mut next_wal = current_wal.advance_to_round(next_round);
        if clear_lock {
            next_wal.lock = None;
        }
        if let Err(e) = next_wal.save(&**client) {
            log::error!(target: LOG_TARGET, "Failed to persist PQ GRANDPA round advance: {e}");
            return false;
        }
        self.wal = Some(next_wal);
        let equivocations = match self.voter_state.as_mut() {
            Some(state) => state.advance_round(next_round),
            None => Vec::new(),
        };
        self.prevoted_round = None;
        self.precommitted_round = None;
        self.round_changed_round = None;
        self.round_started_at = tokio::time::Instant::now();
        self.ticks_in_round = 0;

        for proof in equivocations {
            let best_hash = client.info().best_hash;
            let _ = client
                .runtime_api()
                .submit_pq_grandpa_equivocation(best_hash, proof);
        }
        true
    }

    fn rebroadcast_persisted_votes(&self, notification_service: &mut dyn NotificationService) {
        let Some(wal) = self.wal.as_ref() else {
            return;
        };
        let set_id = wal.set_id;
        let round = wal.round;
        for vote in &wal.own_prevotes {
            broadcast_message(
                notification_service,
                &self.connected_peers,
                &PqGrandpaMessage::<Header>::Prevote {
                    round,
                    set_id,
                    vote: vote.clone(),
                },
            );
        }
        for vote in &wal.own_precommits {
            broadcast_message(
                notification_service,
                &self.connected_peers,
                &PqGrandpaMessage::<Header>::Precommit {
                    round,
                    set_id,
                    vote: vote.clone(),
                },
            );
        }
        let next_round = round.saturating_add(1);
        for vote in &wal.own_round_changes {
            broadcast_message(
                notification_service,
                &self.connected_peers,
                &PqGrandpaMessage::<Header>::RoundChange {
                    round: next_round,
                    set_id,
                    vote: vote.clone(),
                },
            );
        }
    }
}

/// Run the live PQ/rotating GRANDPA finality engine over `/bittensor/pq-grandpa/1`.
///
/// Idles silently with zero votes while `PqGrandpaApi::is_pq_grandpa_active` is `false`,
/// and begins finalizing blocks automatically the moment PQ GRANDPA activates on-chain.
pub async fn run_pq_grandpa_voter<C, BE>(params: PqGrandpaVoterParams<C>)
where
    C: ProvideRuntimeApi<Block>
        + HeaderBackend<Block>
        + BlockBackend<Block>
        + Finalizer<Block, BE>
        + AuxStore
        + Send
        + Sync
        + 'static,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
    BE: sc_client_api::Backend<Block> + 'static,
{
    let PqGrandpaVoterParams {
        client,
        pq_keystore,
        classical_keystore,
        mut notification_service,
        is_authority,
        round_interval,
    } = params;

    let mut ctx = VoterContext::new(round_interval);
    let mut tick = tokio::time::interval(round_interval);

    loop {
        tokio::select! {
            maybe_event = notification_service.next_event() => {
                let Some(event) = maybe_event else {
                    log::debug!(target: LOG_TARGET, "PQ GRANDPA notification stream terminated");
                    break;
                };
                match event {
                    NotificationEvent::ValidateInboundSubstream { result_tx, .. } => {
                        let _ = result_tx.send(ValidationResult::Accept);
                    }
                    NotificationEvent::NotificationStreamOpened { peer, .. } => {
                        ctx.connected_peers.insert(peer);
                    }
                    NotificationEvent::NotificationStreamClosed { peer } => {
                        ctx.connected_peers.remove(&peer);
                    }
                    NotificationEvent::NotificationReceived { peer, notification } => {
                        if notification.len() as u64 > MAX_PQ_GRANDPA_NOTIFICATION_SIZE {
                            continue;
                        }
                        let Ok(msg) = PqGrandpaMessage::<Header>::decode(&mut &notification[..]) else {
                            log::debug!(target: LOG_TARGET, "Ignoring malformed PQ GRANDPA message from {peer}");
                            continue;
                        };
                        handle_network_message(
                            &client,
                            &mut *notification_service,
                            &mut ctx,
                            peer,
                            msg,
                        );
                    }
                }
            }
            _ = tick.tick() => {
                ctx.reset_tick_budgets(tokio::time::Instant::now());
                let info = client.info();
                let finalized_hash = info.finalized_hash;
                let finalized_number = info.finalized_number;
                let best_hash = info.best_hash;
                let best_number = info.best_number;

                // Always query active GRANDPA set at `finalized_hash` so every validator uses
                // the exact same authority set until the transition enactment block is finalized.
                let is_active = is_pq_grandpa_active_at(&client, finalized_hash).unwrap_or(false);
                if !is_active {
                    continue;
                }

                let Ok(set_id) = client.runtime_api().grandpa_set_id(finalized_hash) else {
                    continue;
                };
                let Ok(authorities) = client.runtime_api().grandpa_authorities(finalized_hash) else {
                    continue;
                };
                if authorities.is_empty() {
                    continue;
                }

                // Pure PQ-genesis chains start active at block #0 without a classical cutover
                // transition block; persist genesis authorities once so pruned nodes can still
                // serve PQ warp proofs starting from #0 after genesis state is discarded.
                if finalized_number == 0 && load_pq_warp_transitions(&*client).is_empty() {
                    record_pq_warp_transition(
                        &*client,
                        PqWarpTransitionRecord {
                            next_set_id: set_id,
                            block_number: 0,
                            block_hash: finalized_hash,
                            next_authorities: authorities.clone(),
                        },
                    );
                }

                // Refresh voter state when starting up or transitioning to a new set_id,
                // failing closed on any WAL read/decode error so restarts never double-sign.
                let needs_reset = ctx
                    .voter_state
                    .as_ref()
                    .is_none_or(|state| state.set_id() != set_id || state.authorities() != authorities.as_slice());
                if needs_reset {
                    let loaded_wal = match PersistedVoterState::load(&*client) {
                        Ok(maybe_wal) => maybe_wal,
                        Err(e) => {
                            log::error!(
                                target: LOG_TARGET,
                                "Refusing to start PQ GRANDPA voter due to WAL load failure (fail closed): {e}"
                            );
                            continue;
                        }
                    };
                    let recovered_wal = loaded_wal.filter(|wal| wal.set_id == set_id);
                    let initial_round = recovered_wal
                        .as_ref()
                        .map(|wal| wal.round.max(1))
                        .unwrap_or(1);

                    match PqGrandpaVoterState::new(set_id, initial_round, authorities.clone()) {
                        Ok(mut state) => {
                            let wal = match recovered_wal {
                                Some(existing) => {
                                    for vote in &existing.own_prevotes {
                                        let _ = state.ingest_vote(initial_round, set_id, vote.clone());
                                    }
                                    for vote in &existing.own_precommits {
                                        let _ = state.ingest_vote(initial_round, set_id, vote.clone());
                                    }
                                    let next_r = initial_round.saturating_add(1);
                                    for vote in &existing.own_round_changes {
                                        let _ = state.observe_future_vote(next_r, set_id, vote.clone());
                                    }
                                    existing
                                }
                                None => {
                                    let fresh = PersistedVoterState::new(set_id, initial_round);
                                    if let Err(e) = fresh.save(&*client) {
                                        log::error!(target: LOG_TARGET, "Failed to initialize PQ GRANDPA WAL: {e}");
                                        continue;
                                    }
                                    fresh
                                }
                            };
                            ctx.voter_state = Some(state);
                            ctx.wal = Some(wal);
                            ctx.prevoted_round = None;
                            ctx.precommitted_round = None;
                            ctx.round_changed_round = None;
                            ctx.round_started_at = tokio::time::Instant::now();
                            ctx.ticks_in_round = 0;
                        }
                        Err(e) => {
                            log::warn!(target: LOG_TARGET, "Failed to initialize PQ GRANDPA state: {e}");
                            continue;
                        }
                    }
                }

                // Clear a persisted lock once the locked block itself is permanently finalized.
                let lock_satisfied = ctx.wal.as_ref().and_then(|w| w.lock.as_ref()).is_some_and(|lock| {
                    finalized_number >= lock.target_number
                        && is_chain_descendant_or_eq(
                            finalized_hash,
                            finalized_number,
                            lock.target_hash,
                            lock.target_number,
                            |h| {
                                client.header(h).ok().flatten().and_then(|hdr| {
                                    hdr.number()
                                        .checked_sub(1)
                                        .map(|p| (*hdr.parent_hash(), p))
                                })
                            },
                        )
                });
                if lock_satisfied
                    && let Some(mut candidate_wal) = ctx.wal.clone()
                {
                    candidate_wal.lock = None;
                    if candidate_wal.save(&*client).is_ok() {
                        ctx.wal = Some(candidate_wal);
                    }
                }

                if best_number <= finalized_number {
                    ctx.round_started_at = tokio::time::Instant::now();
                    ctx.ticks_in_round = 0;
                    continue;
                }

                let Some(raw_target) = find_vote_target(
                    &client,
                    finalized_number,
                    best_hash,
                    best_number,
                    set_id,
                ) else {
                    continue;
                };

                // Enforce cross-round BFT lock when selecting our prevote target.
                let parent_of = |h: H256| {
                    client.header(h).ok().flatten().and_then(|hdr| {
                        hdr.number()
                            .checked_sub(1)
                            .map(|parent_num| (*hdr.parent_hash(), parent_num))
                    })
                };
                let (safe_target_hash, safe_target_number) = select_safe_prevote_target(
                    raw_target,
                    ctx.wal.as_ref().and_then(|w| w.lock.as_ref()),
                    parent_of,
                );

                let current_round = match ctx.voter_state.as_ref() {
                    Some(state) => state.round(),
                    None => continue,
                };
                ctx.ticks_in_round = ctx.ticks_in_round.saturating_add(1);

                // Phase 1: Transactionally persist to WAL and broadcast Prevote.
                if is_authority && ctx.prevoted_round != Some((set_id, current_round)) {
                    let mut all_persisted = true;
                    for (entry, _) in &authorities {
                        if !has_local_grandpa_key(entry, &pq_keystore, &classical_keystore) {
                            continue;
                        }
                        let auth_id = entry.authority_id();
                        let existing = ctx
                            .wal
                            .as_ref()
                            .and_then(|w| w.find_own_vote(PqGrandpaVoteKind::Prevote, &auth_id))
                            .cloned();
                        let signed = if let Some(saved) = existing {
                            saved
                        } else {
                            let vote = PqGrandpaVote {
                                kind: PqGrandpaVoteKind::Prevote,
                                target_hash: safe_target_hash,
                                target_number: safe_target_number,
                            };
                            let Ok(fresh_signed) = sign_local_grandpa_vote(
                                entry,
                                vote,
                                current_round,
                                set_id,
                                &pq_keystore,
                                &classical_keystore,
                            ) else {
                                continue;
                            };
                            let Some(wal) = ctx.wal.as_mut() else {
                                all_persisted = false;
                                break;
                            };
                            match wal.persist_vote_atomically(&*client, fresh_signed, None) {
                                Ok(recorded) => recorded,
                                Err(e) => {
                                    log::error!(
                                        target: LOG_TARGET,
                                        "Skipping Prevote broadcast after durable WAL failure: {e}"
                                    );
                                    all_persisted = false;
                                    break;
                                }
                            }
                        };
                        if let Some(state) = ctx.voter_state.as_mut() {
                            let _ = state.ingest_vote(current_round, set_id, signed.clone());
                        }
                        broadcast_message(
                            &mut *notification_service,
                            &ctx.connected_peers,
                            &PqGrandpaMessage::<Header>::Prevote {
                                round: current_round,
                                set_id,
                                vote: signed,
                            },
                        );
                    }
                    if all_persisted {
                        ctx.prevoted_round = Some((set_id, current_round));
                    }
                }

                // Phase 2: Once >2/3 prevotes converge via GHOST ancestry aggregation, compute
                // the monotonic next lock (preserving stronger descendant locks intact on ancestor
                // quorums), transactionally persist lock + Precommit, and broadcast.
                let prevote_target = ctx.voter_state.as_ref().and_then(|state| {
                    state.supermajority_prevote_target_with_ancestry(parent_of)
                });
                if is_authority
                    && ctx.precommitted_round != Some((set_id, current_round))
                    && let Some((pv_hash, pv_num)) = prevote_target
                    && is_chain_descendant_or_eq(
                        pv_hash,
                        pv_num,
                        finalized_hash,
                        finalized_number,
                        parent_of,
                    )
                    && let Some(updated_lock) = next_lock_for_precommit(
                        current_round,
                        (pv_hash, pv_num),
                        ctx.wal.as_ref().and_then(|w| w.lock.as_ref()),
                        parent_of,
                    )
                {
                    let mut all_persisted = true;
                    for (entry, _) in &authorities {
                        if !has_local_grandpa_key(entry, &pq_keystore, &classical_keystore) {
                            continue;
                        }
                        let auth_id = entry.authority_id();
                        let existing = ctx
                            .wal
                            .as_ref()
                            .and_then(|w| w.find_own_vote(PqGrandpaVoteKind::Precommit, &auth_id))
                            .cloned();
                        let signed = if let Some(saved) = existing {
                            saved
                        } else {
                            let vote = PqGrandpaVote {
                                kind: PqGrandpaVoteKind::Precommit,
                                target_hash: pv_hash,
                                target_number: pv_num,
                            };
                            let Ok(fresh_signed) = sign_local_grandpa_vote(
                                entry,
                                vote,
                                current_round,
                                set_id,
                                &pq_keystore,
                                &classical_keystore,
                            ) else {
                                continue;
                            };
                            let Some(wal) = ctx.wal.as_mut() else {
                                all_persisted = false;
                                break;
                            };
                            match wal.persist_vote_atomically(
                                &*client,
                                fresh_signed,
                                Some(updated_lock.clone()),
                            ) {
                                Ok(recorded) => recorded,
                                Err(e) => {
                                    log::error!(
                                        target: LOG_TARGET,
                                        "Skipping Precommit broadcast after durable WAL failure: {e}"
                                    );
                                    all_persisted = false;
                                    break;
                                }
                            }
                        };
                        if let Some(state) = ctx.voter_state.as_mut() {
                            let _ = state.ingest_vote(current_round, set_id, signed.clone());
                        }
                        broadcast_message(
                            &mut *notification_service,
                            &ctx.connected_peers,
                            &PqGrandpaMessage::<Header>::Precommit {
                                round: current_round,
                                set_id,
                                vote: signed,
                            },
                        );
                    }
                    if all_persisted {
                        ctx.precommitted_round = Some((set_id, current_round));
                    }
                }

                // Phase 3: Once >2/3 precommits converge on a common ancestor, build justification
                // with populated `votes_ancestries`, finalize, and gossip Commit.
                let justification = ctx.voter_state.as_ref().and_then(|state| {
                    state.try_build_justification_with_ancestry(|h| client.header(h).ok().flatten())
                });
                if let Some(justification) = justification {
                    finalize_with_justification(
                        &client,
                        &mut *notification_service,
                        &mut ctx,
                        justification,
                        true,
                        None,
                    );
                    continue;
                }

                // When catching up across already-completed historical PQ authority sets (e.g., a
                // late-joining non-validator full/archive node syncing from genesis past multiple
                // past PQ transitions), request the transition justification immediately rather
                // than waiting `ROUND_TIMEOUT` per historical set.
                let best_in_future_set = client
                    .runtime_api()
                    .grandpa_set_id(best_hash)
                    .ok()
                    .is_some_and(|best_set| best_set != set_id);
                if best_in_future_set
                    && (ctx.ticks_in_round == 1 || ctx.ticks_in_round.is_multiple_of(2))
                {
                    broadcast_message(
                        &mut *notification_service,
                        &ctx.connected_peers,
                        &PqGrandpaMessage::<Header>::CatchUpRequest {
                            round: current_round,
                            set_id,
                        },
                    );
                }

                // Safe timeout handling: NEVER unilaterally discard `current_round`!
                // Instead, persist and broadcast an authenticated `RoundChange` (`PrimaryPropose`
                // for `current_round + 1`) + `CatchUpRequest`. Only advance once `> 2/3` authorities
                // confirm `RoundChange` (or `>= f + 1` authorities actively vote in a higher round).
                if ctx.round_started_at.elapsed() >= ROUND_TIMEOUT {
                    broadcast_message(
                        &mut *notification_service,
                        &ctx.connected_peers,
                        &PqGrandpaMessage::<Header>::CatchUpRequest {
                            round: current_round,
                            set_id,
                        },
                    );
                    let next_round = current_round.saturating_add(1);
                    if is_authority && ctx.round_changed_round != Some((set_id, current_round)) {
                        let mut all_persisted = true;
                        let mut sync_target: Option<RoundNumber> = None;
                        for (entry, _) in &authorities {
                            if !has_local_grandpa_key(entry, &pq_keystore, &classical_keystore) {
                                continue;
                            }
                            let auth_id = entry.authority_id();
                            let existing = ctx
                                .wal
                                .as_ref()
                                .and_then(|w| {
                                    w.find_own_vote(PqGrandpaVoteKind::PrimaryPropose, &auth_id)
                                })
                                .cloned();
                            let signed = if let Some(saved) = existing {
                                saved
                            } else {
                                let vote = PqGrandpaVote {
                                    kind: PqGrandpaVoteKind::PrimaryPropose,
                                    target_hash: safe_target_hash,
                                    target_number: safe_target_number,
                                };
                                let Ok(fresh_signed) = sign_local_grandpa_vote(
                                    entry,
                                    vote,
                                    next_round,
                                    set_id,
                                    &pq_keystore,
                                    &classical_keystore,
                                ) else {
                                    continue;
                                };
                                let Some(wal) = ctx.wal.as_mut() else {
                                    all_persisted = false;
                                    break;
                                };
                                match wal.persist_vote_atomically(&*client, fresh_signed, None) {
                                    Ok(recorded) => recorded,
                                    Err(e) => {
                                        log::error!(
                                            target: LOG_TARGET,
                                            "Skipping RoundChange broadcast after durable WAL failure: {e}"
                                        );
                                        all_persisted = false;
                                        break;
                                    }
                                }
                            };
                            if let Some(state) = ctx.voter_state.as_mut()
                                && let Some(r) =
                                    state.observe_future_vote(next_round, set_id, signed.clone())
                            {
                                sync_target = Some(sync_target.map_or(r, |prev| prev.max(r)));
                            }
                            broadcast_message(
                                &mut *notification_service,
                                &ctx.connected_peers,
                                &PqGrandpaMessage::<Header>::RoundChange {
                                    round: next_round,
                                    set_id,
                                    vote: signed,
                                },
                            );
                        }
                        if all_persisted {
                            ctx.round_changed_round = Some((set_id, current_round));
                        }
                        if let Some(target_r) = sync_target {
                            ctx.advance_round(&client, target_r, false);
                            continue;
                        }
                    }
                }

                // Periodically rebroadcast durably persisted votes so restarted/reconnected peers
                // at different rounds immediately receive `f + 1` authenticated round-sync evidence.
                if ctx
                    .ticks_in_round
                    .checked_rem(REBROADCAST_INTERVAL_TICKS)
                    == Some(0)
                {
                    ctx.rebroadcast_persisted_votes(&mut *notification_service);
                }
            }
        }
    }
}

fn find_vote_target<C>(
    client: &Arc<C>,
    finalized_number: u32,
    best_hash: H256,
    best_number: u32,
    active_set_id: SetId,
) -> Option<(H256, u32)>
where
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block>,
    C::Api: PqGrandpaApi<Block>,
{
    if best_number <= finalized_number {
        return None;
    }
    let max_num = finalized_number
        .saturating_add(MAX_ANCESTRY_HEADERS as u32)
        .min(best_number);
    let max_hash = if max_num == best_number {
        best_hash
    } else {
        client.hash(max_num).ok().flatten()?
    };

    let max_set_id = client.runtime_api().grandpa_set_id(max_hash).ok()?;
    if max_set_id == active_set_id {
        return Some((max_hash, max_num));
    }

    // A GRANDPA authority-set transition enacted inside `(finalized_number, max_num]`.
    // Binary-search for the earliest enactment block `H_enact` whose post-state `set_id` differs
    // from `active_set_id` so the current set finalizes `H_enact` first.
    let mut lo = finalized_number.saturating_add(1);
    let mut hi = max_num;
    let mut enact_target = (max_hash, max_num);
    while lo <= hi {
        let mid = lo.saturating_add(hi.saturating_sub(lo).checked_div(2).unwrap_or(0));
        let Some(mid_hash) = (if mid == best_number {
            Some(best_hash)
        } else {
            client.hash(mid).ok().flatten()
        }) else {
            break;
        };
        let Ok(mid_set_id) = client.runtime_api().grandpa_set_id(mid_hash) else {
            break;
        };
        if mid_set_id != active_set_id {
            enact_target = (mid_hash, mid);
            if mid == 0 {
                break;
            }
            hi = mid.saturating_sub(1);
        } else {
            lo = mid.saturating_add(1);
        }
    }
    Some(enact_target)
}

fn load_persisted_pq_justification<C>(
    client: &Arc<C>,
    block_hash: H256,
) -> Option<PqGrandpaJustification<Header>>
where
    C: BlockBackend<Block> + AuxStore,
{
    if let Ok(Some(justs)) = client.justifications(block_hash)
        && let Some(raw) = justs.into_justification(PQ_GRANDPA_ENGINE_ID)
        && let Ok(decoded) = PqGrandpaJustification::<Header>::decode_all(&mut &raw[..])
    {
        return Some(decoded);
    }
    load_pq_warp_fragment(&**client, block_hash).map(|f| f.justification)
}

fn load_historical_transition_justification<C>(
    client: &Arc<C>,
    set_id: SetId,
) -> Option<PqGrandpaJustification<Header>>
where
    C: BlockBackend<Block> + AuxStore,
{
    let next_set_id = set_id.checked_add(1)?;
    let transitions = load_pq_warp_transitions(&**client);
    let rec = transitions.iter().find(|r| r.next_set_id == next_set_id)?;
    let just = load_persisted_pq_justification(client, rec.block_hash)?;
    (just.set_id == set_id).then_some(just)
}

fn handle_network_message<C, BE>(
    client: &Arc<C>,
    notification_service: &mut dyn NotificationService,
    ctx: &mut VoterContext,
    peer: PeerId,
    msg: PqGrandpaMessage<Header>,
) where
    C: ProvideRuntimeApi<Block>
        + HeaderBackend<Block>
        + BlockBackend<Block>
        + Finalizer<Block, BE>
        + AuxStore
        + Send
        + Sync
        + 'static,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
    BE: sc_client_api::Backend<Block> + 'static,
{
    match msg {
        PqGrandpaMessage::Prevote {
            round,
            set_id,
            vote,
        }
        | PqGrandpaMessage::Precommit {
            round,
            set_id,
            vote,
        } => {
            let Some((cur_set_id, cur_round)) = ctx
                .voter_state
                .as_ref()
                .map(|state| (state.set_id(), state.round()))
            else {
                return;
            };
            if set_id == cur_set_id && round > cur_round {
                let req = PqGrandpaMessage::<Header>::CatchUpRequest {
                    round: cur_round,
                    set_id,
                }
                .encode();
                notification_service.send_sync_notification(&peer, req);

                // Authenticate & buffer future-round votes (`O(|authorities|)` bounded for any
                // round gap); synchronize immediately once `>= f + 1` distinct authorities are
                // proven active in rounds `>= sync_round` (recovers arbitrary restart round gaps
                // before any commit exists while strictly preserving persisted locks).
                let sync_round = ctx
                    .voter_state
                    .as_mut()
                    .and_then(|state| state.observe_future_vote(round, set_id, vote));
                if let Some(target_round) = sync_round
                    && ctx.advance_round(client, target_round, false)
                {
                    let justification = ctx.voter_state.as_ref().and_then(|state| {
                        state.try_build_justification_with_ancestry(|h| {
                            client.header(h).ok().flatten()
                        })
                    });
                    if let Some(justification) = justification {
                        finalize_with_justification(
                            client,
                            notification_service,
                            ctx,
                            justification,
                            true,
                            None,
                        );
                    }
                }
                return;
            }
            let Some(state) = ctx.voter_state.as_mut() else {
                return;
            };
            match state.ingest_vote(round, set_id, vote) {
                VoteIngestOutcome::Equivocation(proof) => {
                    log::warn!(
                        target: LOG_TARGET,
                        "Detected PQ GRANDPA equivocation by 0x{} in set {} round {} — submitting on-chain report",
                        hex::encode(proof.authority_id),
                        proof.set_id,
                        proof.round
                    );
                    let best_hash = client.info().best_hash;
                    let _ = client
                        .runtime_api()
                        .submit_pq_grandpa_equivocation(best_hash, proof);
                }
                VoteIngestOutcome::Accepted => {
                    let justification = state
                        .try_build_justification_with_ancestry(|h| client.header(h).ok().flatten());
                    if let Some(justification) = justification {
                        finalize_with_justification(
                            client,
                            notification_service,
                            ctx,
                            justification,
                            true,
                            None,
                        );
                    }
                }
                VoteIngestOutcome::Duplicate | VoteIngestOutcome::Rejected(_) => {}
            }
        }
        PqGrandpaMessage::RoundChange {
            round,
            set_id,
            vote,
        } => {
            if vote.vote.kind != PqGrandpaVoteKind::PrimaryPropose {
                return;
            }
            let sync_round = ctx
                .voter_state
                .as_mut()
                .and_then(|state| state.observe_future_vote(round, set_id, vote));
            if let Some(target_round) = sync_round {
                ctx.advance_round(client, target_round, false);
            }
        }
        PqGrandpaMessage::Commit(justification)
        | PqGrandpaMessage::CatchUpResponse(justification) => {
            if justification.target_number <= client.info().finalized_number {
                return;
            }
            finalize_with_justification(
                client,
                notification_service,
                ctx,
                justification,
                false,
                Some(peer),
            );
        }
        PqGrandpaMessage::CatchUpRequest { round, set_id } => {
            let commit_response = if let Some(commit) = ctx.last_commit.as_ref()
                && commit.set_id == set_id
                && commit.round >= round
            {
                Some(commit.clone())
            } else if let Some(tip_just) =
                load_persisted_pq_justification(client, client.info().finalized_hash)
                && tip_just.set_id == set_id
                && tip_just.round >= round
            {
                Some(tip_just)
            } else {
                load_historical_transition_justification(client, set_id)
            };
            let has_state = ctx
                .voter_state
                .as_ref()
                .is_some_and(|state| state.set_id() == set_id);
            if commit_response.is_none() && !has_state {
                return;
            }
            if !ctx.allow_catch_up_response(peer, tokio::time::Instant::now()) {
                log::debug!(
                    target: LOG_TARGET,
                    "Throttled PQ GRANDPA CatchUpRequest from {peer} (set={set_id}, round={round})"
                );
                return;
            }
            if let Some(commit) = commit_response {
                let encoded = PqGrandpaMessage::CatchUpResponse(commit).encode();
                notification_service.send_sync_notification(&peer, encoded);
            }
            // Even when no commit covers `round` (or after sending an older commit), share
            // bounded verified active votes (`<= 2 * |authorities|`) from higher rounds so a
            // lagging peer arbitrarily far behind can verify `>= f + 1` evidence in one round trip.
            if let Some(state) = ctx.voter_state.as_ref()
                && state.set_id() == set_id
            {
                for (vote_round, vote) in state.catch_up_active_votes(round) {
                    let msg = match vote.vote.kind {
                        PqGrandpaVoteKind::Prevote => PqGrandpaMessage::<Header>::Prevote {
                            round: vote_round,
                            set_id,
                            vote,
                        },
                        PqGrandpaVoteKind::Precommit => PqGrandpaMessage::<Header>::Precommit {
                            round: vote_round,
                            set_id,
                            vote,
                        },
                        PqGrandpaVoteKind::PrimaryPropose => continue,
                    };
                    notification_service.send_sync_notification(&peer, msg.encode());
                }
            }
        }
    }
}

fn finalize_with_justification<C, BE>(
    client: &Arc<C>,
    notification_service: &mut dyn NotificationService,
    ctx: &mut VoterContext,
    justification: PqGrandpaJustification<Header>,
    gossip_commit: bool,
    exclude_peer: Option<PeerId>,
) where
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block> + Finalizer<Block, BE> + AuxStore,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
    BE: sc_client_api::Backend<Block>,
{
    let target_hash = justification.target_hash;
    let target_number = justification.target_number;

    // Enforce the exact authority-set boundary against `target_hash`'s pre-state (`parent_hash`)
    // BEFORE finalizing, gossiping, or advancing WAL/round so a retiring authority set can never
    // finalize a descendant past a handoff block on a lagging node.
    let state_hash = match grandpa_state_hash_for_block(client, target_hash, target_number) {
        Ok(h) => h,
        Err(e) => {
            log::debug!(
                target: LOG_TARGET,
                "PQ GRANDPA finalize_with_justification #{target_number} skipped (missing header/parent): {e}"
            );
            return;
        }
    };
    if !is_pq_grandpa_active_at(client, state_hash).unwrap_or(false) {
        log::debug!(
            target: LOG_TARGET,
            "PQ GRANDPA finalize_with_justification #{target_number} skipped: UnifiedGrandpaActive is false at pre-state"
        );
        return;
    }
    let api = client.runtime_api();
    let (Ok(expected_set_id), Ok(expected_authorities)) = (
        api.grandpa_set_id(state_hash),
        api.grandpa_authorities(state_hash),
    ) else {
        return;
    };
    if let Err(e) = justification.verify(expected_set_id, &expected_authorities) {
        log::warn!(
            target: LOG_TARGET,
            "Rejected PQ GRANDPA justification for #{target_number} ({target_hash:?}) against pre-state set {expected_set_id}: {e}"
        );
        return;
    }

    let encoded_just = justification.encode();
    let mut newly_finalized = false;

    if client.info().finalized_number < target_number {
        match client.finalize_block(
            target_hash,
            Some((PQ_GRANDPA_ENGINE_ID, encoded_just)),
            true,
        ) {
            Ok(()) => {
                newly_finalized = true;
                record_pq_warp_transition_for_block(&**client, target_hash);
                log::info!(
                    target: LOG_TARGET,
                    "Finalized block #{} ({:?}) via PQ GRANDPA (set={}, round={}, precommits={})",
                    target_number,
                    target_hash,
                    justification.set_id,
                    justification.round,
                    justification.precommits.len(),
                );
            }
            Err(e) => {
                log::debug!(
                    target: LOG_TARGET,
                    "PQ GRANDPA finalize_block #{target_number} skipped: {e}"
                );
            }
        }
    }

    // Forward newly finalized commits once to all other connected peers (excluding the sender) so
    // non-validator full/archive/RPC nodes propagate PQ finality across multi-hop topologies
    // without waiting for CatchUpRequest timeouts or causing gossip loops.
    if gossip_commit || newly_finalized {
        broadcast_message_except(
            notification_service,
            &ctx.connected_peers,
            exclude_peer,
            &PqGrandpaMessage::Commit(justification.clone()),
        );
    }
    let clear_lock = ctx
        .wal
        .as_ref()
        .and_then(|w| w.lock.as_ref())
        .is_some_and(|lock| {
            target_number >= lock.target_number
                && is_chain_descendant_or_eq(
                    target_hash,
                    target_number,
                    lock.target_hash,
                    lock.target_number,
                    |h| {
                        client.header(h).ok().flatten().and_then(|hdr| {
                            hdr.number().checked_sub(1).map(|p| (*hdr.parent_hash(), p))
                        })
                    },
                )
        });
    let next_round = justification.round.saturating_add(1);
    let same_active_set = ctx
        .voter_state
        .as_ref()
        .is_some_and(|state| state.set_id() == justification.set_id);
    if ctx.last_commit.as_ref().is_none_or(|prev| {
        (justification.set_id, justification.target_number) >= (prev.set_id, prev.target_number)
    }) {
        ctx.last_commit = Some(justification);
    }
    if same_active_set && !ctx.advance_round(client, next_round, clear_lock) && clear_lock {
        // Already at or past `next_round`: still clear the now-finalized lock durably.
        if let Some(mut candidate_wal) = ctx.wal.clone() {
            candidate_wal.lock = None;
            if candidate_wal.save(&**client).is_ok() {
                ctx.wal = Some(candidate_wal);
            }
        }
    }
}

fn broadcast_message(
    notification_service: &mut dyn NotificationService,
    peers: &HashSet<PeerId>,
    msg: &PqGrandpaMessage<Header>,
) {
    broadcast_message_except(notification_service, peers, None, msg);
}

fn broadcast_message_except(
    notification_service: &mut dyn NotificationService,
    peers: &HashSet<PeerId>,
    exclude_peer: Option<PeerId>,
    msg: &PqGrandpaMessage<Header>,
) {
    if peers.is_empty() {
        return;
    }
    let encoded = msg.encode();
    for peer in peers {
        if exclude_peer == Some(*peer) {
            continue;
        }
        notification_service.send_sync_notification(peer, encoded.clone());
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;
    use sp_core::Pair as _;
    use sp_keystore::testing::MemoryKeystore;
    use sp_runtime::Digest;
    use subtensor_pq_consensus::{
        AuthorityRecord, ConsensusKeyProfile, authority_set_entry_root, descriptor_account_id,
        descriptor_initial_commitment, key_commitment,
        signing::{
            derive_descriptor, derive_public_key_with_base, resolve_wallet_identity,
            sign_grandpa_vote as raw_sign_vote,
        },
        verify_grandpa_equivocation_entry,
    };

    fn sign_grandpa_vote<H: Encode, N: Encode>(
        master_seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        generation: u64,
        vote: PqGrandpaVote<H, N>,
        round: RoundNumber,
        set_id: SetId,
        randomness: &[u8; 32],
    ) -> Result<SignedPqGrandpaVote<H, N>, &'static str> {
        raw_sign_vote(
            master_seed,
            profile,
            generation,
            vote,
            round,
            set_id,
            false,
            randomness,
        )
    }

    fn make_record(
        seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        weight: u64,
    ) -> (GrandpaAuthorityEntry, AuthorityWeight) {
        let (base_index, descriptor, active_public_key) =
            resolve_wallet_identity(seed, profile).unwrap();
        let next_commitment = if profile.is_rotating() {
            let pk1 = derive_public_key_with_base(seed, profile, base_index, 1).unwrap();
            Some(key_commitment(profile, pk1.as_slice()).unwrap())
        } else {
            None
        };
        let rec = AuthorityRecord {
            authority_id: descriptor_account_id(&descriptor),
            descriptor,
            generation: 0,
            current_commitment: descriptor_initial_commitment(&descriptor),
            active_public_key: Some(active_public_key),
            next_commitment,
        };
        (GrandpaAuthorityEntry::Registered(rec), weight)
    }

    fn dummy_header(number: u32, parent_hash: H256, digest: Digest) -> Header {
        Header::new(number, H256::zero(), H256::zero(), parent_hash, digest)
    }

    #[test]
    fn heterogeneous_four_validator_pq_grandpa_round_finalizes_and_detects_equivocation() {
        // Four validators spanning ALL THREE wallet/key families simultaneously:
        // V1: Quantum rotating (RotatingMlDsa65)
        // V2: Fixed quantum (FixedFalcon1024)
        // V3: Rotating classical (RotatingSr25519)
        // V4: Rotating classical (RotatingEd25519)
        let seeds = [[1u8; 32], [2u8; 32], [3u8; 32], [4u8; 32]];
        let profiles = [
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::FixedFalcon1024,
            ConsensusKeyProfile::RotatingSr25519,
            ConsensusKeyProfile::RotatingEd25519,
        ];
        let authorities: Vec<_> = seeds
            .iter()
            .zip(profiles.iter())
            .map(|(s, p)| make_record(s, *p, 1))
            .collect();

        let header = dummy_header(10, H256::repeat_byte(0xaa), Digest::default());
        let target_hash = header.hash();
        let set_id = 1u64;
        let round = 1u64;

        let mut state = PqGrandpaVoterState::new(set_id, round, authorities.clone()).unwrap();
        assert_eq!(state.threshold(), 3);

        // Two prevotes are NOT enough (2 < 3).
        for i in 0..2 {
            let pv = sign_grandpa_vote(
                &seeds[i],
                profiles[i],
                0,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::Prevote,
                    target_hash,
                    target_number: 10,
                },
                round,
                set_id,
                &[i as u8; 32],
            )
            .unwrap();
            assert_eq!(
                state.ingest_vote(round, set_id, pv),
                VoteIngestOutcome::Accepted
            );
        }
        assert_eq!(state.supermajority_prevote_target(), None);

        // Third prevote crosses >2/3 threshold!
        let pv3 = sign_grandpa_vote(
            &seeds[2],
            profiles[2],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 10,
            },
            round,
            set_id,
            &[2u8; 32],
        )
        .unwrap();
        assert_eq!(
            state.ingest_vote(round, set_id, pv3),
            VoteIngestOutcome::Accepted
        );
        assert_eq!(
            state.supermajority_prevote_target(),
            Some((target_hash, 10))
        );

        // Non-member vote rejected immediately without entering state.
        let outsider_seed = [99u8; 32];
        let outsider_pv = sign_grandpa_vote(
            &outsider_seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 10,
            },
            round,
            set_id,
            &[99u8; 32],
        )
        .unwrap();
        assert!(matches!(
            state.ingest_vote(round, set_id, outsider_pv),
            VoteIngestOutcome::Rejected(_)
        ));

        // Equivocation by V2 (FixedFalcon1024) on a conflicting block hash is caught immediately!
        let conflicting_pv = sign_grandpa_vote(
            &seeds[1],
            profiles[1],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash: H256::repeat_byte(0xff),
                target_number: 10,
            },
            round,
            set_id,
            &[77u8; 32],
        )
        .unwrap();
        let outcome = state.ingest_vote(round, set_id, conflicting_pv);
        let VoteIngestOutcome::Equivocation(proof) = outcome else {
            panic!("expected equivocation proof, got {outcome:?}");
        };
        assert!(verify_grandpa_equivocation_entry(&authorities[1].0, &proof));

        // Three precommits (V1 + V2 + V4) produce a verified justification!
        for i in [0usize, 1, 3] {
            let pc = sign_grandpa_vote(
                &seeds[i],
                profiles[i],
                0,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::Precommit,
                    target_hash,
                    target_number: 10,
                },
                round,
                set_id,
                &[(i + 10) as u8; 32],
            )
            .unwrap();
            assert_eq!(
                state.ingest_vote(round, set_id, pc),
                VoteIngestOutcome::Accepted
            );
        }
        let justification = state.try_build_justification::<Header>(Vec::new()).unwrap();
        assert!(justification.verify(set_id, &authorities).is_ok());

        // Tampering with set_id, removing one precommit, or corrupting a signature fails verify.
        assert!(justification.verify(set_id + 1, &authorities).is_err());
        let mut short = justification.clone();
        short.precommits.pop();
        assert!(short.verify(set_id, &authorities).is_err());
        let mut tampered = justification;
        let mut sig = tampered.precommits[0].signature.clone().into_inner();
        sig[0] ^= 0x01;
        tampered.precommits[0].signature = sig.try_into().unwrap();
        assert!(tampered.verify(set_id, &authorities).is_err());
    }

    #[test]
    fn pq_warp_sync_verifies_chained_set_transition_and_rejects_tampered_root() {
        // Set 0: Rotating classical Sr25519 + Fixed ML-DSA-65.
        let s0_a = [10u8; 32];
        let s0_b = [11u8; 32];
        let set0 = vec![
            make_record(&s0_a, ConsensusKeyProfile::RotatingSr25519, 1),
            make_record(&s0_b, ConsensusKeyProfile::FixedMlDsa65, 1),
        ];

        // Set 1: Pure quantum rotating ML-DSA-65 + Rotating Falcon-1024.
        let s1_a = [20u8; 32];
        let s1_b = [21u8; 32];
        let set1 = vec![
            make_record(&s1_a, ConsensusKeyProfile::RotatingMlDsa65, 1),
            make_record(&s1_b, ConsensusKeyProfile::RotatingFalcon1024, 1),
        ];
        let set1_digest_list: Vec<_> = set1.iter().map(|(r, w)| (r.authority_id(), *w)).collect();
        let set1_root = authority_set_entry_root(&set1);

        // Fragment 0: block #100 emits ScheduledChange -> set_id 1, finalized by set 0.
        let hdr100 = dummy_header(
            100,
            H256::repeat_byte(0x01),
            Digest {
                logs: vec![DigestItem::Consensus(
                    PQ_GRANDPA_ENGINE_ID,
                    PqGrandpaConsensusLog::ScheduledChange {
                        set_id: 1,
                        next_authorities: set1_digest_list,
                        pk_merkle_root: set1_root,
                        delay: 0,
                    }
                    .encode(),
                )],
            },
        );
        let h100 = hdr100.hash();
        let just100 = PqGrandpaJustification {
            round: 5,
            set_id: 0,
            target_hash: h100,
            target_number: 100,
            precommits: vec![
                sign_grandpa_vote(
                    &s0_a,
                    ConsensusKeyProfile::RotatingSr25519,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h100,
                        target_number: 100,
                    },
                    5,
                    0,
                    &[1u8; 32],
                )
                .unwrap(),
                sign_grandpa_vote(
                    &s0_b,
                    ConsensusKeyProfile::FixedMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h100,
                        target_number: 100,
                    },
                    5,
                    0,
                    &[2u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };

        // Fragment 1: block #250 finalized by set 1 (pure quantum rotating set!).
        let hdr250 = dummy_header(250, H256::repeat_byte(0x02), Digest::default());
        let h250 = hdr250.hash();
        let just250 = PqGrandpaJustification {
            round: 1,
            set_id: 1,
            target_hash: h250,
            target_number: 250,
            precommits: vec![
                sign_grandpa_vote(
                    &s1_a,
                    ConsensusKeyProfile::RotatingMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h250,
                        target_number: 250,
                    },
                    1,
                    1,
                    &[3u8; 32],
                )
                .unwrap(),
                sign_grandpa_vote(
                    &s1_b,
                    ConsensusKeyProfile::RotatingFalcon1024,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h250,
                        target_number: 250,
                    },
                    1,
                    1,
                    &[4u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };

        let proof = PqWarpSyncProof {
            fragments: vec![
                PqWarpSyncFragment {
                    header: hdr100,
                    justification: just100,
                    next_authorities: Some(set1.clone()),
                },
                PqWarpSyncFragment {
                    header: hdr250.clone(),
                    justification: just250,
                    next_authorities: None,
                },
            ],
            is_finished: true,
        };

        let (final_set, final_auths, final_hdr) =
            verify_pq_warp_sync_proof(0, &set0, &proof).unwrap();
        assert_eq!(final_set, 1);
        assert_eq!(final_auths, set1);
        assert_eq!(final_hdr, hdr250);

        // Substituting an authority record in fragment 0 fails the pk_merkle_root check.
        let mut tampered = proof;
        match &mut tampered.fragments[0].next_authorities.as_mut().unwrap()[0].0 {
            GrandpaAuthorityEntry::Registered(rec) => rec.current_commitment[0] ^= 0xff,
            GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id }
            | GrandpaAuthorityEntry::ClassicalEd25519 { authority_id } => authority_id[0] ^= 0xff,
        }
        assert!(verify_pq_warp_sync_proof(0, &set0, &tampered).is_err());
    }

    #[test]
    fn ghost_ancestry_aggregation_finalizes_common_ancestor_with_votes_ancestries() {
        let seeds = [[11u8; 32], [12u8; 32], [13u8; 32], [14u8; 32]];
        let profiles = [
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::FixedFalcon1024,
            ConsensusKeyProfile::RotatingSr25519,
            ConsensusKeyProfile::RotatingEd25519,
        ];
        let authorities: Vec<_> = seeds
            .iter()
            .zip(profiles.iter())
            .map(|(s, p)| make_record(s, *p, 1))
            .collect();

        // Build chain: #10 -> #11 -> #12 -> #13.
        let hdr10 = dummy_header(10, H256::repeat_byte(0x09), Digest::default());
        let h10 = hdr10.hash();
        let hdr11 = dummy_header(11, h10, Digest::default());
        let h11 = hdr11.hash();
        let hdr12 = dummy_header(12, h11, Digest::default());
        let h12 = hdr12.hash();
        let hdr13 = dummy_header(13, h12, Digest::default());
        let h13 = hdr13.hash();

        let mut headers = BTreeMap::new();
        headers.insert(h10, hdr10);
        headers.insert(h11, hdr11);
        headers.insert(h12, hdr12);
        headers.insert(h13, hdr13.clone());

        let set_id = 1u64;
        let round = 2u64;
        let mut state = PqGrandpaVoterState::new(set_id, round, authorities.clone()).unwrap();

        // Prevotes split across heights along the same chain: V1 -> #13, V2 -> #12, V3 -> #11, V4 -> #13.
        let pv_targets = [(h13, 13u32), (h12, 12u32), (h11, 11u32), (h13, 13u32)];
        for (i, (th, tn)) in pv_targets.into_iter().enumerate() {
            let pv = sign_grandpa_vote(
                &seeds[i],
                profiles[i],
                0,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::Prevote,
                    target_hash: th,
                    target_number: tn,
                },
                round,
                set_id,
                &[(i as u8) + 30; 32],
            )
            .unwrap();
            assert_eq!(
                state.ingest_vote(round, set_id, pv),
                VoteIngestOutcome::Accepted
            );
        }

        // Exact-match tally has no >2/3 winner, while GHOST ancestry aggregation resolves #12!
        assert_eq!(state.supermajority_prevote_target(), None);
        let ghost_pv = state.supermajority_prevote_target_with_ancestry(|h| {
            headers
                .get(&h)
                .and_then(|hdr| hdr.number().checked_sub(1).map(|p| (*hdr.parent_hash(), p)))
        });
        assert_eq!(ghost_pv, Some((h12, 12)));

        // Precommits also split across #13, #12, #11, #12 -> common supermajority ancestor is #12,
        // requiring hdr13 inside `votes_ancestries` so V1's precommit on #13 validates!
        let pc_targets = [(h13, 13u32), (h12, 12u32), (h11, 11u32), (h12, 12u32)];
        for (i, (th, tn)) in pc_targets.into_iter().enumerate() {
            let pc = sign_grandpa_vote(
                &seeds[i],
                profiles[i],
                0,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::Precommit,
                    target_hash: th,
                    target_number: tn,
                },
                round,
                set_id,
                &[(i as u8) + 40; 32],
            )
            .unwrap();
            assert_eq!(
                state.ingest_vote(round, set_id, pc),
                VoteIngestOutcome::Accepted
            );
        }

        let justification = state
            .try_build_justification_with_ancestry(|h| headers.get(&h).cloned())
            .unwrap();
        assert_eq!(justification.target_hash, h12);
        assert_eq!(justification.target_number, 12);
        assert_eq!(justification.precommits.len(), 3);
        assert!(justification.votes_ancestries.contains(&hdr13));
        assert!(justification.verify(set_id, &authorities).is_ok());
    }

    #[test]
    fn persisted_voter_wal_prevents_conflicting_vote_after_restart() {
        struct MemAuxStore(parking_lot::Mutex<BTreeMap<Vec<u8>, Vec<u8>>>);
        impl AuxStore for MemAuxStore {
            fn insert_aux<
                'a,
                'b: 'a,
                'c: 'a,
                I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
                D: IntoIterator<Item = &'a &'b [u8]>,
            >(
                &self,
                insert: I,
                delete: D,
            ) -> sp_blockchain::Result<()> {
                let mut map = self.0.lock();
                for (k, v) in insert {
                    map.insert(k.to_vec(), v.to_vec());
                }
                for k in delete {
                    map.remove(*k);
                }
                Ok(())
            }

            fn get_aux(&self, key: &[u8]) -> sp_blockchain::Result<Option<Vec<u8>>> {
                Ok(self.0.lock().get(key).cloned())
            }
        }

        let store = MemAuxStore(parking_lot::Mutex::new(BTreeMap::new()));
        let seed = [88u8; 32];
        let profile = ConsensusKeyProfile::RotatingMlDsa65;
        let vote_a = sign_grandpa_vote(
            &seed,
            profile,
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash: H256::repeat_byte(0xAA),
                target_number: 50,
            },
            7,
            1,
            &[1u8; 32],
        )
        .unwrap();
        let vote_b = sign_grandpa_vote(
            &seed,
            profile,
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash: H256::repeat_byte(0xBB),
                target_number: 50,
            },
            7,
            1,
            &[2u8; 32],
        )
        .unwrap();

        // Persist first vote before broadcasting.
        let mut wal = PersistedVoterState::new(1, 7);
        let saved_a = wal.record_own_vote(vote_a.clone()).unwrap();
        assert_eq!(saved_a.vote, vote_a.vote);
        wal.save(&store).unwrap();

        // Simulate restart: reload WAL and attempt to record a conflicting vote in the same round.
        let mut reloaded = PersistedVoterState::load(&store).unwrap().unwrap();
        assert_eq!(reloaded.set_id, 1);
        assert_eq!(reloaded.round, 7);
        let returned = reloaded.record_own_vote(vote_b).unwrap();
        // WAL MUST return the original vote_a and refuse to overwrite with conflicting vote_b.
        assert_eq!(returned.vote, vote_a.vote);
        assert_eq!(reloaded.own_prevotes.len(), 1);
    }

    #[test]
    fn wal_failure_never_caches_unsaved_vote_and_load_fails_closed() {
        struct WriteFailAuxStore;
        impl AuxStore for WriteFailAuxStore {
            fn insert_aux<
                'a,
                'b: 'a,
                'c: 'a,
                I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
                D: IntoIterator<Item = &'a &'b [u8]>,
            >(
                &self,
                _insert: I,
                _delete: D,
            ) -> sp_blockchain::Result<()> {
                Err(sp_blockchain::Error::Application(Box::new(
                    std::io::Error::other("simulated disk full"),
                )))
            }

            fn get_aux(&self, _key: &[u8]) -> sp_blockchain::Result<Option<Vec<u8>>> {
                Err(sp_blockchain::Error::Application(Box::new(
                    std::io::Error::other("simulated aux read error"),
                )))
            }
        }

        struct CorruptAuxStore;
        impl AuxStore for CorruptAuxStore {
            fn insert_aux<
                'a,
                'b: 'a,
                'c: 'a,
                I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
                D: IntoIterator<Item = &'a &'b [u8]>,
            >(
                &self,
                _insert: I,
                _delete: D,
            ) -> sp_blockchain::Result<()> {
                Ok(())
            }

            fn get_aux(&self, key: &[u8]) -> sp_blockchain::Result<Option<Vec<u8>>> {
                if key == PQ_GRANDPA_WAL_KEY {
                    Ok(Some(vec![0xff, 0xfe, 0xfd]))
                } else {
                    Ok(None)
                }
            }
        }

        let seed = [61u8; 32];
        let profile = ConsensusKeyProfile::FixedMlDsa65;
        let vote = sign_grandpa_vote(
            &seed,
            profile,
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Precommit,
                target_hash: H256::repeat_byte(0x11),
                target_number: 25,
            },
            3,
            1,
            &[5u8; 32],
        )
        .unwrap();
        let lock = VoterLock {
            round: 3,
            target_hash: H256::repeat_byte(0x11),
            target_number: 25,
        };

        let mut wal = PersistedVoterState::new(1, 3);
        let auth_id = vote.authority_id;
        assert!(
            wal.persist_vote_atomically(&WriteFailAuxStore, vote, Some(lock))
                .is_err()
        );
        // Failed AuxStore write MUST NOT leave the unsaved vote or lock cached in memory!
        assert!(wal.own_precommits.is_empty());
        assert!(wal.lock.is_none());
        assert!(
            wal.find_own_vote(PqGrandpaVoteKind::Precommit, &auth_id)
                .is_none()
        );

        // Both AuxStore read errors and corrupt WAL bytes MUST fail closed (`Err`), never `Ok(None)`.
        assert!(PersistedVoterState::load(&WriteFailAuxStore).is_err());
        assert!(PersistedVoterState::load(&CorruptAuxStore).is_err());
    }

    #[test]
    fn cross_round_bft_lock_prevents_conflicting_fork_finalization() {
        let seeds = [[51u8; 32], [52u8; 32], [53u8; 32], [54u8; 32]];
        let profiles = [
            ConsensusKeyProfile::FixedMlDsa65,
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::FixedFalcon1024,
            ConsensusKeyProfile::RotatingSr25519,
        ];
        let authorities: Vec<_> = seeds
            .iter()
            .zip(profiles.iter())
            .map(|(s, p)| make_record(s, *p, 1))
            .collect();

        // Build two conflicting forks off common ancestor #10:
        // Fork A: #10 -> #11a -> #12a
        // Fork B: #10 -> #11b -> #12b (longer than #11a!)
        let hdr10 = dummy_header(10, H256::repeat_byte(0x09), Digest::default());
        let h10 = hdr10.hash();
        let hdr11a = dummy_header(
            11,
            h10,
            Digest {
                logs: vec![DigestItem::Other(b"fork-a".to_vec())],
            },
        );
        let h11a = hdr11a.hash();
        let hdr12a = dummy_header(
            12,
            h11a,
            Digest {
                logs: vec![DigestItem::Other(b"fork-a-2".to_vec())],
            },
        );
        let h12a = hdr12a.hash();
        let hdr11b = dummy_header(
            11,
            h10,
            Digest {
                logs: vec![DigestItem::Other(b"fork-b".to_vec())],
            },
        );
        let h11b = hdr11b.hash();
        let hdr12b = dummy_header(
            12,
            h11b,
            Digest {
                logs: vec![DigestItem::Other(b"fork-b-2".to_vec())],
            },
        );
        let h12b = hdr12b.hash();

        let mut headers = BTreeMap::new();
        headers.insert(h10, hdr10);
        headers.insert(h11a, hdr11a);
        headers.insert(h12a, hdr12a);
        headers.insert(h11b, hdr11b);
        headers.insert(h12b, hdr12b);

        let parent_of = |h: H256| {
            headers
                .get(&h)
                .and_then(|hdr| hdr.number().checked_sub(1).map(|p| (*hdr.parent_hash(), p)))
        };

        // Validator locks on Fork A (#11a) in round 1 before precommitting.
        let mut wal_r1 = PersistedVoterState::new(1, 1);
        wal_r1.lock = Some(VoterLock {
            round: 1,
            target_hash: h11a,
            target_number: 11,
        });

        // Advancing to round 2 MUST preserve the persisted lock!
        let wal_r2 = wal_r1.advance_to_round(2);
        assert_eq!(wal_r2.round, 2);
        assert_eq!(wal_r2.lock, wal_r1.lock);

        // Even though competing Fork B (#12b) is longer, a locked validator refuses to prevote #12b
        // and instead prevotes its locked block (#11a)!
        assert_eq!(
            select_safe_prevote_target((h12b, 12), wal_r2.lock.as_ref(), parent_of),
            (h11a, 11)
        );
        // Extending the locked branch (#12a descends from #11a) IS permitted!
        assert_eq!(
            select_safe_prevote_target((h12a, 12), wal_r2.lock.as_ref(), parent_of),
            (h12a, 12)
        );
        // Same-round precommit on conflicting fork is strictly forbidden.
        assert!(next_lock_for_precommit(1, (h12b, 12), wal_r2.lock.as_ref(), parent_of).is_none());

        // Delayed-commit + ancestor-quorum safety test:
        // Suppose #12a obtained a delayed commit in round 1 (V1, V2 locked on #12a), and in
        // round 2 GHOST ancestry tallying selects common ancestor #10 (V1=#12a, V2=#12a, V4=#11b).
        // Precommitting on ancestor #10 in round 2 MUST preserve the stronger lock on #12a intact!
        let lock_12a = VoterLock {
            round: 1,
            target_hash: h12a,
            target_number: 12,
        };
        let next_on_ancestor =
            next_lock_for_precommit(2, (h10, 10), Some(&lock_12a), parent_of).unwrap();
        assert_eq!(
            next_on_ancestor, lock_12a,
            "ancestor quorum in later round must never weaken or replace a descendant lock"
        );
        // Finalizing ancestor #10 does NOT satisfy/clear the descendant lock on #12a!
        assert!(!is_chain_descendant_or_eq(
            h10,
            10,
            next_on_ancestor.target_hash,
            next_on_ancestor.target_number,
            parent_of
        ));
        // Therefore in round 3, locked validators STILL refuse conflicting sibling #11b and vote #12a!
        assert_eq!(
            select_safe_prevote_target((h11b, 11), Some(&next_on_ancestor), parent_of),
            (h12a, 12)
        );
        // Only finalizing #12a itself (or a descendant) satisfies the lock!
        assert!(is_chain_descendant_or_eq(
            h12a,
            12,
            next_on_ancestor.target_hash,
            next_on_ancestor.target_number,
            parent_of
        ));

        // Round advancement via timeout (`PrimaryPropose` for round 2) MUST require `> 2/3`
        // quorum (3 of 4), NEVER a single local timeout or `f + 1` timeout votes!
        let mut state = PqGrandpaVoterState::new(1, 1, authorities).unwrap();
        for i in 0..2 {
            let rc = sign_grandpa_vote(
                &seeds[i],
                profiles[i],
                0,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::PrimaryPropose,
                    target_hash: h11a,
                    target_number: 11,
                },
                2,
                1,
                &[(i as u8) + 1; 32],
            )
            .unwrap();
            assert_eq!(state.observe_future_vote(2, 1, rc), None);
        }
        // Third authenticated RoundChange vote crosses >2/3 quorum and authorizes round 2!
        let rc3 = sign_grandpa_vote(
            &seeds[2],
            profiles[2],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::PrimaryPropose,
                target_hash: h11a,
                target_number: 11,
            },
            2,
            1,
            &[3u8; 32],
        )
        .unwrap();
        assert_eq!(state.observe_future_vote(2, 1, rc3), Some(2));
    }

    #[test]
    fn authenticated_round_sync_recovers_arbitrary_split_without_commit() {
        let seeds = [[71u8; 32], [72u8; 32], [73u8; 32], [74u8; 32]];
        let profiles = [
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::FixedFalcon1024,
            ConsensusKeyProfile::RotatingSr25519,
            ConsensusKeyProfile::RotatingEd25519,
        ];
        let authorities: Vec<_> = seeds
            .iter()
            .zip(profiles.iter())
            .map(|(s, p)| make_record(s, *p, 1))
            .collect();

        let set_id = 1u64;
        let target_hash = H256::repeat_byte(0x42);

        // Simulate 4 validators restarting at 4 completely distinct rounds:
        // V1 @ round 5, V2 @ round 4, V3 @ round 3, V4 @ round 2 — with NO commit yet!
        let mut state_v4 = PqGrandpaVoterState::new(set_id, 2, authorities.clone()).unwrap();
        let mut state_v3 = PqGrandpaVoterState::new(set_id, 3, authorities).unwrap();
        assert_eq!(state_v4.f_plus_one_threshold(), 2);
        assert_eq!(state_v4.threshold(), 3);

        // A single validator (weight 1 < f + 1 = 2) at round 5 CANNOT pull V4 out of round 2.
        let v1_pv_r5 = sign_grandpa_vote(
            &seeds[0],
            profiles[0],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 10,
            },
            5,
            set_id,
            &[1u8; 32],
        )
        .unwrap();
        assert_eq!(
            state_v4.observe_future_vote(5, set_id, v1_pv_r5.clone()),
            None
        );

        // Forged signature from V2 at round 4 is rejected and CANNOT trigger sync.
        let mut forged_v2 = sign_grandpa_vote(
            &seeds[1],
            profiles[1],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 10,
            },
            4,
            set_id,
            &[2u8; 32],
        )
        .unwrap();
        let mut bad_sig = forged_v2.signature.clone().into_inner();
        bad_sig[0] ^= 0xff;
        forged_v2.signature = bad_sig.try_into().unwrap();
        assert_eq!(state_v4.observe_future_vote(4, set_id, forged_v2), None);

        // Valid authenticated Prevote from V2 at round 4 brings cumulative weight at >= 4
        // to V1 (round 5) + V2 (round 4) = 2 >= f + 1 -> immediately synchronizes V4 to round 4!
        let v2_pv_r4 = sign_grandpa_vote(
            &seeds[1],
            profiles[1],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 10,
            },
            4,
            set_id,
            &[3u8; 32],
        )
        .unwrap();
        assert_eq!(
            state_v4.observe_future_vote(4, set_id, v2_pv_r4.clone()),
            Some(4)
        );
        // Advancing V4 to round 4 automatically replays V2's buffered round-4 Prevote!
        assert!(state_v4.advance_round(4).is_empty());
        assert_eq!(state_v4.round(), 4);

        // V3 (at round 3) similarly syncs to round 4 upon observing V1 (round 5) + V2 (round 4)!
        assert_eq!(state_v3.observe_future_vote(5, set_id, v1_pv_r5), None);
        assert_eq!(state_v3.observe_future_vote(4, set_id, v2_pv_r4), Some(4));
        assert!(state_v3.advance_round(4).is_empty());

        // Now V2 (replayed), V3, and V4 converge in round 4 and achieve >2/3 Prevote quorum
        // with ZERO pre-existing commit!
        let v3_pv_r4 = sign_grandpa_vote(
            &seeds[2],
            profiles[2],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 10,
            },
            4,
            set_id,
            &[4u8; 32],
        )
        .unwrap();
        let v4_pv_r4 = sign_grandpa_vote(
            &seeds[3],
            profiles[3],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 10,
            },
            4,
            set_id,
            &[5u8; 32],
        )
        .unwrap();
        assert_eq!(
            state_v4.ingest_vote(4, set_id, v3_pv_r4),
            VoteIngestOutcome::Accepted
        );
        assert_eq!(
            state_v4.ingest_vote(4, set_id, v4_pv_r4),
            VoteIngestOutcome::Accepted
        );
        assert_eq!(
            state_v4.supermajority_prevote_target(),
            Some((target_hash, 10))
        );
    }

    #[test]
    fn authenticated_round_sync_bridges_arbitrary_10000_round_gap_without_commit() {
        let seeds = [[81u8; 32], [82u8; 32], [83u8; 32], [84u8; 32]];
        let profiles = [
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::FixedFalcon1024,
            ConsensusKeyProfile::RotatingSr25519,
            ConsensusKeyProfile::RotatingEd25519,
        ];
        let authorities: Vec<_> = seeds
            .iter()
            .zip(profiles.iter())
            .map(|(s, p)| make_record(s, *p, 1))
            .collect();

        let set_id = 1u64;
        let target_hash = H256::repeat_byte(0x99);
        let advanced_round = 10_005u64;

        // Advanced peers V1 and V2 are at round 10,005 (V3 offline -> weight 2 < 3, no commit!).
        let mut peer_state =
            PqGrandpaVoterState::new(set_id, advanced_round, authorities.clone()).unwrap();
        let v1_pv = sign_grandpa_vote(
            &seeds[0],
            profiles[0],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 500,
            },
            advanced_round,
            set_id,
            &[1u8; 32],
        )
        .unwrap();
        let v2_pv = sign_grandpa_vote(
            &seeds[1],
            profiles[1],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 500,
            },
            advanced_round,
            set_id,
            &[2u8; 32],
        )
        .unwrap();
        assert_eq!(
            peer_state.ingest_vote(advanced_round, set_id, v1_pv),
            VoteIngestOutcome::Accepted
        );
        assert_eq!(
            peer_state.ingest_vote(advanced_round, set_id, v2_pv),
            VoteIngestOutcome::Accepted
        );

        // Resumed lagging validator V4 starts at round 2 (> 10,000 rounds behind, far outside 64!)
        // with a persisted VoterLock that MUST survive the jump.
        let mut lagging_v4 = PqGrandpaVoterState::new(set_id, 2, authorities).unwrap();
        let mut wal_v4 = PersistedVoterState::new(set_id, 2);
        let original_lock = VoterLock {
            round: 1,
            target_hash: H256::repeat_byte(0x11),
            target_number: 100,
        };
        wal_v4.lock = Some(original_lock.clone());

        // Single Byzantine authority at round 999,999 cannot pull lagging_v4 forward.
        let byz_vote = sign_grandpa_vote(
            &seeds[2],
            profiles[2],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash: H256::repeat_byte(0xee),
                target_number: 500,
            },
            999_999,
            set_id,
            &[9u8; 32],
        )
        .unwrap();
        assert_eq!(
            lagging_v4.observe_future_vote(999_999, set_id, byz_vote),
            None
        );

        // Peer responds to CatchUpRequest(round=2) with bounded verified active votes from round 10,005.
        let catch_up_votes = peer_state.catch_up_active_votes(2);
        assert_eq!(catch_up_votes.len(), 2);

        let mut synced_round = None;
        for (vote_round, vote) in catch_up_votes {
            if let Some(r) = lagging_v4.observe_future_vote(vote_round, set_id, vote) {
                synced_round = Some(r);
            }
        }
        assert_eq!(synced_round, Some(advanced_round));

        // Lagging V4 advances 10,003 rounds in one step, preserving its lock and replaying V1+V2!
        let next_wal = wal_v4.advance_to_round(advanced_round);
        assert_eq!(next_wal.round, advanced_round);
        assert_eq!(next_wal.lock, Some(original_lock));
        assert!(lagging_v4.advance_round(advanced_round).is_empty());
        assert_eq!(lagging_v4.round(), advanced_round);

        // V4 adds its own round 10,005 Prevote -> >2/3 quorum restored without any prior commit!
        let v4_pv = sign_grandpa_vote(
            &seeds[3],
            profiles[3],
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 500,
            },
            advanced_round,
            set_id,
            &[4u8; 32],
        )
        .unwrap();
        assert_eq!(
            lagging_v4.ingest_vote(advanced_round, set_id, v4_pv),
            VoteIngestOutcome::Accepted
        );
        assert_eq!(
            lagging_v4.supermajority_prevote_target(),
            Some((target_hash, 500))
        );
    }

    #[test]
    fn pq_warp_sync_honors_delayed_set_transition_and_rejects_skipped_enactment() {
        let s0_a = [30u8; 32];
        let s0_b = [31u8; 32];
        let set0 = vec![
            make_record(&s0_a, ConsensusKeyProfile::RotatingSr25519, 1),
            make_record(&s0_b, ConsensusKeyProfile::FixedMlDsa65, 1),
        ];

        let s1_a = [40u8; 32];
        let s1_b = [41u8; 32];
        let set1 = vec![
            make_record(&s1_a, ConsensusKeyProfile::RotatingMlDsa65, 1),
            make_record(&s1_b, ConsensusKeyProfile::RotatingFalcon1024, 1),
        ];
        let set1_digest_list: Vec<_> = set1.iter().map(|(r, w)| (r.authority_id(), *w)).collect();
        let set1_root = authority_set_entry_root(&set1);

        let sign_commit = |set_id: SetId,
                           round: RoundNumber,
                           hdr: &Header,
                           a_seed: &[u8; 32],
                           a_prof: ConsensusKeyProfile,
                           b_seed: &[u8; 32],
                           b_prof: ConsensusKeyProfile| {
            let h = hdr.hash();
            let n = *hdr.number();
            PqGrandpaJustification {
                round,
                set_id,
                target_hash: h,
                target_number: n,
                precommits: vec![
                    sign_grandpa_vote(
                        a_seed,
                        a_prof,
                        0,
                        PqGrandpaVote {
                            kind: PqGrandpaVoteKind::Precommit,
                            target_hash: h,
                            target_number: n,
                        },
                        round,
                        set_id,
                        &[1u8; 32],
                    )
                    .unwrap(),
                    sign_grandpa_vote(
                        b_seed,
                        b_prof,
                        0,
                        PqGrandpaVote {
                            kind: PqGrandpaVoteKind::Precommit,
                            target_hash: h,
                            target_number: n,
                        },
                        round,
                        set_id,
                        &[2u8; 32],
                    )
                    .unwrap(),
                ],
                votes_ancestries: Vec::new(),
            }
        };

        // Block #100 schedules set_id = 1 with delay = 5 (enacts at block #105).
        let hdr100 = dummy_header(
            100,
            H256::repeat_byte(0x10),
            Digest {
                logs: vec![DigestItem::Consensus(
                    PQ_GRANDPA_ENGINE_ID,
                    PqGrandpaConsensusLog::ScheduledChange {
                        set_id: 1,
                        next_authorities: set1_digest_list,
                        pk_merkle_root: set1_root,
                        delay: 5,
                    }
                    .encode(),
                )],
            },
        );
        let just100 = sign_commit(
            0,
            2,
            &hdr100,
            &s0_a,
            ConsensusKeyProfile::RotatingSr25519,
            &s0_b,
            ConsensusKeyProfile::FixedMlDsa65,
        );

        // Block #105 (enactment block) MUST be finalized by set 0 before set 1 takes over.
        let hdr105 = dummy_header(105, H256::repeat_byte(0x15), Digest::default());
        let just105_set0 = sign_commit(
            0,
            3,
            &hdr105,
            &s0_a,
            ConsensusKeyProfile::RotatingSr25519,
            &s0_b,
            ConsensusKeyProfile::FixedMlDsa65,
        );
        let just105_set1 = sign_commit(
            1,
            1,
            &hdr105,
            &s1_a,
            ConsensusKeyProfile::RotatingMlDsa65,
            &s1_b,
            ConsensusKeyProfile::RotatingFalcon1024,
        );

        // Block #110 is finalized by set 1 after enactment at #105.
        let hdr110 = dummy_header(110, H256::repeat_byte(0x20), Digest::default());
        let just110_set1 = sign_commit(
            1,
            2,
            &hdr110,
            &s1_a,
            ConsensusKeyProfile::RotatingMlDsa65,
            &s1_b,
            ConsensusKeyProfile::RotatingFalcon1024,
        );

        // Valid 3-fragment delayed transition succeeds!
        let valid_proof = PqWarpSyncProof {
            fragments: vec![
                PqWarpSyncFragment {
                    header: hdr100.clone(),
                    justification: just100.clone(),
                    next_authorities: Some(set1.clone()),
                },
                PqWarpSyncFragment {
                    header: hdr105.clone(),
                    justification: just105_set0,
                    next_authorities: None,
                },
                PqWarpSyncFragment {
                    header: hdr110.clone(),
                    justification: just110_set1.clone(),
                    next_authorities: None,
                },
            ],
            is_finished: true,
        };
        let (final_set, final_auths, final_hdr) =
            verify_pq_warp_sync_proof(0, &set0, &valid_proof).unwrap();
        assert_eq!(final_set, 1);
        assert_eq!(final_auths, set1);
        assert_eq!(final_hdr, hdr110);

        // Skipping enactment block #105 (jumping from #100 -> #110) must fail!
        let skipped_proof = PqWarpSyncProof {
            fragments: vec![
                PqWarpSyncFragment {
                    header: hdr100.clone(),
                    justification: just100.clone(),
                    next_authorities: Some(set1.clone()),
                },
                PqWarpSyncFragment {
                    header: hdr110.clone(),
                    justification: just110_set1.clone(),
                    next_authorities: None,
                },
            ],
            is_finished: true,
        };
        assert!(verify_pq_warp_sync_proof(0, &set0, &skipped_proof).is_err());

        // Signing enactment block #105 prematurely with set 1 (instead of set 0) must fail!
        let premature_set1_proof = PqWarpSyncProof {
            fragments: vec![
                PqWarpSyncFragment {
                    header: hdr100,
                    justification: just100,
                    next_authorities: Some(set1),
                },
                PqWarpSyncFragment {
                    header: hdr105,
                    justification: just105_set1,
                    next_authorities: None,
                },
                PqWarpSyncFragment {
                    header: hdr110,
                    justification: just110_set1,
                    next_authorities: None,
                },
            ],
            is_finished: true,
        };
        assert!(verify_pq_warp_sync_proof(0, &set0, &premature_set1_proof).is_err());
    }

    #[test]
    fn mixed_classical_stateless_fixed_pq_and_registered_rotating_round_and_warp_sync() {
        // Unified 4-validator mixed set spanning ALL THREE on-chain resolution classes:
        // V1: Classical Ed25519 (signed through standard Substrate Keystore!)
        // V2: Stateless FixedMlDsa65 (ZERO registration — verified via revealed public key!)
        // V3: Stateless FixedFalcon1024 (ZERO registration — verified via revealed public key!)
        // V4: Registered RotatingMlDsa65 (signed through PqKeystore!)
        let classical_ks: KeystorePtr = Arc::new(MemoryKeystore::new());
        let ed_seed = "//Alice";
        let ed_pair = sp_core::ed25519::Pair::from_string(ed_seed, None).unwrap();
        let ed_pub = ed_pair.public();
        classical_ks
            .insert(sp_runtime::key_types::GRANDPA, ed_seed, ed_pub.as_ref())
            .unwrap();
        let v1_entry = GrandpaAuthorityEntry::ClassicalEd25519 {
            authority_id: ed_pub.0,
        };

        let pq_ks = PqKeystore::new_in_memory();
        let off_curve_seed_for = |tag: u8, profile: ConsensusKeyProfile| -> [u8; 32] {
            for attempt in 0u32..4096 {
                let mut seed = [tag; 32];
                seed[0..4].copy_from_slice(&attempt.to_le_bytes());
                let desc = derive_descriptor(&seed, profile).unwrap();
                if subtensor_pq_consensus::descriptor_is_off_curve(&desc) {
                    return seed;
                }
            }
            panic!("failed to find off-curve seed for {profile:?}");
        };
        let seed_v2 = [0xA2u8; 32];
        let seed_v3 = [0xA3u8; 32];
        let seed_v4 = off_curve_seed_for(0xA4, ConsensusKeyProfile::RotatingMlDsa65);
        let v2_id = pq_ks
            .insert_session_seed(
                subtensor_pq_consensus::ConsensusRole::Grandpa,
                ConsensusKeyProfile::FixedMlDsa65,
                seed_v2,
                None,
            )
            .unwrap();
        let v3_id = pq_ks
            .insert_session_seed(
                subtensor_pq_consensus::ConsensusRole::Grandpa,
                ConsensusKeyProfile::FixedFalcon1024,
                seed_v3,
                None,
            )
            .unwrap();
        let v4_id = pq_ks
            .insert_session_seed(
                subtensor_pq_consensus::ConsensusRole::Grandpa,
                ConsensusKeyProfile::RotatingMlDsa65,
                seed_v4,
                None,
            )
            .unwrap();

        let v2_entry = GrandpaAuthorityEntry::UnregisteredOffCurve {
            authority_id: v2_id,
        };
        let v3_entry = GrandpaAuthorityEntry::UnregisteredOffCurve {
            authority_id: v3_id,
        };
        // Zero-registration off-curve RotatingMlDsa65 voting at generation 0!
        let v4_entry = GrandpaAuthorityEntry::UnregisteredOffCurve {
            authority_id: v4_id,
        };

        let mixed_set = vec![
            (v1_entry.clone(), 1u64),
            (v2_entry.clone(), 1u64),
            (v3_entry.clone(), 1u64),
            (v4_entry.clone(), 1u64),
        ];

        for (entry, _) in &mixed_set {
            assert!(has_local_grandpa_key(entry, &pq_ks, &classical_ks));
        }

        // Next set (set_id = 2): pure PQ set (Unregistered FixedFalcon1024 + Unregistered off-curve RotatingFalcon1024).
        let seed_s2_a = [0xB1u8; 32];
        let seed_s2_b = off_curve_seed_for(0xB2, ConsensusKeyProfile::RotatingFalcon1024);
        let s2_a_id = pq_ks
            .insert_session_seed(
                subtensor_pq_consensus::ConsensusRole::Grandpa,
                ConsensusKeyProfile::FixedFalcon1024,
                seed_s2_a,
                None,
            )
            .unwrap();
        let s2_b_id = pq_ks
            .insert_session_seed(
                subtensor_pq_consensus::ConsensusRole::Grandpa,
                ConsensusKeyProfile::RotatingFalcon1024,
                seed_s2_b,
                None,
            )
            .unwrap();
        let set2 = vec![
            (
                GrandpaAuthorityEntry::UnregisteredOffCurve {
                    authority_id: s2_a_id,
                },
                1u64,
            ),
            (
                GrandpaAuthorityEntry::UnregisteredOffCurve {
                    authority_id: s2_b_id,
                },
                1u64,
            ),
        ];
        let set2_digest_list: Vec<_> = set2.iter().map(|(e, w)| (e.authority_id(), *w)).collect();
        let set2_root = authority_set_entry_root(&set2);

        let hdr50 = dummy_header(
            50,
            H256::repeat_byte(0x33),
            Digest {
                logs: vec![DigestItem::Consensus(
                    PQ_GRANDPA_ENGINE_ID,
                    PqGrandpaConsensusLog::ScheduledChange {
                        set_id: 2,
                        next_authorities: set2_digest_list,
                        pk_merkle_root: set2_root,
                        delay: 0,
                    }
                    .encode(),
                )],
            },
        );
        let h50 = hdr50.hash();

        let mut state = PqGrandpaVoterState::new(1, 1, mixed_set.clone()).unwrap();
        assert_eq!(state.threshold(), 3);

        // Prevotes from V1 (Classical Ed25519), V2 (Stateless FixedMlDsa65), and V4 (Registered RotatingMlDsa65).
        for entry in [&v1_entry, &v2_entry, &v4_entry] {
            let pv = sign_local_grandpa_vote(
                entry,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::Prevote,
                    target_hash: h50,
                    target_number: 50,
                },
                1,
                1,
                &pq_ks,
                &classical_ks,
            )
            .unwrap();
            assert_eq!(state.ingest_vote(1, 1, pv), VoteIngestOutcome::Accepted);
        }
        assert_eq!(state.supermajority_prevote_target(), Some((h50, 50)));

        // Equivocation detection works for ALL THREE classes (classical Ed25519, stateless fixed PQ, registered rotating)!
        for (idx, entry) in [
            (0usize, &v1_entry),
            (1usize, &v2_entry),
            (3usize, &v4_entry),
        ] {
            let eq_vote = sign_local_grandpa_vote(
                entry,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::Prevote,
                    target_hash: H256::repeat_byte(0xEE),
                    target_number: 50,
                },
                1,
                1,
                &pq_ks,
                &classical_ks,
            )
            .unwrap();
            let VoteIngestOutcome::Equivocation(proof) = state.ingest_vote(1, 1, eq_vote) else {
                panic!("expected equivocation proof for mixed validator #{idx}");
            };
            assert!(verify_grandpa_equivocation_entry(&mixed_set[idx].0, &proof));
        }

        // Precommits from V1 (Classical Ed25519), V2 (Stateless FixedMlDsa65), and V3 (Stateless FixedFalcon1024).
        for entry in [&v1_entry, &v2_entry, &v3_entry] {
            let pc = sign_local_grandpa_vote(
                entry,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::Precommit,
                    target_hash: h50,
                    target_number: 50,
                },
                1,
                1,
                &pq_ks,
                &classical_ks,
            )
            .unwrap();
            assert_eq!(state.ingest_vote(1, 1, pc), VoteIngestOutcome::Accepted);
        }
        let just50 = state.try_build_justification::<Header>(Vec::new()).unwrap();
        assert!(just50.verify(1, &mixed_set).is_ok());

        // Block #75 finalized by set 2 (pure PQ!).
        let hdr75 = dummy_header(75, H256::repeat_byte(0x44), Digest::default());
        let h75 = hdr75.hash();
        let mut state2 = PqGrandpaVoterState::new(2, 1, set2.clone()).unwrap();
        for (entry, _) in &set2 {
            let pc = sign_local_grandpa_vote(
                entry,
                PqGrandpaVote {
                    kind: PqGrandpaVoteKind::Precommit,
                    target_hash: h75,
                    target_number: 75,
                },
                1,
                2,
                &pq_ks,
                &classical_ks,
            )
            .unwrap();
            assert_eq!(state2.ingest_vote(1, 2, pc), VoteIngestOutcome::Accepted);
        }
        let just75 = state2
            .try_build_justification::<Header>(Vec::new())
            .unwrap();
        assert!(just75.verify(2, &set2).is_ok());

        // Warp-sync proof transitions cleanly from mixed set 1 -> pure PQ set 2!
        let proof = PqWarpSyncProof {
            fragments: vec![
                PqWarpSyncFragment {
                    header: hdr50,
                    justification: just50,
                    next_authorities: Some(set2.clone()),
                },
                PqWarpSyncFragment {
                    header: hdr75.clone(),
                    justification: just75,
                    next_authorities: None,
                },
            ],
            is_finished: true,
        };
        let (final_set, final_auths, final_hdr) =
            verify_pq_warp_sync_proof(1, &mixed_set, &proof).unwrap();
        assert_eq!(final_set, 2);
        assert_eq!(final_auths, set2);
        assert_eq!(final_hdr, hdr75);

        // Sanity-check stateless ID matches derive_descriptor.
        let desc_v2 = derive_descriptor(&seed_v2, ConsensusKeyProfile::FixedMlDsa65).unwrap();
        assert_eq!(descriptor_account_id(&desc_v2), v2_id);
    }

    #[derive(Clone)]
    struct MockBlockState {
        pq_active: bool,
        set_id: SetId,
        authorities: Vec<(GrandpaAuthorityEntry, AuthorityWeight)>,
    }

    struct MockChainInner {
        headers: BTreeMap<H256, Header>,
        by_number: BTreeMap<u32, H256>,
        justifications: BTreeMap<H256, sp_runtime::Justifications>,
        states: BTreeMap<H256, MockBlockState>,
        aux: BTreeMap<Vec<u8>, Vec<u8>>,
        finalized_hash: H256,
        finalized_number: u32,
        best_hash: H256,
        best_number: u32,
        finalized_calls: Vec<(H256, Option<sp_runtime::Justification>)>,
    }

    struct MockPqClient {
        inner: Mutex<MockChainInner>,
    }

    impl MockPqClient {
        fn new(genesis: Header, genesis_state: MockBlockState) -> Self {
            let hash = genesis.hash();
            let mut headers = BTreeMap::new();
            let mut by_number = BTreeMap::new();
            let mut states = BTreeMap::new();
            headers.insert(hash, genesis);
            by_number.insert(0, hash);
            states.insert(hash, genesis_state);
            Self {
                inner: Mutex::new(MockChainInner {
                    headers,
                    by_number,
                    justifications: BTreeMap::new(),
                    states,
                    aux: BTreeMap::new(),
                    finalized_hash: hash,
                    finalized_number: 0,
                    best_hash: hash,
                    best_number: 0,
                    finalized_calls: Vec::new(),
                }),
            }
        }

        fn insert_block(&self, header: Header, state: MockBlockState) -> H256 {
            let hash = header.hash();
            let number = *header.number();
            let mut inner = self.inner.lock();
            inner.headers.insert(hash, header);
            inner.by_number.insert(number, hash);
            inner.states.insert(hash, state);
            if number >= inner.best_number {
                inner.best_number = number;
                inner.best_hash = hash;
            }
            hash
        }

        fn mark_finalized(&self, hash: H256, justification: Option<sp_runtime::Justification>) {
            let mut inner = self.inner.lock();
            let number = *inner.headers.get(&hash).unwrap().number();
            if let Some(j) = justification {
                inner
                    .justifications
                    .entry(hash)
                    .and_modify(|existing| {
                        existing.append(j.clone());
                    })
                    .or_insert_with(|| sp_runtime::Justifications::from(j));
            }
            inner.finalized_hash = hash;
            inner.finalized_number = number;
        }

        fn prune_state(&self, hash: H256) {
            self.inner.lock().states.remove(&hash);
        }
    }

    struct MockRuntimeApi {
        client: Arc<MockPqClient>,
    }

    impl sp_api::ProvideRuntimeApi<Block> for MockPqClient {
        type Api = MockRuntimeApi;

        fn runtime_api(&self) -> sp_api::ApiRef<'_, Self::Api> {
            unreachable!("call via Arc<MockPqClient>")
        }
    }

    struct MockClientHandle(Arc<MockPqClient>);

    impl sp_api::ProvideRuntimeApi<Block> for MockClientHandle {
        type Api = MockRuntimeApi;

        fn runtime_api(&self) -> sp_api::ApiRef<'_, Self::Api> {
            MockRuntimeApi {
                client: Arc::clone(&self.0),
            }
            .into()
        }
    }

    impl HeaderBackend<Block> for MockClientHandle {
        fn header(&self, hash: H256) -> sp_blockchain::Result<Option<Header>> {
            Ok(self.0.inner.lock().headers.get(&hash).cloned())
        }

        fn info(&self) -> Info<Block> {
            let inner = self.0.inner.lock();
            let genesis_hash = *inner.by_number.get(&0).unwrap();
            Info {
                best_hash: inner.best_hash,
                best_number: inner.best_number,
                genesis_hash,
                finalized_hash: inner.finalized_hash,
                finalized_number: inner.finalized_number,
                finalized_state: Some((inner.finalized_hash, inner.finalized_number)),
                number_leaves: 1,
                block_gap: None,
            }
        }

        fn status(&self, hash: H256) -> sp_blockchain::Result<BlockStatus> {
            if self.0.inner.lock().headers.contains_key(&hash) {
                Ok(BlockStatus::InChain)
            } else {
                Ok(BlockStatus::Unknown)
            }
        }

        fn number(&self, hash: H256) -> sp_blockchain::Result<Option<u32>> {
            Ok(self.0.inner.lock().headers.get(&hash).map(|h| *h.number()))
        }

        fn hash(&self, number: u32) -> sp_blockchain::Result<Option<H256>> {
            Ok(self.0.inner.lock().by_number.get(&number).copied())
        }
    }

    impl BlockBackend<Block> for MockClientHandle {
        fn block_body(
            &self,
            _hash: H256,
        ) -> sp_blockchain::Result<Option<Vec<<Block as BlockT>::Extrinsic>>> {
            Ok(Some(Vec::new()))
        }

        fn block_indexed_body(&self, _hash: H256) -> sp_blockchain::Result<Option<Vec<Vec<u8>>>> {
            Ok(None)
        }

        fn block(
            &self,
            _hash: H256,
        ) -> sp_blockchain::Result<Option<sp_runtime::generic::SignedBlock<Block>>> {
            Ok(None)
        }

        fn block_status(&self, hash: H256) -> sp_blockchain::Result<sp_consensus::BlockStatus> {
            if self.0.inner.lock().headers.contains_key(&hash) {
                Ok(sp_consensus::BlockStatus::InChainWithState)
            } else {
                Ok(sp_consensus::BlockStatus::Unknown)
            }
        }

        fn justifications(
            &self,
            hash: H256,
        ) -> sp_blockchain::Result<Option<sp_runtime::Justifications>> {
            Ok(self.0.inner.lock().justifications.get(&hash).cloned())
        }

        fn block_hash(&self, number: u32) -> sp_blockchain::Result<Option<H256>> {
            Ok(self.0.inner.lock().by_number.get(&number).copied())
        }

        fn indexed_transaction(&self, _hash: H256) -> sp_blockchain::Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn has_indexed_transaction(&self, _hash: H256) -> sp_blockchain::Result<bool> {
            Ok(false)
        }

        fn requires_full_sync(&self) -> bool {
            false
        }
    }

    impl AuxStore for MockClientHandle {
        fn insert_aux<
            'a,
            'b: 'a,
            'c: 'a,
            I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
            D: IntoIterator<Item = &'a &'b [u8]>,
        >(
            &self,
            insert: I,
            delete: D,
        ) -> sp_blockchain::Result<()> {
            let mut inner = self.0.inner.lock();
            for (k, v) in insert {
                inner.aux.insert(k.to_vec(), v.to_vec());
            }
            for k in delete {
                inner.aux.remove(*k);
            }
            Ok(())
        }

        fn get_aux(&self, key: &[u8]) -> sp_blockchain::Result<Option<Vec<u8>>> {
            Ok(self.0.inner.lock().aux.get(key).cloned())
        }
    }

    impl Finalizer<Block, crate::client::FullBackend> for MockClientHandle {
        fn apply_finality(
            &self,
            _operation: &mut ClientImportOperation<Block, crate::client::FullBackend>,
            _block: H256,
            _justification: Option<sp_runtime::Justification>,
            _notify: bool,
        ) -> sp_blockchain::Result<()> {
            Ok(())
        }

        fn finalize_block(
            &self,
            block: H256,
            justification: Option<sp_runtime::Justification>,
            _notify: bool,
        ) -> sp_blockchain::Result<()> {
            let mut inner = self.0.inner.lock();
            let number = *inner
                .headers
                .get(&block)
                .ok_or_else(|| sp_blockchain::Error::UnknownBlock(format!("{block:?}")))?
                .number();
            inner.finalized_calls.push((block, justification.clone()));
            if let Some(j) = justification {
                inner
                    .justifications
                    .entry(block)
                    .and_modify(|existing| {
                        let _ = existing.append(j.clone());
                    })
                    .or_insert_with(|| sp_runtime::Justifications::from(j));
            }
            inner.finalized_hash = block;
            inner.finalized_number = number;
            Ok(())
        }
    }

    sp_api::mock_impl_runtime_apis! {
        impl PqGrandpaApi<Block> for MockRuntimeApi {
            #[advanced]
            fn is_unified_grandpa_active(&self, at: H256) -> Result<bool, sp_api::ApiError> {
                let inner = self.client.inner.lock();
                let st = inner.states.get(&at).ok_or_else(|| {
                    sp_api::ApiError::Application(Box::from(format!("missing state {at:?}")))
                })?;
                Ok(st.pq_active)
            }

            #[advanced]
            fn grandpa_set_id(&self, at: H256) -> Result<SetId, sp_api::ApiError> {
                let inner = self.client.inner.lock();
                let st = inner.states.get(&at).ok_or_else(|| {
                    sp_api::ApiError::Application(Box::from(format!("missing state {at:?}")))
                })?;
                Ok(st.set_id)
            }

            #[advanced]
            fn grandpa_pk_merkle_root(&self, at: H256) -> Result<[u8; 32], sp_api::ApiError> {
                let inner = self.client.inner.lock();
                let st = inner.states.get(&at).ok_or_else(|| {
                    sp_api::ApiError::Application(Box::from(format!("missing state {at:?}")))
                })?;
                Ok(authority_set_entry_root(&st.authorities))
            }

            #[advanced]
            fn grandpa_authorities(
                &self,
                at: H256,
            ) -> Result<Vec<(GrandpaAuthorityEntry, AuthorityWeight)>, sp_api::ApiError> {
                let inner = self.client.inner.lock();
                let st = inner.states.get(&at).ok_or_else(|| {
                    sp_api::ApiError::Application(Box::from(format!("missing state {at:?}")))
                })?;
                Ok(st.authorities.clone())
            }

            fn submit_pq_grandpa_equivocation(
                _proof: PqGrandpaEquivocationProof<H256, u32>,
            ) -> Option<()> {
                Some(())
            }
        }
    }

    #[derive(Debug)]
    struct DummyNotificationService {
        protocol: ProtocolName,
        sent: usize,
        messages: Vec<(PeerId, Vec<u8>)>,
    }

    #[async_trait::async_trait]
    impl NotificationService for DummyNotificationService {
        async fn open_substream(&mut self, _peer: PeerId) -> Result<(), ()> {
            Ok(())
        }

        async fn close_substream(&mut self, _peer: PeerId) -> Result<(), ()> {
            Ok(())
        }

        fn send_sync_notification(&mut self, peer: &PeerId, notification: Vec<u8>) {
            self.sent = self.sent.saturating_add(1);
            self.messages.push((*peer, notification));
        }

        async fn send_async_notification(
            &mut self,
            _peer: &PeerId,
            _notification: Vec<u8>,
        ) -> Result<(), sc_network::error::Error> {
            Ok(())
        }

        async fn set_handshake(&mut self, _handshake: Vec<u8>) -> Result<(), ()> {
            Ok(())
        }

        fn try_set_handshake(&mut self, _handshake: Vec<u8>) -> Result<(), ()> {
            Ok(())
        }

        async fn next_event(&mut self) -> Option<NotificationEvent> {
            None
        }

        fn clone(&mut self) -> Result<Box<dyn NotificationService>, ()> {
            Ok(Box::new(DummyNotificationService {
                protocol: self.protocol.clone(),
                sent: 0,
                messages: Vec::new(),
            }))
        }

        fn protocol(&self) -> &ProtocolName {
            &self.protocol
        }

        fn message_sink(
            &self,
            _peer: &PeerId,
        ) -> Option<Box<dyn sc_network::service::traits::MessageSink>> {
            None
        }
    }

    struct MockLegacyWarpProvider {
        proof_to_serve: Mutex<Vec<u8>>,
        verify_result: Mutex<Option<(SetId, LegacyGrandpaAuthorityList, H256)>>,
    }

    impl WarpSyncProvider<Block> for MockLegacyWarpProvider {
        fn generate(
            &self,
            _start: H256,
        ) -> Result<EncodedProof, Box<dyn std::error::Error + Send + Sync>> {
            Ok(EncodedProof(self.proof_to_serve.lock().clone()))
        }

        fn verify(
            &self,
            _proof: &EncodedProof,
            set_id: SetId,
            authorities: LegacyGrandpaAuthorityList,
        ) -> Result<VerificationResult<Block>, Box<dyn std::error::Error + Send + Sync>> {
            if let Some((next_set, next_auths, hash)) = self.verify_result.lock().clone() {
                return Ok(VerificationResult::Partial(next_set, next_auths, hash));
            }
            Ok(VerificationResult::Partial(
                set_id,
                authorities,
                H256::zero(),
            ))
        }

        fn current_authorities(&self) -> LegacyGrandpaAuthorityList {
            Vec::new()
        }
    }

    #[test]
    fn finalize_with_justification_rejects_retiring_set_past_handoff_boundary() {
        let s1 = [0xC1u8; 32];
        let s2 = [0xC2u8; 32];
        let set1 = vec![make_record(&s1, ConsensusKeyProfile::FixedMlDsa65, 1)];
        let set2 = vec![make_record(&s2, ConsensusKeyProfile::FixedFalcon1024, 1)];
        let set2_digest: Vec<_> = set2.iter().map(|(e, w)| (e.authority_id(), *w)).collect();
        let set2_root = authority_set_entry_root(&set2);

        let genesis = dummy_header(0, H256::zero(), Digest::default());
        let h0 = genesis.hash();
        let raw_client = Arc::new(MockPqClient::new(
            genesis,
            MockBlockState {
                pq_active: true,
                set_id: 1,
                authorities: set1.clone(),
            },
        ));

        // Block #1 enacts the handoff from set 1 -> set 2 (pre-state at #0 is set 1; post-state at #1 is set 2).
        let hdr1 = dummy_header(
            1,
            h0,
            Digest {
                logs: vec![DigestItem::Consensus(
                    PQ_GRANDPA_ENGINE_ID,
                    PqGrandpaConsensusLog::ScheduledChange {
                        set_id: 2,
                        next_authorities: set2_digest,
                        pk_merkle_root: set2_root,
                        delay: 0,
                    }
                    .encode(),
                )],
            },
        );
        let h1 = raw_client.insert_block(
            hdr1,
            MockBlockState {
                pq_active: true,
                set_id: 2,
                authorities: set2.clone(),
            },
        );

        // Block #2 has pre-state #1 (set 2). Retiring set 1 MUST NEVER finalize #2!
        let hdr2 = dummy_header(2, h1, Digest::default());
        let h2 = raw_client.insert_block(
            hdr2,
            MockBlockState {
                pq_active: true,
                set_id: 2,
                authorities: set2.clone(),
            },
        );

        let client = Arc::new(MockClientHandle(Arc::clone(&raw_client)));
        let mut notif = DummyNotificationService {
            protocol: ProtocolName::from("/test/pq-grandpa/1"),
            sent: 0,
            messages: Vec::new(),
        };
        let mut ctx = VoterContext::new(Duration::from_secs(1));
        ctx.voter_state = Some(PqGrandpaVoterState::new(1, 1, set1.clone()).unwrap());
        ctx.wal = Some(PersistedVoterState::new(1, 1));

        // Retiring set 1 attempts to finalize block #2 past handoff block #1 -> MUST BE REJECTED!
        let retiring_just_on_b2 = PqGrandpaJustification {
            round: 2,
            set_id: 1,
            target_hash: h2,
            target_number: 2,
            precommits: vec![
                sign_grandpa_vote(
                    &s1,
                    ConsensusKeyProfile::FixedMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h2,
                        target_number: 2,
                    },
                    2,
                    1,
                    &[1u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        finalize_with_justification::<MockClientHandle, crate::client::FullBackend>(
            &client,
            &mut notif,
            &mut ctx,
            retiring_just_on_b2,
            true,
            None,
        );
        assert_eq!(client.info().finalized_number, 0);
        assert!(raw_client.inner.lock().finalized_calls.is_empty());
        assert!(ctx.last_commit.is_none());
        assert_eq!(ctx.wal.as_ref().unwrap().round, 1);

        // Retiring set 1 finalizing handoff block #1 itself MUST SUCCEED and record warp transition!
        let set1_just_on_b1 = PqGrandpaJustification {
            round: 1,
            set_id: 1,
            target_hash: h1,
            target_number: 1,
            precommits: vec![
                sign_grandpa_vote(
                    &s1,
                    ConsensusKeyProfile::FixedMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h1,
                        target_number: 1,
                    },
                    1,
                    1,
                    &[2u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        finalize_with_justification::<MockClientHandle, crate::client::FullBackend>(
            &client,
            &mut notif,
            &mut ctx,
            set1_just_on_b1,
            false,
            None,
        );
        assert_eq!(client.info().finalized_number, 1);
        assert_eq!(
            load_pq_warp_transitions(&*client),
            vec![PqWarpTransitionRecord {
                next_set_id: 2,
                block_number: 1,
                block_hash: h1,
                next_authorities: set2.clone(),
            }]
        );

        // Incoming set 2 finalizing block #2 MUST SUCCEED!
        ctx.voter_state = Some(PqGrandpaVoterState::new(2, 1, set2).unwrap());
        ctx.wal = Some(PersistedVoterState::new(2, 1));
        let set2_just_on_b2 = PqGrandpaJustification {
            round: 1,
            set_id: 2,
            target_hash: h2,
            target_number: 2,
            precommits: vec![
                sign_grandpa_vote(
                    &s2,
                    ConsensusKeyProfile::FixedFalcon1024,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h2,
                        target_number: 2,
                    },
                    1,
                    2,
                    &[3u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        finalize_with_justification::<MockClientHandle, crate::client::FullBackend>(
            &client,
            &mut notif,
            &mut ctx,
            set2_just_on_b2,
            false,
            None,
        );
        assert_eq!(client.info().finalized_number, 2);
    }

    #[test]
    fn unified_warp_sync_provider_bridges_classical_cutover_and_pq_genesis_securely() {
        // Set 0 (classical pre-cutover), Set 1 (mixed cutover with Registered rotating + Fixed PQ),
        // Set 2 (post-cutover PQ transition).
        let ed_pair = sp_core::ed25519::Pair::from_string("//Alice", None).unwrap();
        let set0_legacy: LegacyGrandpaAuthorityList = vec![(
            LegacyGrandpaAuthorityId::from_slice(&ed_pair.public().0).unwrap(),
            1,
        )];
        let s1_rot = [0xD1u8; 32];
        let s1_fix = [0xD2u8; 32];
        let set1 = vec![
            make_record(&s1_rot, ConsensusKeyProfile::RotatingMlDsa65, 1),
            make_record(&s1_fix, ConsensusKeyProfile::FixedMlDsa65, 1),
        ];
        let set1_legacy = entries_to_legacy_authority_list(&set1).unwrap();
        let set1_digest: Vec<_> = set1.iter().map(|(e, w)| (e.authority_id(), *w)).collect();
        let set1_root = authority_set_entry_root(&set1);

        let s2_fix = [0xD3u8; 32];
        let set2_unreg_id = derive_descriptor(&s2_fix, ConsensusKeyProfile::FixedFalcon1024)
            .map(|d| descriptor_account_id(&d))
            .unwrap();
        let set2 = vec![(
            GrandpaAuthorityEntry::UnregisteredOffCurve {
                authority_id: set2_unreg_id,
            },
            1u64,
        )];
        let set2_digest: Vec<_> = set2.iter().map(|(e, w)| (e.authority_id(), *w)).collect();
        let set2_root = authority_set_entry_root(&set2);

        let genesis = dummy_header(0, H256::zero(), Digest::default());
        let h0 = genesis.hash();
        let raw_client = Arc::new(MockPqClient::new(
            genesis,
            MockBlockState {
                pq_active: false,
                set_id: 0,
                authorities: vec![(
                    GrandpaAuthorityEntry::ClassicalEd25519 {
                        authority_id: ed_pair.public().0,
                    },
                    1,
                )],
            },
        ));

        // Block #1: classical-to-PQ cutover block carrying `PQGP` ScheduledChange -> set 1!
        let hdr_cut = dummy_header(
            1,
            h0,
            Digest {
                logs: vec![DigestItem::Consensus(
                    PQ_GRANDPA_ENGINE_ID,
                    PqGrandpaConsensusLog::ScheduledChange {
                        set_id: 1,
                        next_authorities: set1_digest,
                        pk_merkle_root: set1_root,
                        delay: 0,
                    }
                    .encode(),
                )],
            },
        );
        let h_cut = raw_client.insert_block(
            hdr_cut.clone(),
            MockBlockState {
                pq_active: true,
                set_id: 1,
                authorities: set1.clone(),
            },
        );

        // Block #2: post-cutover PQ transition set 1 -> set 2!
        let hdr2 = dummy_header(
            2,
            h_cut,
            Digest {
                logs: vec![DigestItem::Consensus(
                    PQ_GRANDPA_ENGINE_ID,
                    PqGrandpaConsensusLog::ScheduledChange {
                        set_id: 2,
                        next_authorities: set2_digest,
                        pk_merkle_root: set2_root,
                        delay: 0,
                    }
                    .encode(),
                )],
            },
        );
        let h2 = raw_client.insert_block(
            hdr2.clone(),
            MockBlockState {
                pq_active: true,
                set_id: 2,
                authorities: set2.clone(),
            },
        );
        let just2 = PqGrandpaJustification::<Header> {
            round: 1,
            set_id: 1,
            target_hash: h2,
            target_number: 2,
            precommits: vec![
                sign_grandpa_vote(
                    &s1_rot,
                    ConsensusKeyProfile::RotatingMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h2,
                        target_number: 2,
                    },
                    1,
                    1,
                    &[1u8; 32],
                )
                .unwrap(),
                sign_grandpa_vote(
                    &s1_fix,
                    ConsensusKeyProfile::FixedMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h2,
                        target_number: 2,
                    },
                    1,
                    1,
                    &[2u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        raw_client.mark_finalized(h2, Some((PQ_GRANDPA_ENGINE_ID, just2.encode())));

        // Block #3: finalized PQ tip under set 2!
        let hdr3 = dummy_header(3, h2, Digest::default());
        let h3 = raw_client.insert_block(
            hdr3.clone(),
            MockBlockState {
                pq_active: true,
                set_id: 2,
                authorities: set2.clone(),
            },
        );
        let just3 = PqGrandpaJustification::<Header> {
            round: 1,
            set_id: 2,
            target_hash: h3,
            target_number: 3,
            precommits: vec![
                raw_sign_vote(
                    &s2_fix,
                    ConsensusKeyProfile::FixedFalcon1024,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h3,
                        target_number: 3,
                    },
                    1,
                    2,
                    true,
                    &[3u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        raw_client.mark_finalized(h3, Some((PQ_GRANDPA_ENGINE_ID, just3.encode())));

        let client = Arc::new(MockClientHandle(Arc::clone(&raw_client)));
        // Finalize the classical->PQ cutover block through `PqGatedGrandpaClient` (as legacy
        // GRANDPA does on live chains) and record the post-cutover transition at #2, then prune
        // ALL historical states (`#0`, `#1`, `#2`) to simulate default `--state-pruning 256` on a
        // full node hundreds/millions of blocks past cutover!
        let gated = PqGatedGrandpaClient::new(Arc::clone(&client));
        gated.finalize_block(h_cut, None, false).unwrap();
        // Restore finalized tip to `#3` after exercising `PqGatedGrandpaClient::finalize_block`.
        raw_client.mark_finalized(h3, None);
        record_pq_warp_transition_for_block(&*client, h2);
        raw_client.prune_state(h0);
        raw_client.prune_state(h_cut);
        raw_client.prune_state(h2);
        assert!(
            client.runtime_api().grandpa_authorities(h_cut).is_err(),
            "test must exercise pruned historical state at cutover"
        );

        // Build a synthetic legacy WarpSyncFragment for `hdr_cut` so we exercise the exact
        // legacy->PQ cutover handoff (`is_finished` forced to false + `pk_merkle_root` cached).
        let dummy_legacy_just_raw =
            (1u64, (h_cut, 1u32, Vec::<()>::new()), Vec::<Header>::new()).encode();
        let dummy_legacy_just = sc_consensus_grandpa::GrandpaJustification::<Block>::decode_all(
            &mut dummy_legacy_just_raw.as_slice(),
        )
        .unwrap();
        let legacy_cutover_raw = (
            vec![
                sc_consensus_grandpa::warp_proof::WarpSyncFragment::<Block> {
                    header: hdr_cut,
                    justification: dummy_legacy_just,
                },
            ],
            true,
        )
            .encode();

        let provider = UnifiedWarpSyncProvider::new(
            MockLegacyWarpProvider {
                proof_to_serve: Mutex::new(legacy_cutover_raw),
                verify_result: Mutex::new(Some((1, set1_legacy.clone(), h_cut))),
            },
            Arc::clone(&client),
        );

        // Step 1: Generating from pre-cutover genesis returns legacy proof with `is_finished = false`!
        let step1_proof = provider.generate(h0).unwrap();
        assert!(!step1_proof.0.starts_with(PQ_WARP_SYNC_PROOF_MAGIC));
        let (_, step1_finished) = <(
            Vec<sc_consensus_grandpa::warp_proof::WarpSyncFragment<Block>>,
            bool,
        )>::decode_all(&mut step1_proof.0.as_slice())
        .unwrap();
        assert!(!step1_finished);

        // Step 2: Verifying step 1 returns Partial(set_id=1, set1, h_cut) and caches `set1_root`!
        let VerificationResult::Partial(next_set, next_auths, next_hash) =
            provider.verify(&step1_proof, 0, set0_legacy).unwrap()
        else {
            panic!("expected Partial verification result at classical->PQ cutover");
        };
        assert_eq!(next_set, 1);
        assert_eq!(next_auths, set1_legacy);
        assert_eq!(next_hash, h_cut);

        // Step 3: Generating from `h_cut` produces a `PQWS`-prefixed proof through #2 -> #3!
        let step2_proof = provider.generate(h_cut).unwrap();
        assert!(step2_proof.0.starts_with(PQ_WARP_SYNC_PROOF_MAGIC));

        // Step 4: Tampering with `initial_entries` (e.g., altering `Registered` record commitment)
        // MUST fail against the cached `pk_merkle_root`!
        let mut tampered = PqNetworkWarpSyncProof::<Header>::decode_all(
            &mut &step2_proof.0[PQ_WARP_SYNC_PROOF_MAGIC.len()..],
        )
        .unwrap();
        if let GrandpaAuthorityEntry::Registered(ref mut rec) = tampered.initial_entries[0].0 {
            rec.generation = 99;
        }
        let mut tampered_bytes = PQ_WARP_SYNC_PROOF_MAGIC.to_vec();
        tampered.encode_to(&mut tampered_bytes);
        assert!(
            provider
                .verify(&EncodedProof(tampered_bytes), 1, set1_legacy.clone())
                .is_err()
        );

        // Step 5: Unauthenticated `Registered` entries on a fresh verifier (no cached `pk_merkle_root`)
        // MUST be rejected!
        let fresh_provider = UnifiedWarpSyncProvider::new(
            MockLegacyWarpProvider {
                proof_to_serve: Mutex::new(Vec::new()),
                verify_result: Mutex::new(None),
            },
            Arc::clone(&client),
        );
        assert!(
            fresh_provider
                .verify(&step2_proof, 1, set1_legacy.clone())
                .is_err()
        );

        // Step 6: Verifying the genuine `step2_proof` on `provider` (with cached `set1_root`)
        // succeeds and completes at block #3 under set 2!
        let VerificationResult::Complete(final_set, final_auths, final_hdr) =
            provider.verify(&step2_proof, 1, set1_legacy).unwrap()
        else {
            panic!("expected Complete verification result at PQ tip #3");
        };
        assert_eq!(final_set, 2);
        assert_eq!(
            final_auths,
            entries_to_legacy_authority_list(&set2).unwrap()
        );
        assert_eq!(final_hdr, hdr3);

        // Step 7: PQ genesis sync (start = #2 where set 2 is `UnregisteredOffCurve`) verifies
        // cleanly on a fresh verifier with NO prior cached `pk_merkle_root`!
        let genesis_pq_proof = provider.generate(h2).unwrap();
        let VerificationResult::Complete(g_set, _, g_hdr) = fresh_provider
            .verify(
                &genesis_pq_proof,
                2,
                entries_to_legacy_authority_list(&set2).unwrap(),
            )
            .unwrap()
        else {
            panic!("expected Complete PQ genesis warp sync");
        };
        assert_eq!(g_set, 2);
        assert_eq!(g_hdr, hdr3);
    }

    #[test]
    fn catch_up_request_enforces_per_peer_cooldown_and_per_tick_budget() {
        let s1 = [0x91u8; 32];
        let set1 = vec![make_record(&s1, ConsensusKeyProfile::FixedMlDsa65, 1)];

        let hdr0 = dummy_header(0, H256::zero(), Digest::default());
        let h0 = hdr0.hash();
        let hdr1 = dummy_header(1, h0, Digest::default());
        let raw_client = Arc::new(MockPqClient::new(
            hdr0,
            MockBlockState {
                pq_active: true,
                set_id: 1,
                authorities: set1.clone(),
            },
        ));
        let h1 = raw_client.insert_block(
            hdr1,
            MockBlockState {
                pq_active: true,
                set_id: 1,
                authorities: set1.clone(),
            },
        );
        let client = Arc::new(MockClientHandle(Arc::clone(&raw_client)));
        let mut notif = DummyNotificationService {
            protocol: ProtocolName::from("/test/pq-grandpa/1"),
            sent: 0,
            messages: Vec::new(),
        };
        let mut ctx = VoterContext::new(Duration::from_secs(60));
        ctx.voter_state = Some(PqGrandpaVoterState::new(1, 5, set1).unwrap());
        ctx.last_commit = Some(PqGrandpaJustification {
            round: 4,
            set_id: 1,
            target_hash: h1,
            target_number: 1,
            precommits: vec![
                sign_grandpa_vote(
                    &s1,
                    ConsensusKeyProfile::FixedMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h1,
                        target_number: 1,
                    },
                    4,
                    1,
                    &[5u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        });

        let peers: Vec<PeerId> = (0..6).map(|_| PeerId::random()).collect();

        // Same peer sending repeated CatchUpRequests within cooldown is only served ONCE.
        for _ in 0..3 {
            handle_network_message::<MockClientHandle, crate::client::FullBackend>(
                &client,
                &mut notif,
                &mut ctx,
                peers[0],
                PqGrandpaMessage::CatchUpRequest {
                    round: 1,
                    set_id: 1,
                },
            );
        }
        assert_eq!(
            notif.sent, 1,
            "repeat CatchUpRequest from same peer must be throttled"
        );

        // Distinct peers consume the remaining per-tick budget (`MAX_CATCH_UP_RESPONSES_PER_TICK`),
        // and any peers beyond the cap are dropped until the next tick.
        for peer in &peers[1..] {
            handle_network_message::<MockClientHandle, crate::client::FullBackend>(
                &client,
                &mut notif,
                &mut ctx,
                *peer,
                PqGrandpaMessage::CatchUpRequest {
                    round: 1,
                    set_id: 1,
                },
            );
        }
        assert_eq!(
            notif.sent, MAX_CATCH_UP_RESPONSES_PER_TICK,
            "aggregate CatchUpRequest responses must be capped per tick"
        );

        // After tick reset (with cooldown elapsed), peers are served again.
        let future = tokio::time::Instant::now() + Duration::from_secs(120);
        ctx.reset_tick_budgets(future);
        handle_network_message::<MockClientHandle, crate::client::FullBackend>(
            &client,
            &mut notif,
            &mut ctx,
            peers[0],
            PqGrandpaMessage::CatchUpRequest {
                round: 1,
                set_id: 1,
            },
        );
        assert_eq!(notif.sent, MAX_CATCH_UP_RESPONSES_PER_TICK + 1);
    }

    #[async_trait::async_trait]
    impl BlockImport<Block> for &MockClientHandle {
        type Error = ConsensusError;

        async fn check_block(
            &self,
            _block: BlockCheckParams<Block>,
        ) -> Result<ImportResult, Self::Error> {
            Ok(ImportResult::imported(false))
        }

        async fn import_block(
            &self,
            _block: BlockImportParams<Block>,
        ) -> Result<ImportResult, Self::Error> {
            Ok(ImportResult::imported(false))
        }
    }

    #[derive(Clone, Default)]
    struct RecordingInnerBlockImport {
        recorded: Arc<Mutex<Vec<(H256, Option<sp_runtime::Justifications>)>>>,
    }

    #[async_trait::async_trait]
    impl BlockImport<Block> for RecordingInnerBlockImport {
        type Error = ConsensusError;

        async fn check_block(
            &self,
            _block: BlockCheckParams<Block>,
        ) -> Result<ImportResult, Self::Error> {
            Ok(ImportResult::imported(false))
        }

        async fn import_block(
            &self,
            block: BlockImportParams<Block>,
        ) -> Result<ImportResult, Self::Error> {
            self.recorded
                .lock()
                .push((block.post_hash(), block.justifications.clone()));
            Ok(ImportResult::imported(false))
        }
    }

    #[test]
    fn warp_synced_node_persists_verified_transition_history_and_serves_subsequent_joiners_after_pruning()
     {
        use sc_consensus::BlockImport as _;
        use sp_consensus::BlockOrigin;
        use sp_consensus_grandpa::AuthorityId as LegacyId;
        use sp_core::ed25519;

        // Node A (full node) has:
        //   #0 genesis (classical set 0)
        //   #1 cutover block (classical -> PQ set 1, Registered RotatingMlDsa65)
        //   #2 PQ transition block (PQ set 1 -> PQ set 2, UnregisteredOffCurve FixedFalcon1024)
        //   #3 finalized PQ tip (under PQ set 2)
        let cls_pair = ed25519::Pair::from_seed(&[0x31u8; 32]);
        let set0_legacy = vec![(LegacyId::from(cls_pair.public()), 1u64)];
        let s1 = [0x41u8; 32];
        let s2 = [0x42u8; 32];
        let set1 = vec![make_record(&s1, ConsensusKeyProfile::RotatingMlDsa65, 1)];
        let (_, desc2, _) =
            resolve_wallet_identity(&s2, ConsensusKeyProfile::FixedFalcon1024).unwrap();
        let set2 = vec![(
            GrandpaAuthorityEntry::UnregisteredOffCurve {
                authority_id: descriptor_account_id(&desc2),
            },
            1u64,
        )];
        let set1_ids: Vec<_> = set1.iter().map(|(e, w)| (e.authority_id(), *w)).collect();
        let set2_ids: Vec<_> = set2.iter().map(|(e, w)| (e.authority_id(), *w)).collect();
        let set1_legacy = entries_to_legacy_authority_list(&set1).unwrap();
        let set1_root = authority_set_entry_root(&set1);
        let set2_root = authority_set_entry_root(&set2);

        let hdr0 = dummy_header(0, H256::zero(), Digest::default());
        let h0 = hdr0.hash();
        let mut d_cut = Digest::default();
        d_cut.push(DigestItem::Consensus(
            PQ_GRANDPA_ENGINE_ID,
            PqGrandpaConsensusLog::ScheduledChange {
                set_id: 1,
                next_authorities: set1_ids,
                pk_merkle_root: set1_root,
                delay: 0,
            }
            .encode(),
        ));
        let hdr_cut = dummy_header(1, h0, d_cut);
        let h_cut = hdr_cut.hash();

        let mut d2 = Digest::default();
        d2.push(DigestItem::Consensus(
            PQ_GRANDPA_ENGINE_ID,
            PqGrandpaConsensusLog::ScheduledChange {
                set_id: 2,
                next_authorities: set2_ids,
                pk_merkle_root: set2_root,
                delay: 0,
            }
            .encode(),
        ));
        let hdr2 = dummy_header(2, h_cut, d2);
        let h2 = hdr2.hash();

        let hdr3 = dummy_header(3, h2, Digest::default());
        let h3 = hdr3.hash();

        let raw_a = Arc::new(MockPqClient::new(
            hdr0.clone(),
            MockBlockState {
                pq_active: false,
                set_id: 0,
                authorities: vec![(
                    GrandpaAuthorityEntry::ClassicalEd25519 {
                        authority_id: cls_pair.public().0,
                    },
                    1,
                )],
            },
        ));
        raw_a.insert_block(
            hdr_cut.clone(),
            MockBlockState {
                pq_active: true,
                set_id: 1,
                authorities: set1.clone(),
            },
        );
        raw_a.insert_block(
            hdr2.clone(),
            MockBlockState {
                pq_active: true,
                set_id: 2,
                authorities: set2.clone(),
            },
        );
        raw_a.insert_block(
            hdr3.clone(),
            MockBlockState {
                pq_active: true,
                set_id: 2,
                authorities: set2.clone(),
            },
        );

        let just2 = PqGrandpaJustification::<Header> {
            round: 1,
            set_id: 1,
            target_hash: h2,
            target_number: 2,
            precommits: vec![
                sign_grandpa_vote(
                    &s1,
                    ConsensusKeyProfile::RotatingMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h2,
                        target_number: 2,
                    },
                    1,
                    1,
                    &[11u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        let just3 = PqGrandpaJustification::<Header> {
            round: 1,
            set_id: 2,
            target_hash: h3,
            target_number: 3,
            precommits: vec![
                subtensor_pq_consensus::signing::sign_grandpa_vote(
                    &s2,
                    ConsensusKeyProfile::FixedFalcon1024,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h3,
                        target_number: 3,
                    },
                    1,
                    2,
                    true,
                    &[12u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        raw_a.mark_finalized(h2, Some((PQ_GRANDPA_ENGINE_ID, just2.encode())));
        raw_a.mark_finalized(h3, Some((PQ_GRANDPA_ENGINE_ID, just3.encode())));
        let client_a = Arc::new(MockClientHandle(Arc::clone(&raw_a)));
        record_pq_warp_transition_for_block(&*client_a, h_cut);
        record_pq_warp_transition_for_block(&*client_a, h2);

        let dummy_legacy_just_raw =
            (1u64, (h_cut, 1u32, Vec::<()>::new()), Vec::<Header>::new()).encode();
        let dummy_legacy_just = sc_consensus_grandpa::GrandpaJustification::<Block>::decode_all(
            &mut dummy_legacy_just_raw.as_slice(),
        )
        .unwrap();
        let legacy_cutover_raw = (
            vec![
                sc_consensus_grandpa::warp_proof::WarpSyncFragment::<Block> {
                    header: hdr_cut.clone(),
                    justification: dummy_legacy_just,
                },
            ],
            true,
        )
            .encode();

        let provider_a = UnifiedWarpSyncProvider::new(
            MockLegacyWarpProvider {
                proof_to_serve: Mutex::new(legacy_cutover_raw),
                verify_result: Mutex::new(Some((1, set1_legacy.clone(), h_cut))),
            },
            Arc::clone(&client_a),
        );

        // Node A generates warp proofs: step 1 (legacy genesis -> cutover), step 2 (PQ cutover -> #2 -> #3).
        let a_step1 = provider_a.generate(h0).unwrap();
        let a_step2 = provider_a.generate(h_cut).unwrap();

        // Node B starts from ONLY genesis #0 (NO historical headers #1/#2, NO historical DB
        // justifications, and its legacy warp provider cannot serve pre-cutover proofs because B
        // never ran legacy GrandpaBlockImport on #1!).
        let raw_b = Arc::new(MockPqClient::new(
            hdr0.clone(),
            MockBlockState {
                pq_active: false,
                set_id: 0,
                authorities: vec![(
                    GrandpaAuthorityEntry::ClassicalEd25519 {
                        authority_id: cls_pair.public().0,
                    },
                    1,
                )],
            },
        ));
        let client_b = Arc::new(MockClientHandle(Arc::clone(&raw_b)));
        let history_b = SharedWarpSyncHistory::new();
        let provider_b = UnifiedWarpSyncProvider::new_with_history(
            MockLegacyWarpProvider {
                // Empty -> forces Node B to fail legacy.generate and rely on persisted history!
                proof_to_serve: Mutex::new(Vec::new()),
                verify_result: Mutex::new(Some((1, set1_legacy.clone(), h_cut))),
            },
            Arc::clone(&client_b),
            history_b.clone(),
        );
        let inner_b = RecordingInnerBlockImport::default();
        let import_b =
            PqGrandpaBlockImport::<_, _, crate::client::FullBackend>::new_with_warp_history(
                inner_b.clone(),
                Arc::clone(&client_b),
                history_b,
            );

        // Node B verifies step 1 and step 2 — AuxStore must remain EMPTY until target #3 is accepted!
        let VerificationResult::Partial(1, _, h_mid) =
            provider_b.verify(&a_step1, 0, set0_legacy.clone()).unwrap()
        else {
            panic!("expected Partial on Node B step 1");
        };
        assert_eq!(h_mid, h_cut);
        let VerificationResult::Complete(2, _, target_hdr) =
            provider_b.verify(&a_step2, 1, set1_legacy.clone()).unwrap()
        else {
            panic!("expected Complete on Node B step 2");
        };
        assert_eq!(target_hdr, hdr3);
        assert!(
            load_pq_warp_transitions(&*client_b).is_empty(),
            "unaccepted warp proof must not pollute AuxStore before target block import"
        );

        // Node B accepts the warp target block #3 (`StateAction::ApplyChanges(Import(_))` with NO
        // incoming justifications on the BlockImportParams — simulating sc-network-sync!).
        raw_b.insert_block(
            hdr3.clone(),
            MockBlockState {
                pq_active: true,
                set_id: 2,
                authorities: set2.clone(),
            },
        );
        raw_b.mark_finalized(h3, None);
        raw_b.prune_state(h0);
        let mut target_import =
            sc_consensus::BlockImportParams::new(BlockOrigin::NetworkInitialSync, hdr3.clone());
        target_import.state_action = sc_consensus::StateAction::ApplyChanges(
            sc_consensus::StorageChanges::Import(sc_consensus::ImportedState {
                block: h3,
                state: sc_client_api::backend::KeyValueStates(Vec::new()),
            }),
        );
        futures::executor::block_on(import_b.import_block(target_import)).unwrap();

        // Confirm `PqGrandpaBlockImport` attached the verified `PQGP` justification onto #3 before
        // forwarding to `inner`.
        {
            let calls = inner_b.recorded.lock();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, h3);
            assert_eq!(
                calls[0]
                    .1
                    .as_ref()
                    .and_then(|j| j.get(PQ_GRANDPA_ENGINE_ID)),
                Some(&just3.encode())
            );
        }

        // AuxStore on Node B now holds BOTH transition records (#1 cutover + #2 PQ handoff),
        // BOTH PQ justifications (#2 + #3), AND the pre-cutover legacy fragment (#1)!
        assert_eq!(load_pq_warp_transitions(&*client_b).len(), 2);
        assert!(load_pq_warp_fragment(&*client_b, h2).is_some());
        assert!(load_pq_warp_fragment(&*client_b, h3).is_some());
        assert_eq!(load_legacy_warp_fragments(&*client_b).len(), 1);

        // Even during gap-sync backfill of #2 with `justifications: None` (`StateAction::Skip`),
        // `PqGrandpaBlockImport` re-attaches the persisted verified `PQGP` justification so
        // `GrandpaBlockImport` never stalls on missing authority-change justifications!
        let mut gap_import =
            sc_consensus::BlockImportParams::new(BlockOrigin::NetworkInitialSync, hdr2.clone());
        gap_import.state_action = sc_consensus::StateAction::Skip;
        futures::executor::block_on(import_b.import_block(gap_import)).unwrap();
        {
            let calls = inner_b.recorded.lock();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[1].0, h2);
            assert_eq!(
                calls[1]
                    .1
                    .as_ref()
                    .and_then(|j| j.get(PQ_GRANDPA_ENGINE_ID)),
                Some(&just2.encode())
            );
        }

        // Even with NO headers #1/#2 in Node B's DB, NO DB justifications on #2/#3, and pruned
        // state on #0, Node B serves complete warp proofs to Node C from genesis #0 -> #1 -> #3!
        let b_step1 = provider_b.generate(h0).unwrap();
        let b_step2 = provider_b.generate(h_cut).unwrap();
        assert!(!b_step1.0.starts_with(PQ_WARP_SYNC_PROOF_MAGIC));
        assert!(b_step2.0.starts_with(PQ_WARP_SYNC_PROOF_MAGIC));

        // Node C verifies Node B's generated proofs end-to-end and lands on exact tip #3 (set 2)!
        let raw_c = Arc::new(MockPqClient::new(
            hdr0,
            MockBlockState {
                pq_active: false,
                set_id: 0,
                authorities: Vec::new(),
            },
        ));
        let provider_c = UnifiedWarpSyncProvider::new(
            MockLegacyWarpProvider {
                proof_to_serve: Mutex::new(Vec::new()),
                verify_result: Mutex::new(Some((1, set1_legacy.clone(), h_cut))),
            },
            Arc::new(MockClientHandle(raw_c)),
        );
        let VerificationResult::Partial(1, _, c_mid) =
            provider_c.verify(&b_step1, 0, set0_legacy).unwrap()
        else {
            panic!("Node C failed to verify Node B step 1 legacy cutover proof");
        };
        assert_eq!(c_mid, h_cut);
        let VerificationResult::Complete(c_final_set, c_final_auths, c_final_hdr) =
            provider_c.verify(&b_step2, 1, set1_legacy).unwrap()
        else {
            panic!("Node C failed to verify Node B step 2 PQ warp proof");
        };
        assert_eq!(c_final_set, 2);
        assert_eq!(
            c_final_auths,
            entries_to_legacy_authority_list(&set2).unwrap()
        );
        assert_eq!(c_final_hdr, hdr3);
    }

    #[test]
    fn non_validator_historical_catchup_and_multihop_commit_forwarding() {
        let s1 = [0xE1u8; 32];
        let s2 = [0xE2u8; 32];
        let set1 = vec![make_record(&s1, ConsensusKeyProfile::FixedMlDsa65, 1)];
        let set2 = vec![make_record(&s2, ConsensusKeyProfile::FixedFalcon1024, 1)];
        let set2_ids: Vec<_> = set2.iter().map(|(e, w)| (e.authority_id(), *w)).collect();
        let set2_root = authority_set_entry_root(&set2);

        let hdr0 = dummy_header(0, H256::zero(), Digest::default());
        let h0 = hdr0.hash();
        let hdr1 = dummy_header(
            1,
            h0,
            Digest {
                logs: vec![DigestItem::Consensus(
                    PQ_GRANDPA_ENGINE_ID,
                    PqGrandpaConsensusLog::ScheduledChange {
                        set_id: 2,
                        next_authorities: set2_ids,
                        pk_merkle_root: set2_root,
                        delay: 0,
                    }
                    .encode(),
                )],
            },
        );
        let h1 = hdr1.hash();
        let hdr2 = dummy_header(2, h1, Digest::default());
        let h2 = hdr2.hash();

        let make_chain = || {
            let raw = Arc::new(MockPqClient::new(
                hdr0.clone(),
                MockBlockState {
                    pq_active: true,
                    set_id: 1,
                    authorities: set1.clone(),
                },
            ));
            raw.insert_block(
                hdr1.clone(),
                MockBlockState {
                    pq_active: true,
                    set_id: 2,
                    authorities: set2.clone(),
                },
            );
            raw.insert_block(
                hdr2.clone(),
                MockBlockState {
                    pq_active: true,
                    set_id: 2,
                    authorities: set2.clone(),
                },
            );
            raw
        };

        let just1 = PqGrandpaJustification::<Header> {
            round: 1,
            set_id: 1,
            target_hash: h1,
            target_number: 1,
            precommits: vec![
                sign_grandpa_vote(
                    &s1,
                    ConsensusKeyProfile::FixedMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h1,
                        target_number: 1,
                    },
                    1,
                    1,
                    &[0x11u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        let just2 = PqGrandpaJustification::<Header> {
            round: 1,
            set_id: 2,
            target_hash: h2,
            target_number: 2,
            precommits: vec![
                sign_grandpa_vote(
                    &s2,
                    ConsensusKeyProfile::FixedFalcon1024,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h2,
                        target_number: 2,
                    },
                    1,
                    2,
                    &[0x22u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };

        // 1) Non-validator full node receives `Commit(just1)` from `peer_upstream` and forwards it
        //    to `peer_downstream` ONLY (excluding `peer_upstream`). A duplicate `Commit(just1)`
        //    from `peer_downstream` is fast-rejected with 0 messages (loop-free).
        let raw_relay = make_chain();
        let client_relay = Arc::new(MockClientHandle(Arc::clone(&raw_relay)));
        let peer_upstream = PeerId::random();
        let peer_downstream = PeerId::random();
        let mut notif = DummyNotificationService {
            protocol: ProtocolName::from("/test/pq-grandpa/1"),
            sent: 0,
            messages: Vec::new(),
        };
        let mut ctx = VoterContext::new(Duration::from_secs(1));
        ctx.voter_state = Some(PqGrandpaVoterState::new(1, 1, set1.clone()).unwrap());
        ctx.connected_peers.insert(peer_upstream);
        ctx.connected_peers.insert(peer_downstream);

        handle_network_message::<MockClientHandle, crate::client::FullBackend>(
            &client_relay,
            &mut notif,
            &mut ctx,
            peer_upstream,
            PqGrandpaMessage::Commit(just1.clone()),
        );
        assert_eq!(client_relay.info().finalized_number, 1);
        assert_eq!(notif.messages.len(), 1);
        assert_eq!(notif.messages[0].0, peer_downstream);
        let forwarded =
            PqGrandpaMessage::<Header>::decode_all(&mut notif.messages[0].1.as_slice()).unwrap();
        assert_eq!(forwarded, PqGrandpaMessage::Commit(just1.clone()));

        // Duplicate from downstream must NOT loop back.
        notif.messages.clear();
        handle_network_message::<MockClientHandle, crate::client::FullBackend>(
            &client_relay,
            &mut notif,
            &mut ctx,
            peer_downstream,
            PqGrandpaMessage::Commit(just1.clone()),
        );
        assert!(notif.messages.is_empty());

        // Advance relay node to set 2 and finalize #2, then clear in-memory `last_commit` to
        // simulate a cold restart.
        ctx.voter_state = Some(PqGrandpaVoterState::new(2, 1, set2.clone()).unwrap());
        handle_network_message::<MockClientHandle, crate::client::FullBackend>(
            &client_relay,
            &mut notif,
            &mut ctx,
            peer_upstream,
            PqGrandpaMessage::Commit(just2.clone()),
        );
        assert_eq!(client_relay.info().finalized_number, 2);
        ctx.last_commit = None;

        // 2) Late-joining peer asks for historical `set_id = 1` -> served from transition history!
        notif.messages.clear();
        let late_peer_a = PeerId::random();
        handle_network_message::<MockClientHandle, crate::client::FullBackend>(
            &client_relay,
            &mut notif,
            &mut ctx,
            late_peer_a,
            PqGrandpaMessage::CatchUpRequest {
                round: 1,
                set_id: 1,
            },
        );
        assert_eq!(notif.messages.len(), 1);
        assert_eq!(notif.messages[0].0, late_peer_a);
        assert_eq!(
            PqGrandpaMessage::<Header>::decode_all(&mut notif.messages[0].1.as_slice()).unwrap(),
            PqGrandpaMessage::CatchUpResponse(just1.clone())
        );

        // 3) Even if DB justification on #1 is absent (warp-synced peer), AuxStore fragment serves
        //    the historical transition justification cleanly!
        raw_relay.inner.lock().justifications.remove(&h1);
        let frag_key = pq_warp_fragment_aux_key(h1);
        let frag_val = PqStoredWarpFragment {
            header: hdr1.clone(),
            justification: just1.clone(),
        }
        .encode();
        client_relay
            .insert_aux(&[(frag_key.as_slice(), frag_val.as_slice())], &[])
            .unwrap();
        notif.messages.clear();
        let late_peer_b = PeerId::random();
        handle_network_message::<MockClientHandle, crate::client::FullBackend>(
            &client_relay,
            &mut notif,
            &mut ctx,
            late_peer_b,
            PqGrandpaMessage::CatchUpRequest {
                round: 1,
                set_id: 1,
            },
        );
        assert_eq!(notif.messages.len(), 1);
        assert_eq!(
            PqGrandpaMessage::<Header>::decode_all(&mut notif.messages[0].1.as_slice()).unwrap(),
            PqGrandpaMessage::CatchUpResponse(just1)
        );

        // 4) Post-restart tip CatchUpRequest (`set_id = 2`, `last_commit = None`) serves from DB!
        notif.messages.clear();
        let late_peer_c = PeerId::random();
        handle_network_message::<MockClientHandle, crate::client::FullBackend>(
            &client_relay,
            &mut notif,
            &mut ctx,
            late_peer_c,
            PqGrandpaMessage::CatchUpRequest {
                round: 1,
                set_id: 2,
            },
        );
        assert_eq!(notif.messages.len(), 1);
        assert_eq!(
            PqGrandpaMessage::<Header>::decode_all(&mut notif.messages[0].1.as_slice()).unwrap(),
            PqGrandpaMessage::CatchUpResponse(just2)
        );
    }

    #[test]
    fn pq_grandpa_block_import_requests_transition_justification_and_is_idempotent() {
        use sc_consensus::{BlockImport as _, JustificationImport as _};
        use sp_consensus::BlockOrigin;

        #[derive(Clone, Default)]
        struct NoopLegacyJustImport;

        #[async_trait::async_trait]
        impl JustificationImport<Block> for NoopLegacyJustImport {
            type Error = ConsensusError;
            async fn on_start(&mut self) -> Vec<(H256, NumberFor<Block>)> {
                Vec::new()
            }
            async fn import_justification(
                &mut self,
                _hash: H256,
                _number: NumberFor<Block>,
                _justification: sp_runtime::Justification,
            ) -> Result<(), Self::Error> {
                Ok(())
            }
        }

        let s1 = [0xF1u8; 32];
        let s2 = [0xF2u8; 32];
        let set1 = vec![make_record(&s1, ConsensusKeyProfile::FixedMlDsa65, 1)];
        let set2 = vec![make_record(&s2, ConsensusKeyProfile::FixedFalcon1024, 1)];
        let set2_ids: Vec<_> = set2.iter().map(|(e, w)| (e.authority_id(), *w)).collect();
        let set2_root = authority_set_entry_root(&set2);

        let hdr0 = dummy_header(0, H256::zero(), Digest::default());
        let h0 = hdr0.hash();
        let hdr1 = dummy_header(
            1,
            h0,
            Digest {
                logs: vec![DigestItem::Consensus(
                    PQ_GRANDPA_ENGINE_ID,
                    PqGrandpaConsensusLog::ScheduledChange {
                        set_id: 2,
                        next_authorities: set2_ids,
                        pk_merkle_root: set2_root,
                        delay: 0,
                    }
                    .encode(),
                )],
            },
        );
        let h1 = hdr1.hash();

        let raw = Arc::new(MockPqClient::new(
            hdr0,
            MockBlockState {
                pq_active: true,
                set_id: 1,
                authorities: set1,
            },
        ));
        raw.insert_block(
            hdr1.clone(),
            MockBlockState {
                pq_active: true,
                set_id: 2,
                authorities: set2.clone(),
            },
        );
        let client = Arc::new(MockClientHandle(Arc::clone(&raw)));

        // Importing a post-cutover transition block (`delay == 0`) without a justification must
        // set `aux.needs_justification = true` so `sc-network-sync` fetches `PQGP` justifications
        // even on `--no-grandpa` non-validator full/archive nodes.
        let bi = PqGrandpaBlockImport::<_, _, crate::client::FullBackend>::new_with_warp_history(
            RecordingInnerBlockImport::default(),
            Arc::clone(&client),
            SharedWarpSyncHistory::new(),
        );
        let import_params =
            sc_consensus::BlockImportParams::new(BlockOrigin::NetworkInitialSync, hdr1);
        let res = futures::executor::block_on(bi.import_block(import_params)).unwrap();
        let ImportResult::Imported(aux) = res else {
            panic!("expected Imported result");
        };
        assert!(aux.needs_justification);

        // Importing the verified `PQGP` justification finalizes #1 and records the transition;
        // re-importing the same canonical justification after finalization is idempotent.
        let just1 = PqGrandpaJustification::<Header> {
            round: 1,
            set_id: 1,
            target_hash: h1,
            target_number: 1,
            precommits: vec![
                sign_grandpa_vote(
                    &s1,
                    ConsensusKeyProfile::FixedMlDsa65,
                    0,
                    PqGrandpaVote {
                        kind: PqGrandpaVoteKind::Precommit,
                        target_hash: h1,
                        target_number: 1,
                    },
                    1,
                    1,
                    &[0x33u8; 32],
                )
                .unwrap(),
            ],
            votes_ancestries: Vec::new(),
        };
        let mut ji =
            PqGrandpaBlockImport::<_, _, crate::client::FullBackend>::new_with_warp_history(
                NoopLegacyJustImport,
                Arc::clone(&client),
                SharedWarpSyncHistory::new(),
            );
        futures::executor::block_on(ji.import_justification(
            h1,
            1,
            (PQ_GRANDPA_ENGINE_ID, just1.encode()),
        ))
        .unwrap();
        assert_eq!(client.info().finalized_number, 1);
        assert_eq!(load_pq_warp_transitions(&*client).len(), 1);

        // Re-importing the already-finalized canonical justification succeeds without error.
        futures::executor::block_on(ji.import_justification(
            h1,
            1,
            (PQ_GRANDPA_ENGINE_ID, just1.encode()),
        ))
        .unwrap();
    }
}
