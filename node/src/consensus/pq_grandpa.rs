//! Post-quantum and rotating GRANDPA finality engine, block/justification import,
//! BFT round state machine, P2P notification protocol, and warp-sync verifier.
//!
//! Operates on a dedicated P2P notification protocol (`/bittensor/pq-grandpa/1`) so legacy
//! classical GRANDPA (`/paritytech/grandpa/1`) remains completely untouched on historical
//! chains and during pre-cutover sync.

use crate::pq_keystore::PqKeystore;
use codec::{Decode, Encode};
use node_subtensor_runtime::opaque::{Block, Header};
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
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_blockchain::{BlockStatus, CachedHeaderMetadata, HeaderMetadata, Info};
use sp_consensus::Error as ConsensusError;
use sp_consensus_grandpa::GRANDPA_ENGINE_ID as LEGACY_GRANDPA_ENGINE_ID;
use sp_core::H256;
use sp_core::storage::{ChildInfo, StorageData, StorageKey};
use sp_runtime::DigestItem;
use sp_runtime::traits::{Block as BlockT, Header as HeaderT, NumberFor};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;
use subtensor_pq_consensus::{
    AuthorityIdHash, AuthorityRecord, AuthorityWeight, ConsensusRole, PQ_GRANDPA_ENGINE_ID,
    PqGrandpaApi, PqGrandpaConsensusLog, PqGrandpaEquivocationProof, PqGrandpaVote,
    PqGrandpaVoteKind, RoundNumber, SetId, SignedPqGrandpaVote, authority_set_pk_root,
    verify_grandpa_vote,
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
pub const PQ_GRANDPA_WAL_KEY: &[u8] = b"pq-grandpa-voter-wal-v3";

/// Maximum duration to wait for a round to finalize before signing an authenticated round-change
/// vote (`PrimaryPropose` for `round + 1`) and requesting catch-up.
const ROUND_TIMEOUT: Duration = Duration::from_secs(12);

/// Number of voter ticks between periodic rebroadcasts of our durably persisted votes in the
/// active round so peers reconnecting or restarting at different rounds synchronize quickly.
const REBROADCAST_INTERVAL_TICKS: u64 = 3;

/// Per-peer minimum interval between outbound `CatchUpRequest`s (coalescing) and between
/// inbound `CatchUpRequest` responses (rate-limiting peer-triggered encoding work).
const CATCH_UP_COOLDOWN: Duration = Duration::from_secs(2);

/// Maximum time window during which a `CatchUpVotes` reply is accepted from a peer after we
/// sent an outbound `CatchUpRequest` to that peer (drops unsolicited `CatchUpVotes` spam).
const CATCH_UP_RESPONSE_WINDOW: Duration = Duration::from_secs(30);

/// Hard upper bound on votes carried inside a single `CatchUpVotes` notification.
pub const MAX_CATCH_UP_VOTES: usize = MAX_JUSTIFICATION_PRECOMMITS;

/// Byte budget for votes inside a single `CatchUpVotes` notification, leaving headroom for the
/// SCALE message envelope so large PQ signatures never exceed `MAX_PQ_GRANDPA_NOTIFICATION_SIZE`.
const MAX_CATCH_UP_PAYLOAD_BYTES: usize =
    (MAX_PQ_GRANDPA_NOTIFICATION_SIZE as usize).saturating_sub(1024);

/// Maximum number of peers tracked in catch-up rate-limiting maps.
const MAX_RATE_LIMIT_PEERS: usize = 256;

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
        authorities: &[(AuthorityRecord, AuthorityWeight)],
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

        let mut auth_map: BTreeMap<AuthorityIdHash, (&AuthorityRecord, AuthorityWeight)> =
            BTreeMap::new();
        let mut total_weight: u128 = 0;
        for (rec, weight) in authorities {
            if *weight == 0 {
                return Err("PQ GRANDPA authority has zero voting weight".to_string());
            }
            if auth_map.insert(rec.authority_id, (rec, *weight)).is_some() {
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
            let Some((record, weight)) = auth_map.get(&pc.authority_id) else {
                return Err(format!(
                    "unknown authority 0x{} in PQ GRANDPA justification",
                    hex::encode(pc.authority_id)
                ));
            };
            if !verify_grandpa_vote(record, self.round, self.set_id, pc) {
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
    /// Bounded batch of verified catch-up votes (retained `> 2/3` round-change quorum
    /// certificate and/or active-round votes) sent in a single notification in response to
    /// `CatchUpRequest`, preventing per-vote catch-up amplification loops.
    CatchUpVotes {
        /// Authority set identifier.
        set_id: SetId,
        /// Bounded verified `(round, signed_vote)` items (`<= MAX_CATCH_UP_VOTES`).
        votes: Vec<(RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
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

/// Outcome of observing an authenticated future-round vote (`round > self.round`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FutureVoteOutcome {
    /// Vote belonged to a different set, was not in a future round, or was already superseded.
    Ignored,
    /// Vote failed authority membership or PQ signature verification.
    Invalid,
    /// Vote was newly verified and stored, but round-sync threshold is not yet satisfied.
    AcceptedPendingSync,
    /// Newly verified vote satisfied `f + 1` active-vote or `> 2/3` round-change synchronization.
    SyncToRound(RoundNumber),
}

/// Deterministic two-phase BFT round state machine for PQ/rotating GRANDPA finality,
/// with `O(|authorities|)`-bounded authenticated cross-round synchronization (`f + 1`
/// active-round catch-up and retained `> 2/3` round-change quorum certificates) capable of
/// bridging arbitrary round gaps without a pre-existing commit.
pub struct PqGrandpaVoterState {
    set_id: SetId,
    round: RoundNumber,
    authorities: Vec<(AuthorityRecord, AuthorityWeight)>,
    authority_map: BTreeMap<AuthorityIdHash, (AuthorityRecord, AuthorityWeight)>,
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
    latest_future_round_changes:
        BTreeMap<AuthorityIdHash, (RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
    last_round_change_cert: Option<(
        RoundNumber,
        Vec<(RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
    )>,
}

impl PqGrandpaVoterState {
    /// Initialize a new voting round for `(set_id, round, authorities)`.
    pub fn new(
        set_id: SetId,
        round: RoundNumber,
        authorities: Vec<(AuthorityRecord, AuthorityWeight)>,
    ) -> Result<Self, String> {
        if authorities.is_empty() {
            return Err("cannot start PQ GRANDPA round with empty authorities".to_string());
        }
        let mut authority_map = BTreeMap::new();
        let mut total_weight: u128 = 0;
        for (rec, weight) in &authorities {
            if *weight == 0 {
                return Err("PQ GRANDPA authority has zero weight".to_string());
            }
            if authority_map
                .insert(rec.authority_id, (rec.clone(), *weight))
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
            latest_future_round_changes: BTreeMap::new(),
            last_round_change_cert: None,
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

    /// Active authority records and weights.
    pub fn authorities(&self) -> &[(AuthorityRecord, AuthorityWeight)] {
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

    /// Restore a previously persisted round-sync certificate (`> 2/3` round-change quorum or
    /// `>= f + 1` active-vote sync proof) from WAL after verifying every contained vote against
    /// the active authority set.
    pub fn restore_round_change_cert(
        &mut self,
        cert: Option<(
            RoundNumber,
            Vec<(RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
        )>,
    ) {
        let Some((cert_round, votes)) = cert else {
            return;
        };
        if votes.len() > MAX_CATCH_UP_VOTES {
            return;
        }
        let mut seen = BTreeSet::new();
        let mut any_weight: u128 = 0;
        let mut active_weight: u128 = 0;
        let mut verified = Vec::with_capacity(votes.len());
        for (vote_round, signed) in votes {
            if vote_round < cert_round || !seen.insert(signed.authority_id) {
                continue;
            }
            let Some((record, w)) = self.authority_map.get(&signed.authority_id) else {
                continue;
            };
            if verify_grandpa_vote(record, vote_round, self.set_id, &signed) {
                let w_u128 = u128::from(*w);
                any_weight = any_weight.saturating_add(w_u128);
                if matches!(
                    signed.vote.kind,
                    PqGrandpaVoteKind::Prevote | PqGrandpaVoteKind::Precommit
                ) {
                    active_weight = active_weight.saturating_add(w_u128);
                }
                verified.push((vote_round, signed));
            }
        }
        if any_weight >= self.threshold || active_weight >= self.f_plus_one_threshold {
            self.last_round_change_cert = Some((cert_round, verified));
        }
    }

    /// Return the retained round-sync certificate (if any) for durable WAL persistence or
    /// catch-up relaying.
    #[cfg(test)]
    pub fn last_round_change_cert(
        &self,
    ) -> Option<&(
        RoundNumber,
        Vec<(RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
    )> {
        self.last_round_change_cert.as_ref()
    }

    /// Assemble a minimal verifiable round-sync certificate justifying `target_round` from
    /// verified future-round votes currently buffered in memory:
    /// 1. Prefers a minimal `> 2/3` (`>= self.threshold`) round-change certificate,
    /// 2. Falls back to an already-retained certificate covering `>= target_round`,
    /// 3. Otherwise builds a minimal `>= f + 1` active-vote (`Prevote`/`Precommit`) proof.
    pub fn build_round_change_cert_for(
        &self,
        target_round: RoundNumber,
    ) -> Option<(
        RoundNumber,
        Vec<(RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
    )> {
        let mut rc_candidates: Vec<(u64, RoundNumber, &SignedPqGrandpaVote<H256, u32>)> = self
            .latest_future_round_changes
            .iter()
            .filter_map(|(auth_id, (vote_round, signed))| {
                if *vote_round < target_round {
                    return None;
                }
                let (_, w) = self.authority_map.get(auth_id)?;
                Some((*w, *vote_round, signed))
            })
            .collect();
        rc_candidates.sort_by(|a, b| b.0.cmp(&a.0));

        let mut cert_votes = Vec::new();
        let mut total_weight: u128 = 0;
        let mut used_bytes: usize = 0;
        for (w, vote_round, signed) in rc_candidates {
            let entry_bytes = 8usize.saturating_add(signed.encoded_size());
            if cert_votes.len() >= MAX_CATCH_UP_VOTES
                || used_bytes.saturating_add(entry_bytes) > MAX_CATCH_UP_PAYLOAD_BYTES
            {
                break;
            }
            used_bytes = used_bytes.saturating_add(entry_bytes);
            total_weight = total_weight.saturating_add(u128::from(w));
            cert_votes.push((vote_round, signed.clone()));
            if total_weight >= self.threshold {
                return Some((target_round, cert_votes));
            }
        }

        if let Some(existing) = self
            .last_round_change_cert
            .as_ref()
            .filter(|(r, _)| *r >= target_round)
        {
            return Some(existing.clone());
        }

        // Fall back to a minimal `>= f + 1` active-vote proof so validators that synced via
        // active votes can also heal lagging peers after a restart.
        let mut best_active_by_auth: BTreeMap<
            AuthorityIdHash,
            (u64, RoundNumber, &SignedPqGrandpaVote<H256, u32>),
        > = BTreeMap::new();
        for (auth_id, (vote_round, signed)) in self
            .latest_future_prevotes
            .iter()
            .chain(self.latest_future_precommits.iter())
        {
            if *vote_round < target_round {
                continue;
            }
            let Some((_, w)) = self.authority_map.get(auth_id) else {
                continue;
            };
            let replace = best_active_by_auth
                .get(auth_id)
                .is_none_or(|(_, prev_r, _)| *vote_round > *prev_r);
            if replace {
                best_active_by_auth.insert(*auth_id, (*w, *vote_round, signed));
            }
        }
        let mut active_candidates: Vec<_> = best_active_by_auth.into_values().collect();
        active_candidates.sort_by(|a, b| b.0.cmp(&a.0));

        let mut active_cert = Vec::new();
        let mut active_weight: u128 = 0;
        let mut active_bytes: usize = 0;
        for (w, vote_round, signed) in active_candidates {
            let entry_bytes = 8usize.saturating_add(signed.encoded_size());
            if active_cert.len() >= MAX_CATCH_UP_VOTES
                || active_bytes.saturating_add(entry_bytes) > MAX_CATCH_UP_PAYLOAD_BYTES
            {
                break;
            }
            active_bytes = active_bytes.saturating_add(entry_bytes);
            active_weight = active_weight.saturating_add(u128::from(w));
            active_cert.push((vote_round, signed.clone()));
            if active_weight >= self.f_plus_one_threshold {
                return Some((target_round, active_cert));
            }
        }
        None
    }

    /// Return a single bounded, byte-budgeted batch (`<= MAX_CATCH_UP_VOTES` and strictly within
    /// `MAX_CATCH_UP_PAYLOAD_BYTES`) of verified catch-up votes for peers behind
    /// `min_round_exclusive`:
    /// 1. First includes the retained round-sync certificate (if `cert_round > min_round_exclusive`)
    ///    so even a single advanced honest validator heals a round-change minority split without a commit.
    /// 2. Then appends verified active votes (`Prevote`/`Precommit`) from `self.round` and any
    ///    higher rounds, deduplicated by `(round, authority_id, kind)`.
    pub fn catch_up_votes(
        &self,
        min_round_exclusive: RoundNumber,
    ) -> Vec<(RoundNumber, SignedPqGrandpaVote<H256, u32>)> {
        let mut out = Vec::new();
        let mut used_bytes: usize = 0;
        let mut seen: BTreeSet<(RoundNumber, AuthorityIdHash, u8)> = BTreeSet::new();
        let mut push_unique = |r: RoundNumber, v: &SignedPqGrandpaVote<H256, u32>| {
            if out.len() >= MAX_CATCH_UP_VOTES {
                return;
            }
            let entry_bytes = 8usize.saturating_add(v.encoded_size());
            if used_bytes.saturating_add(entry_bytes) > MAX_CATCH_UP_PAYLOAD_BYTES {
                return;
            }
            let kind_tag = match v.vote.kind {
                PqGrandpaVoteKind::Prevote => 0u8,
                PqGrandpaVoteKind::Precommit => 1u8,
                PqGrandpaVoteKind::PrimaryPropose => 2u8,
            };
            if seen.insert((r, v.authority_id, kind_tag)) {
                used_bytes = used_bytes.saturating_add(entry_bytes);
                out.push((r, v.clone()));
            }
        };

        if let Some((cert_round, cert_votes)) = &self.last_round_change_cert
            && *cert_round > min_round_exclusive
        {
            for (r, v) in cert_votes {
                push_unique(*r, v);
            }
        }
        if self.round > min_round_exclusive {
            for v in self.prevotes.values() {
                push_unique(self.round, v);
            }
            for v in self.precommits.values() {
                push_unique(self.round, v);
            }
        }
        for (r, v) in self.latest_future_prevotes.values() {
            if *r > min_round_exclusive {
                push_unique(*r, v);
            }
        }
        for (r, v) in self.latest_future_precommits.values() {
            if *r > min_round_exclusive {
                push_unique(*r, v);
            }
        }
        out
    }

    /// Advance to `next_round` under the same authority set, retaining any `> 2/3` round-change
    /// certificate that justified `next_round`, replaying any previously verified buffered
    /// `Prevote` / `Precommit` messages for `next_round`, and returning any detected equivocations.
    pub fn advance_round(
        &mut self,
        next_round: RoundNumber,
    ) -> Vec<PqGrandpaEquivocationProof<H256, u32>> {
        if let Some(cert) = self.build_round_change_cert_for(next_round) {
            let should_replace = self
                .last_round_change_cert
                .as_ref()
                .is_none_or(|(prev_r, _)| cert.0 >= *prev_r);
            if should_replace {
                self.last_round_change_cert = Some(cert);
            }
        }

        self.round = next_round;
        self.prevotes.clear();
        self.precommits.clear();
        self.highest_active_round_by_auth
            .retain(|_, r| *r > next_round);
        self.highest_round_change_by_auth
            .retain(|_, r| *r > next_round);
        self.latest_future_round_changes
            .retain(|_, (r, _)| *r > next_round);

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
    /// Memory is strictly `O(|authorities|)` regardless of round gap. Membership and monotonicity
    /// checks strictly precede PQ signature verification so stale, duplicate, or unauthorized
    /// votes return [`FutureVoteOutcome::Ignored`] without triggering catch-up requests or
    /// verification work.
    pub fn observe_future_vote(
        &mut self,
        round: RoundNumber,
        set_id: SetId,
        signed: SignedPqGrandpaVote<H256, u32>,
    ) -> FutureVoteOutcome {
        if set_id != self.set_id || round <= self.round {
            return FutureVoteOutcome::Ignored;
        }
        let auth_id = signed.authority_id;
        // Membership check and monotonicity filter strictly precede PQ signature verification.
        let Some((record, _weight)) = self.authority_map.get(&auth_id) else {
            return FutureVoteOutcome::Invalid;
        };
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
            return FutureVoteOutcome::Ignored;
        }
        if !verify_grandpa_vote(record, round, set_id, &signed) {
            return FutureVoteOutcome::Invalid;
        }

        let rc_entry = self
            .highest_round_change_by_auth
            .entry(auth_id)
            .or_insert(0);
        if round > *rc_entry {
            *rc_entry = round;
            self.latest_future_round_changes
                .insert(auth_id, (round, signed.clone()));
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

        match self.authenticated_sync_round() {
            Some(target) => FutureVoteOutcome::SyncToRound(target),
            None => FutureVoteOutcome::AcceptedPendingSync,
        }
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
        let Some((record, _weight)) = self.authority_map.get(&signed.authority_id) else {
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
            if !verify_grandpa_vote(record, round, set_id, &signed) {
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
                first_vote: existing.vote,
                first_signature: existing.signature.clone(),
                second_vote: signed.vote,
                second_signature: signed.signature,
            });
        }

        if !verify_grandpa_vote(record, round, set_id, &signed) {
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
    authority_map: &BTreeMap<AuthorityIdHash, (AuthorityRecord, AuthorityWeight)>,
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
    authority_map: &BTreeMap<AuthorityIdHash, (AuthorityRecord, AuthorityWeight)>,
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
/// equivocation and preserving cross-round BFT locks and round-change certificates across restarts.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PersistedVoterState {
    /// Active authority set ID.
    pub set_id: SetId,
    /// Active voting round within `set_id`.
    pub round: RoundNumber,
    /// Cross-round BFT lock (persisted atomically before any precommit is broadcast).
    pub lock: Option<VoterLock>,
    /// Retained `> 2/3` round-change quorum certificate justifying entry into `round`
    /// so even a single advanced honest validator can heal lagging peers after a restart.
    pub round_change_cert: Option<(
        RoundNumber,
        Vec<(RoundNumber, SignedPqGrandpaVote<H256, u32>)>,
    )>,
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
            round_change_cert: None,
            own_prevotes: Vec::new(),
            own_precommits: Vec::new(),
            own_round_changes: Vec::new(),
        }
    }

    /// Build a candidate WAL for `next_round > self.round` that preserves any active `VoterLock`
    /// and retains any `> 2/3` round-change certificate justifying `next_round`.
    pub fn advance_to_round(&self, next_round: RoundNumber) -> Self {
        Self {
            set_id: self.set_id,
            round: next_round,
            lock: self.lock.clone(),
            round_change_cert: self.round_change_cert.clone(),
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

/// One authority-set transition step in a PQ/rotating warp-sync proof.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PqWarpSyncFragment<H> {
    /// Block header emitting `PqGrandpaConsensusLog::ScheduledChange` (or the final tip header).
    pub header: H,
    /// Supermajority PQ GRANDPA justification finalizing `header`.
    pub justification: PqGrandpaJustification<H>,
    /// Full authority records for the newly scheduled set (only required when `header` schedules a change).
    pub next_authorities: Option<Vec<(AuthorityRecord, AuthorityWeight)>>,
}

/// Complete chained proof from a trusted PQ GRANDPA checkpoint to a finalized tip.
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
    initial_authorities: &[(AuthorityRecord, AuthorityWeight)],
    proof: &PqWarpSyncProof<H>,
) -> Result<(SetId, Vec<(AuthorityRecord, AuthorityWeight)>, H), String>
where
    H: HeaderT<Hash = H256, Number = u32>,
{
    if proof.fragments.is_empty() {
        return Err("PQ warp sync proof contains no fragments".to_string());
    }

    let mut current_set_id = initial_set_id;
    let mut current_authorities = initial_authorities.to_vec();
    let mut pending_change: Option<(u32, SetId, Vec<(AuthorityRecord, AuthorityWeight)>)> = None;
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
                    "warp sync fragment {idx} scheduled set_id {next_set_id} without authority records"
                ));
            };
            if next_auths.len() != digest_list.len() {
                return Err(format!(
                    "warp sync fragment {idx} next_authorities length mismatch"
                ));
            }
            let mut leaves = Vec::with_capacity(next_auths.len());
            for ((rec, weight), (digest_id, digest_weight)) in
                next_auths.iter().zip(digest_list.iter())
            {
                if rec.authority_id != *digest_id || *weight != *digest_weight {
                    return Err(format!(
                        "warp sync fragment {idx} authority list does not match header digest"
                    ));
                }
                leaves.push((
                    rec.authority_id,
                    rec.descriptor.profile,
                    rec.current_commitment,
                    *weight,
                ));
            }
            let computed_root = authority_set_pk_root(&leaves);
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

/// Block and justification import wrapper that validates `PQ_GRANDPA_ENGINE_ID` justifications
/// while transparently forwarding all legacy GRANDPA and block-import traffic to `inner`.
pub struct PqGrandpaBlockImport<Inner, C, BE> {
    inner: Inner,
    client: Arc<C>,
    _backend: std::marker::PhantomData<fn() -> BE>,
}

impl<Inner: Clone, C, BE> Clone for PqGrandpaBlockImport<Inner, C, BE> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            client: Arc::clone(&self.client),
            _backend: std::marker::PhantomData,
        }
    }
}

impl<Inner, C, BE> PqGrandpaBlockImport<Inner, C, BE> {
    /// Wrap an existing block/justification import (e.g. `GrandpaBlockImport`).
    pub fn new(inner: Inner, client: Arc<C>) -> Self {
        Self {
            inner,
            client,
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

/// Query whether `PqGrandpaActive` is enabled at `at`, returning `Ok(false)` on pre-upgrade
/// historical runtimes that did not yet implement `PqGrandpaApi`.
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
    api.is_pq_grandpa_active(at)
        .map_err(|e| ConsensusError::ClientImport(format!("is_pq_grandpa_active failed: {e}")))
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
        *header.parent_hash()
    };
    let pq_active = is_pq_grandpa_active_at(client, state_hash).map_err(|e| {
        sp_blockchain::Error::Application(Box::new(std::io::Error::other(e.to_string())))
    })?;
    if pq_active {
        return Err(sp_blockchain::Error::Application(Box::new(
            std::io::Error::other(
                "rejected legacy GRANDPA finalization while PqGrandpaActive is true",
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
    C: Finalizer<Block, BE> + ProvideRuntimeApi<Block> + HeaderBackend<Block>,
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
            .apply_finality(operation, block, justification, notify)
    }

    fn finalize_block(
        &self,
        block: H256,
        justification: Option<sp_runtime::Justification>,
        notify: bool,
    ) -> sp_blockchain::Result<()> {
        ensure_legacy_grandpa_finality_allowed(&self.inner, block)?;
        self.inner.finalize_block(block, justification, notify)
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
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block> + Send + Sync + 'static,
    C::Api: PqGrandpaApi<Block> + ApiExt<Block>,
    BE: Send + Sync,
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
        block: BlockImportParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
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

        if has_legacy_just || pq_justification.is_some() {
            let pq_active = is_pq_grandpa_active_at(&self.client, parent_hash)?;
            if has_legacy_just && pq_active {
                return Err(ConsensusError::ClientImport(
                    "rejected legacy GRANDPA justification in imported block while PqGrandpaActive is true"
                        .to_string(),
                ));
            }
            if let Some(encoded) = pq_justification {
                if !pq_active {
                    return Err(ConsensusError::ClientImport(
                        "rejected PQ GRANDPA justification while PqGrandpaActive is false"
                            .to_string(),
                    ));
                }
                let justification = PqGrandpaJustification::<Header>::decode(&mut &encoded[..])
                    .map_err(|e| {
                        ConsensusError::ClientImport(format!(
                            "invalid PQ GRANDPA justification: {e}"
                        ))
                    })?;
                let post_hash = block.post_hash();
                let block_number = *block.header.number();
                if justification.target_hash != post_hash
                    || justification.target_number != block_number
                {
                    return Err(ConsensusError::ClientImport(
                        "PQ GRANDPA justification target mismatch during block import".to_string(),
                    ));
                }
                let api = self.client.runtime_api();
                let set_id = api.pq_grandpa_set_id(parent_hash).map_err(|e| {
                    ConsensusError::ClientImport(format!("pq_grandpa_set_id failed: {e}"))
                })?;
                let authorities = api.pq_grandpa_authorities(parent_hash).map_err(|e| {
                    ConsensusError::ClientImport(format!("pq_grandpa_authorities failed: {e}"))
                })?;
                justification
                    .verify(set_id, &authorities)
                    .map_err(ConsensusError::ClientImport)?;
            }
        }

        self.inner.import_block(block).await
    }
}

#[async_trait::async_trait]
impl<Inner, C, BE> JustificationImport<Block> for PqGrandpaBlockImport<Inner, C, BE>
where
    Inner: JustificationImport<Block, Error = ConsensusError> + Send + Sync,
    C: ProvideRuntimeApi<Block>
        + HeaderBackend<Block>
        + Finalizer<Block, BE>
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
            return self
                .inner
                .import_justification(hash, number, justification)
                .await;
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
            .pq_grandpa_set_id(state_hash)
            .map_err(|e| ConsensusError::ClientImport(format!("pq_grandpa_set_id failed: {e}")))?;
        let authorities = api.pq_grandpa_authorities(state_hash).map_err(|e| {
            ConsensusError::ClientImport(format!("pq_grandpa_authorities failed: {e}"))
        })?;
        decoded
            .verify(set_id, &authorities)
            .map_err(ConsensusError::ClientImport)?;
        self.client
            .finalize_block(hash, Some(justification), true)
            .map_err(|e| ConsensusError::ClientImport(format!("finalize_block failed: {e}")))
    }
}

/// Parameters for running the live PQ/rotating GRANDPA finality voter task.
pub struct PqGrandpaVoterParams<C> {
    /// Full Substrate client.
    pub client: Arc<C>,
    /// Node PQ/rotating consensus keystore.
    pub pq_keystore: Arc<PqKeystore>,
    /// Notification service bound to `/bittensor/pq-grandpa/1`.
    pub notification_service: Box<dyn NotificationService>,
    /// Whether this node is configured as an authority.
    pub is_authority: bool,
    /// Round polling interval (defaults to 1,000 ms).
    pub round_interval: Duration,
}

/// Per-peer coalescing and rate-limiting gate for outbound `CatchUpRequest`s, inbound
/// `CatchUpRequest` responses, and expected `CatchUpVotes` replies, preventing catch-up
/// amplification loops, unsolicited batch verification DoS, and repeated peer-driven encoding work.
pub struct CatchUpRateLimiter {
    cooldown: Duration,
    outbound_requests: BTreeMap<PeerId, (RoundNumber, tokio::time::Instant)>,
    pending_catch_up: BTreeMap<PeerId, tokio::time::Instant>,
    inbound_responses: BTreeMap<PeerId, tokio::time::Instant>,
}

impl CatchUpRateLimiter {
    /// Create a new rate limiter with the specified per-peer `cooldown`.
    pub fn new(cooldown: Duration) -> Self {
        Self {
            cooldown,
            outbound_requests: BTreeMap::new(),
            pending_catch_up: BTreeMap::new(),
            inbound_responses: BTreeMap::new(),
        }
    }

    /// Return `true` if we may send a `CatchUpRequest` for `round` to `peer` at `now`
    /// (coalescing repeated triggers for the same peer within `cooldown`) and record a
    /// pending response slot so that peer's `CatchUpVotes` reply will be accepted.
    pub fn allow_outbound_request(
        &mut self,
        peer: PeerId,
        round: RoundNumber,
        now: tokio::time::Instant,
    ) -> bool {
        if let Some(&(last_round, last_at)) = self.outbound_requests.get(&peer)
            && last_round == round
            && now.saturating_duration_since(last_at) < self.cooldown
        {
            return false;
        }
        if self.outbound_requests.len() >= MAX_RATE_LIMIT_PEERS
            && !self.outbound_requests.contains_key(&peer)
        {
            self.outbound_requests
                .retain(|_, &mut (_, t)| now.saturating_duration_since(t) < self.cooldown);
            if self.outbound_requests.len() >= MAX_RATE_LIMIT_PEERS {
                return false;
            }
        }
        if self.pending_catch_up.len() >= MAX_RATE_LIMIT_PEERS
            && !self.pending_catch_up.contains_key(&peer)
        {
            self.pending_catch_up
                .retain(|_, &mut t| now.saturating_duration_since(t) < CATCH_UP_RESPONSE_WINDOW);
            if self.pending_catch_up.len() >= MAX_RATE_LIMIT_PEERS {
                return false;
            }
        }
        self.outbound_requests.insert(peer, (round, now));
        self.pending_catch_up.insert(peer, now);
        true
    }

    /// Consume a pending outbound catch-up expectation for `peer`, returning `true` only if we
    /// recently requested catch-up from `peer` within `CATCH_UP_RESPONSE_WINDOW`.
    /// Unsolicited `CatchUpVotes` messages are dropped before any signature verification.
    pub fn allow_inbound_catch_up_votes(
        &mut self,
        peer: &PeerId,
        now: tokio::time::Instant,
    ) -> bool {
        let Some(sent_at) = self.pending_catch_up.remove(peer) else {
            return false;
        };
        now.saturating_duration_since(sent_at) < CATCH_UP_RESPONSE_WINDOW
    }

    /// Return `true` if we may encode and send a catch-up response to `peer` at `now`
    /// (rate-limiting repeated inbound `CatchUpRequest` work per peer).
    pub fn allow_inbound_response(&mut self, peer: PeerId, now: tokio::time::Instant) -> bool {
        if let Some(&last_at) = self.inbound_responses.get(&peer)
            && now.saturating_duration_since(last_at) < self.cooldown
        {
            return false;
        }
        if self.inbound_responses.len() >= MAX_RATE_LIMIT_PEERS
            && !self.inbound_responses.contains_key(&peer)
        {
            self.inbound_responses
                .retain(|_, &mut t| now.saturating_duration_since(t) < self.cooldown);
            if self.inbound_responses.len() >= MAX_RATE_LIMIT_PEERS {
                return false;
            }
        }
        self.inbound_responses.insert(peer, now);
        true
    }

    /// Remove rate-limit entries for a disconnected peer.
    pub fn remove_peer(&mut self, peer: &PeerId) {
        self.outbound_requests.remove(peer);
        self.pending_catch_up.remove(peer);
        self.inbound_responses.remove(peer);
    }
}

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
    catch_up_limiter: CatchUpRateLimiter,
}

impl VoterContext {
    fn new() -> Self {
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
            catch_up_limiter: CatchUpRateLimiter::new(CATCH_UP_COOLDOWN),
        }
    }

    /// Advance to `next_round > state.round()` transactionally: persist the new round WAL
    /// (strictly preserving any active `VoterLock` unless `clear_lock` is true, and persisting
    /// any `> 2/3` round-change quorum certificate justifying `next_round`) BEFORE updating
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
        if let Some(cert) = self
            .voter_state
            .as_ref()
            .and_then(|s| s.build_round_change_cert_for(next_round))
        {
            let should_update = next_wal
                .round_change_cert
                .as_ref()
                .is_none_or(|(prev_r, _)| cert.0 >= *prev_r);
            if should_update {
                next_wal.round_change_cert = Some(cert);
            }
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
        mut notification_service,
        is_authority,
        round_interval,
    } = params;

    let mut ctx = VoterContext::new();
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
                        ctx.catch_up_limiter.remove_peer(&peer);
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

                let Ok(set_id) = client.runtime_api().pq_grandpa_set_id(finalized_hash) else {
                    continue;
                };
                let Ok(authorities) = client.runtime_api().pq_grandpa_authorities(finalized_hash) else {
                    continue;
                };
                if authorities.is_empty() {
                    continue;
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
                                    state.restore_round_change_cert(
                                        existing.round_change_cert.clone(),
                                    );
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
                    for (rec, _) in &authorities {
                        if !pq_keystore.has_key(ConsensusRole::Grandpa, &rec.authority_id) {
                            continue;
                        }
                        let existing = ctx
                            .wal
                            .as_ref()
                            .and_then(|w| w.find_own_vote(PqGrandpaVoteKind::Prevote, &rec.authority_id))
                            .cloned();
                        let signed = if let Some(saved) = existing {
                            saved
                        } else {
                            let vote = PqGrandpaVote {
                                kind: PqGrandpaVoteKind::Prevote,
                                target_hash: safe_target_hash,
                                target_number: safe_target_number,
                            };
                            let Ok(fresh_signed) = pq_keystore.sign_grandpa_vote(
                                &rec.authority_id,
                                rec.generation,
                                vote,
                                current_round,
                                set_id,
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
                    for (rec, _) in &authorities {
                        if !pq_keystore.has_key(ConsensusRole::Grandpa, &rec.authority_id) {
                            continue;
                        }
                        let existing = ctx
                            .wal
                            .as_ref()
                            .and_then(|w| w.find_own_vote(PqGrandpaVoteKind::Precommit, &rec.authority_id))
                            .cloned();
                        let signed = if let Some(saved) = existing {
                            saved
                        } else {
                            let vote = PqGrandpaVote {
                                kind: PqGrandpaVoteKind::Precommit,
                                target_hash: pv_hash,
                                target_number: pv_num,
                            };
                            let Ok(fresh_signed) = pq_keystore.sign_grandpa_vote(
                                &rec.authority_id,
                                rec.generation,
                                vote,
                                current_round,
                                set_id,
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
                    );
                    continue;
                }

                // Safe timeout handling: NEVER unilaterally discard `current_round`!
                // Instead, persist and broadcast an authenticated `RoundChange` (`PrimaryPropose`
                // for `current_round + 1`) + `CatchUpRequest`. Only advance once `> 2/3` authorities
                // confirm `RoundChange` (or `>= f + 1` authorities actively vote in a higher round).
                if ctx.round_started_at.elapsed() >= ROUND_TIMEOUT {
                    let now = tokio::time::Instant::now();
                    let req = PqGrandpaMessage::<Header>::CatchUpRequest {
                        round: current_round,
                        set_id,
                    }
                    .encode();
                    let peers: Vec<PeerId> = ctx.connected_peers.iter().copied().collect();
                    for peer in peers {
                        if ctx
                            .catch_up_limiter
                            .allow_outbound_request(peer, current_round, now)
                        {
                            notification_service.send_sync_notification(&peer, req.clone());
                        }
                    }
                    let next_round = current_round.saturating_add(1);
                    if is_authority && ctx.round_changed_round != Some((set_id, current_round)) {
                        let mut all_persisted = true;
                        let mut sync_target: Option<RoundNumber> = None;
                        for (rec, _) in &authorities {
                            if !pq_keystore.has_key(ConsensusRole::Grandpa, &rec.authority_id) {
                                continue;
                            }
                            let existing = ctx
                                .wal
                                .as_ref()
                                .and_then(|w| {
                                    w.find_own_vote(
                                        PqGrandpaVoteKind::PrimaryPropose,
                                        &rec.authority_id,
                                    )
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
                                let Ok(fresh_signed) = pq_keystore.sign_grandpa_vote(
                                    &rec.authority_id,
                                    rec.generation,
                                    vote,
                                    next_round,
                                    set_id,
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
                                && let FutureVoteOutcome::SyncToRound(r) =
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

    let max_set_id = client.runtime_api().pq_grandpa_set_id(max_hash).ok()?;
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
        let Ok(mid_set_id) = client.runtime_api().pq_grandpa_set_id(mid_hash) else {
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

fn handle_network_message<C, BE>(
    client: &Arc<C>,
    notification_service: &mut dyn NotificationService,
    ctx: &mut VoterContext,
    peer: PeerId,
    msg: PqGrandpaMessage<Header>,
) where
    C: ProvideRuntimeApi<Block>
        + HeaderBackend<Block>
        + Finalizer<Block, BE>
        + AuxStore
        + Send
        + Sync
        + 'static,
    C::Api: PqGrandpaApi<Block>,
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
                // Authenticate and deduplicate the future-round vote BEFORE deciding whether to
                // request catch-up, preventing unauthenticated or duplicate messages from driving
                // outbound CatchUpRequest amplification.
                let outcome = ctx
                    .voter_state
                    .as_mut()
                    .map(|state| state.observe_future_vote(round, set_id, vote))
                    .unwrap_or(FutureVoteOutcome::Ignored);
                match outcome {
                    FutureVoteOutcome::Ignored | FutureVoteOutcome::Invalid => {}
                    FutureVoteOutcome::AcceptedPendingSync => {
                        let now = tokio::time::Instant::now();
                        if ctx
                            .catch_up_limiter
                            .allow_outbound_request(peer, cur_round, now)
                        {
                            let req = PqGrandpaMessage::<Header>::CatchUpRequest {
                                round: cur_round,
                                set_id,
                            }
                            .encode();
                            notification_service.send_sync_notification(&peer, req);
                        }
                    }
                    FutureVoteOutcome::SyncToRound(target_round) => {
                        if ctx.advance_round(client, target_round, false) {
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
                                );
                            }
                        }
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
            let Some((cur_set_id, cur_round)) = ctx
                .voter_state
                .as_ref()
                .map(|state| (state.set_id(), state.round()))
            else {
                return;
            };
            if set_id != cur_set_id {
                return;
            }
            match ctx
                .voter_state
                .as_mut()
                .map(|state| state.observe_future_vote(round, set_id, vote))
                .unwrap_or(FutureVoteOutcome::Ignored)
            {
                FutureVoteOutcome::SyncToRound(target_round) => {
                    ctx.advance_round(client, target_round, false);
                }
                FutureVoteOutcome::AcceptedPendingSync => {
                    let now = tokio::time::Instant::now();
                    if ctx
                        .catch_up_limiter
                        .allow_outbound_request(peer, cur_round, now)
                    {
                        let req = PqGrandpaMessage::<Header>::CatchUpRequest {
                            round: cur_round,
                            set_id,
                        }
                        .encode();
                        notification_service.send_sync_notification(&peer, req);
                    }
                }
                FutureVoteOutcome::Ignored | FutureVoteOutcome::Invalid => {}
            }
        }
        PqGrandpaMessage::CatchUpVotes { set_id, votes } => {
            // Bounded single-batch catch-up response: only accept from peers we recently
            // requested catch-up from, abort immediately on any invalid signature, and never
            // emit follow-up CatchUpRequests (eliminates amplification loops and unsolicited
            // batch verification DoS).
            let now = tokio::time::Instant::now();
            if !ctx
                .catch_up_limiter
                .allow_inbound_catch_up_votes(&peer, now)
            {
                return;
            }
            if votes.len() > MAX_CATCH_UP_VOTES {
                return;
            }
            let Some(cur_set_id) = ctx.voter_state.as_ref().map(|s| s.set_id()) else {
                return;
            };
            if set_id != cur_set_id {
                return;
            }
            let mut sync_target: Option<RoundNumber> = None;
            for (vote_round, vote) in votes {
                let Some(cur_round) = ctx.voter_state.as_ref().map(|s| s.round()) else {
                    return;
                };
                if vote_round > cur_round {
                    if let Some(state) = ctx.voter_state.as_mut() {
                        match state.observe_future_vote(vote_round, set_id, vote) {
                            FutureVoteOutcome::SyncToRound(r) => {
                                sync_target = Some(sync_target.map_or(r, |prev| prev.max(r)));
                            }
                            FutureVoteOutcome::Invalid => break,
                            FutureVoteOutcome::Ignored | FutureVoteOutcome::AcceptedPendingSync => {
                            }
                        }
                    }
                } else if vote_round == cur_round
                    && vote.vote.kind != PqGrandpaVoteKind::PrimaryPropose
                    && let Some(state) = ctx.voter_state.as_mut()
                {
                    match state.ingest_vote(vote_round, set_id, vote) {
                        VoteIngestOutcome::Equivocation(proof) => {
                            let best_hash = client.info().best_hash;
                            let _ = client
                                .runtime_api()
                                .submit_pq_grandpa_equivocation(best_hash, proof);
                        }
                        VoteIngestOutcome::Rejected(_) => break,
                        VoteIngestOutcome::Accepted | VoteIngestOutcome::Duplicate => {}
                    }
                }
            }
            if let Some(target_round) = sync_target {
                let _ = ctx.advance_round(client, target_round, false);
            }
            let justification = ctx.voter_state.as_ref().and_then(|state| {
                state.try_build_justification_with_ancestry(|h| client.header(h).ok().flatten())
            });
            if let Some(justification) = justification {
                finalize_with_justification(client, notification_service, ctx, justification, true);
            }
        }
        PqGrandpaMessage::Commit(justification)
        | PqGrandpaMessage::CatchUpResponse(justification) => {
            let valid = ctx.voter_state.as_ref().is_some_and(|state| {
                justification
                    .verify(state.set_id(), state.authorities())
                    .is_ok()
            });
            if valid {
                finalize_with_justification(
                    client,
                    notification_service,
                    ctx,
                    justification,
                    false,
                );
            }
        }
        PqGrandpaMessage::CatchUpRequest { round, set_id } => {
            // Per-peer response rate-limiting prevents repeated peer-triggered encoding work.
            let now = tokio::time::Instant::now();
            if !ctx.catch_up_limiter.allow_inbound_response(peer, now) {
                return;
            }
            if let Some(commit) = ctx.last_commit.as_ref()
                && commit.set_id == set_id
                && commit.round >= round
            {
                let encoded = PqGrandpaMessage::CatchUpResponse(commit.clone()).encode();
                notification_service.send_sync_notification(&peer, encoded);
            }
            // Send retained round-sync certificate + verified active votes coalesced inside ONE
            // bounded, byte-budgeted `CatchUpVotes` notification (zero per-vote feedback loop).
            if let Some(state) = ctx.voter_state.as_ref()
                && state.set_id() == set_id
            {
                let votes = state.catch_up_votes(round);
                if !votes.is_empty() {
                    let encoded =
                        PqGrandpaMessage::<Header>::CatchUpVotes { set_id, votes }.encode();
                    if (encoded.len() as u64) <= MAX_PQ_GRANDPA_NOTIFICATION_SIZE {
                        notification_service.send_sync_notification(&peer, encoded);
                    }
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
) where
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block> + Finalizer<Block, BE> + AuxStore,
    C::Api: PqGrandpaApi<Block>,
    BE: sc_client_api::Backend<Block>,
{
    let target_hash = justification.target_hash;
    let target_number = justification.target_number;
    let encoded_just = justification.encode();

    if client.info().finalized_number < target_number {
        match client.finalize_block(
            target_hash,
            Some((PQ_GRANDPA_ENGINE_ID, encoded_just)),
            true,
        ) {
            Ok(()) => {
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

    if gossip_commit {
        broadcast_message(
            notification_service,
            &ctx.connected_peers,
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
    ctx.last_commit = Some(justification);
    if !ctx.advance_round(client, next_round, clear_lock) && clear_lock {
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
    if peers.is_empty() {
        return;
    }
    let encoded = msg.encode();
    for peer in peers {
        notification_service.send_sync_notification(peer, encoded.clone());
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;
    use sp_runtime::Digest;
    use subtensor_pq_consensus::{
        ConsensusKeyProfile,
        signing::{derive_grandpa_authority_input, sign_grandpa_vote},
        verify_grandpa_equivocation,
    };

    fn make_record(
        seed: &[u8; 32],
        profile: ConsensusKeyProfile,
        weight: u64,
    ) -> (AuthorityRecord, AuthorityWeight) {
        let input = derive_grandpa_authority_input(seed, profile, weight).unwrap();
        let rec = AuthorityRecord {
            authority_id: input.descriptor.authority_id(),
            descriptor: input.descriptor,
            generation: 0,
            current_commitment: input.descriptor.initial_commitment,
            active_public_key: Some(input.active_public_key),
            next_commitment: input.next_commitment,
        };
        (rec, weight)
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
        assert!(verify_grandpa_equivocation(&authorities[1].0, &proof));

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
        let set1_digest_list: Vec<_> = set1.iter().map(|(r, w)| (r.authority_id, *w)).collect();
        let set1_leaves: Vec<_> = set1
            .iter()
            .map(|(r, w)| {
                (
                    r.authority_id,
                    r.descriptor.profile,
                    r.current_commitment,
                    *w,
                )
            })
            .collect();
        let set1_root = authority_set_pk_root(&set1_leaves);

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
        tampered.fragments[0].next_authorities.as_mut().unwrap()[0]
            .0
            .current_commitment[0] ^= 0xff;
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
            assert_eq!(
                state.observe_future_vote(2, 1, rc),
                FutureVoteOutcome::AcceptedPendingSync
            );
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
        assert_eq!(
            state.observe_future_vote(2, 1, rc3),
            FutureVoteOutcome::SyncToRound(2)
        );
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
            FutureVoteOutcome::AcceptedPendingSync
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
        assert_eq!(
            state_v4.observe_future_vote(4, set_id, forged_v2),
            FutureVoteOutcome::Invalid
        );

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
            FutureVoteOutcome::SyncToRound(4)
        );
        // Advancing V4 to round 4 automatically replays V2's buffered round-4 Prevote!
        assert!(state_v4.advance_round(4).is_empty());
        assert_eq!(state_v4.round(), 4);

        // V3 (at round 3) similarly syncs to round 4 upon observing V1 (round 5) + V2 (round 4)!
        assert_eq!(
            state_v3.observe_future_vote(5, set_id, v1_pv_r5),
            FutureVoteOutcome::AcceptedPendingSync
        );
        assert_eq!(
            state_v3.observe_future_vote(4, set_id, v2_pv_r4),
            FutureVoteOutcome::SyncToRound(4)
        );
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
            FutureVoteOutcome::AcceptedPendingSync
        );

        // Peer responds to CatchUpRequest(round=2) with bounded verified active votes from round 10,005.
        let catch_up_votes = peer_state.catch_up_votes(2);
        assert_eq!(catch_up_votes.len(), 2);

        let mut synced_round = None;
        for (vote_round, vote) in catch_up_votes {
            if let FutureVoteOutcome::SyncToRound(r) =
                lagging_v4.observe_future_vote(vote_round, set_id, vote)
            {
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
        let set1_digest_list: Vec<_> = set1.iter().map(|(r, w)| (r.authority_id, *w)).collect();
        let set1_leaves: Vec<_> = set1
            .iter()
            .map(|(r, w)| {
                (
                    r.authority_id,
                    r.descriptor.profile,
                    r.current_commitment,
                    *w,
                )
            })
            .collect();
        let set1_root = authority_set_pk_root(&set1_leaves);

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
    fn minority_honest_round_change_cert_relayed_via_catchup_heals_split_without_commit() {
        let s1 = [91u8; 32];
        let s2 = [92u8; 32];
        let s3_byz = [93u8; 32];
        let s4 = [94u8; 32];
        let p1 = ConsensusKeyProfile::RotatingMlDsa65;
        let p2 = ConsensusKeyProfile::FixedFalcon1024;
        let p3 = ConsensusKeyProfile::RotatingSr25519;
        let p4 = ConsensusKeyProfile::RotatingEd25519;
        let authorities = vec![
            make_record(&s1, p1, 1),
            make_record(&s2, p2, 1),
            make_record(&s3_byz, p3, 1),
            make_record(&s4, p4, 1),
        ];

        let set_id = 1u64;
        let target_hash = H256::repeat_byte(0x77);
        let lock_hash = H256::repeat_byte(0x33);

        // Only V1 (weight 1 < f + 1 = 2) receives Byzantine V3's RoundChange for round 2 alongside
        // V1 and V2's RoundChange votes (weight 3 >= threshold 3) — then Byzantine V3 goes silent!
        let mut v1_state = PqGrandpaVoterState::new(set_id, 1, authorities.clone()).unwrap();
        let rc_vote = PqGrandpaVote {
            kind: PqGrandpaVoteKind::PrimaryPropose,
            target_hash,
            target_number: 50,
        };
        let v1_rc = sign_grandpa_vote(&s1, p1, 0, rc_vote, 2, set_id, &[1u8; 32]).unwrap();
        let v2_rc = sign_grandpa_vote(&s2, p2, 0, rc_vote, 2, set_id, &[2u8; 32]).unwrap();
        let v3_byz_rc = sign_grandpa_vote(&s3_byz, p3, 0, rc_vote, 2, set_id, &[3u8; 32]).unwrap();

        assert_eq!(
            v1_state.observe_future_vote(2, set_id, v1_rc),
            FutureVoteOutcome::AcceptedPendingSync
        );
        assert_eq!(
            v1_state.observe_future_vote(2, set_id, v2_rc),
            FutureVoteOutcome::AcceptedPendingSync
        );
        assert_eq!(
            v1_state.observe_future_vote(2, set_id, v3_byz_rc),
            FutureVoteOutcome::SyncToRound(2)
        );

        // V1 persists the >2/3 round-change certificate in WAL and advances to round 2.
        let mut v1_wal = PersistedVoterState::new(set_id, 1).advance_to_round(2);
        v1_wal.round_change_cert = v1_state.build_round_change_cert_for(2);
        assert!(v1_wal.round_change_cert.is_some());
        assert!(v1_state.advance_round(2).is_empty());
        assert!(v1_state.last_round_change_cert().is_some());

        // Simulate V1 restarting and reloading from WAL (zero in-memory peer votes remain!).
        let encoded_wal = v1_wal.encode();
        let decoded_wal = PersistedVoterState::decode(&mut &encoded_wal[..]).unwrap();
        let mut v1_restarted = PqGrandpaVoterState::new(set_id, 2, authorities.clone()).unwrap();
        v1_restarted.restore_round_change_cert(decoded_wal.round_change_cert);
        assert!(
            v1_restarted.last_round_change_cert().is_some(),
            "persisted >2/3 round-change cert must survive restart"
        );

        // V1 casts its own round-2 Prevote (weight 1 < f + 1 = 2, NOT enough alone to pull peers!).
        let pv_vote = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash,
            target_number: 50,
        };
        let v1_pv_r2 = sign_grandpa_vote(&s1, p1, 0, pv_vote, 2, set_id, &[4u8; 32]).unwrap();
        assert_eq!(
            v1_restarted.ingest_vote(2, set_id, v1_pv_r2),
            VoteIngestOutcome::Accepted
        );

        // V1 answers lagging V2 & V4's CatchUpRequest(round=1) with ONE bounded CatchUpVotes batch.
        let batch = v1_restarted.catch_up_votes(1);
        assert_eq!(
            batch.len(),
            4,
            "3-vote round-change cert + 1 active prevote"
        );
        let encoded_msg = PqGrandpaMessage::<Header>::CatchUpVotes {
            set_id,
            votes: batch.clone(),
        }
        .encode();
        assert!(
            (encoded_msg.len() as u64) <= MAX_PQ_GRANDPA_NOTIFICATION_SIZE,
            "CatchUpVotes payload must fit strictly under MAX_PQ_GRANDPA_NOTIFICATION_SIZE"
        );

        // Both lagging honest validators V2 and V4 (still at round 1, with locks preserved)
        // ingest the CatchUpVotes batch from single-validator V1 and synchronize to round 2!
        let mut v2_lagging = PqGrandpaVoterState::new(set_id, 1, authorities.clone()).unwrap();
        let mut v4_lagging = PqGrandpaVoterState::new(set_id, 1, authorities).unwrap();
        let mut v2_wal = PersistedVoterState::new(set_id, 1);
        let lock = VoterLock {
            round: 1,
            target_hash: lock_hash,
            target_number: 49,
        };
        v2_wal.lock = Some(lock.clone());

        let mut v2_sync = None;
        let mut v4_sync = None;
        for (vote_round, vote) in batch {
            if let FutureVoteOutcome::SyncToRound(r) =
                v2_lagging.observe_future_vote(vote_round, set_id, vote.clone())
            {
                v2_sync = Some(r);
            }
            if let FutureVoteOutcome::SyncToRound(r) =
                v4_lagging.observe_future_vote(vote_round, set_id, vote)
            {
                v4_sync = Some(r);
            }
        }
        assert_eq!(v2_sync, Some(2));
        assert_eq!(v4_sync, Some(2));

        let v2_next_wal = v2_wal.advance_to_round(2);
        assert_eq!(v2_next_wal.lock, Some(lock));
        assert!(v2_lagging.advance_round(2).is_empty());
        assert!(v4_lagging.advance_round(2).is_empty());
        assert!(
            v2_lagging.last_round_change_cert().is_some(),
            "synchronized peer must also retain cert to heal any remaining lagging peers"
        );

        // V2 (having automatically replayed V1's round-2 Prevote) adds V2 and V4's round-2 Prevotes
        // and achieves >2/3 Prevote quorum WITHOUT Byzantine V3 and WITHOUT any pre-existing commit!
        let v2_pv_r2 = sign_grandpa_vote(&s2, p2, 0, pv_vote, 2, set_id, &[5u8; 32]).unwrap();
        let v4_pv_r2 = sign_grandpa_vote(&s4, p4, 0, pv_vote, 2, set_id, &[6u8; 32]).unwrap();
        assert_eq!(
            v2_lagging.ingest_vote(2, set_id, v2_pv_r2),
            VoteIngestOutcome::Accepted
        );
        assert_eq!(
            v2_lagging.ingest_vote(2, set_id, v4_pv_r2),
            VoteIngestOutcome::Accepted
        );
        assert_eq!(
            v2_lagging.supermajority_prevote_target(),
            Some((target_hash, 50))
        );
    }

    #[test]
    fn catch_up_rate_limiter_coalesces_requests_and_blocks_amplification_and_unsolicited_batches() {
        let s1 = [95u8; 32];
        let s2 = [96u8; 32];
        let s3 = [97u8; 32];
        let s4 = [98u8; 32];
        let p1 = ConsensusKeyProfile::RotatingMlDsa65;
        let p2 = ConsensusKeyProfile::FixedFalcon1024;
        let p3 = ConsensusKeyProfile::RotatingSr25519;
        let p4 = ConsensusKeyProfile::RotatingEd25519;
        let authorities = vec![
            make_record(&s1, p1, 1),
            make_record(&s2, p2, 1),
            make_record(&s3, p3, 1),
            make_record(&s4, p4, 1),
        ];
        let set_id = 1u64;
        let target_hash = H256::repeat_byte(0xab);
        let mut state = PqGrandpaVoterState::new(set_id, 1, authorities).unwrap();

        // 1. Unauthorized / forged / duplicate future votes NEVER trigger AcceptedPendingSync.
        let mut forged = sign_grandpa_vote(
            &s1,
            p1,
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
        let mut bad_sig = forged.signature.clone().into_inner();
        bad_sig[0] ^= 0xff;
        forged.signature = bad_sig.try_into().unwrap();
        assert_eq!(
            state.observe_future_vote(5, set_id, forged),
            FutureVoteOutcome::Invalid
        );

        let valid_v1 = sign_grandpa_vote(
            &s1,
            p1,
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Prevote,
                target_hash,
                target_number: 10,
            },
            5,
            set_id,
            &[2u8; 32],
        )
        .unwrap();
        assert_eq!(
            state.observe_future_vote(5, set_id, valid_v1.clone()),
            FutureVoteOutcome::AcceptedPendingSync
        );
        // Duplicate or lower-round replay of same authority is Ignored (no catch-up trigger).
        assert_eq!(
            state.observe_future_vote(5, set_id, valid_v1),
            FutureVoteOutcome::Ignored
        );

        // 2. CatchUpRateLimiter coalesces outbound CatchUpRequests, blocks unsolicited CatchUpVotes,
        //    and rate-limits inbound CatchUpRequest responses per peer.
        let cooldown = Duration::from_secs(2);
        let mut limiter = CatchUpRateLimiter::new(cooldown);
        let peer_a = PeerId::random();
        let peer_b = PeerId::random();
        let t0 = tokio::time::Instant::now();

        // Unsolicited CatchUpVotes from peer_a is dropped immediately (zero crypto work).
        assert!(!limiter.allow_inbound_catch_up_votes(&peer_a, t0));

        // First outbound CatchUpRequest to peer_a for round 1 succeeds and opens ONE reply slot.
        assert!(limiter.allow_outbound_request(peer_a, 1, t0));
        // Repeated trigger for same (peer_a, round 1) within cooldown is coalesced.
        assert!(!limiter.allow_outbound_request(peer_a, 1, t0 + Duration::from_millis(500)));
        // Different peer is allowed independently.
        assert!(limiter.allow_outbound_request(peer_b, 1, t0 + Duration::from_millis(500)));
        // Advancing our local round to 2 allows an immediate new request to peer_a.
        assert!(limiter.allow_outbound_request(peer_a, 2, t0 + Duration::from_millis(600)));
        // Once cooldown expires for the same round, another request is allowed.
        assert!(limiter.allow_outbound_request(peer_a, 2, t0 + Duration::from_secs(3)));

        // Exactly ONE CatchUpVotes reply is accepted for peer_a; second unsolicited reply is dropped.
        assert!(limiter.allow_inbound_catch_up_votes(&peer_a, t0 + Duration::from_secs(4)));
        assert!(!limiter.allow_inbound_catch_up_votes(&peer_a, t0 + Duration::from_secs(4)));

        // Inbound CatchUpRequest responses are rate-limited per peer within cooldown.
        assert!(limiter.allow_inbound_response(peer_a, t0));
        assert!(!limiter.allow_inbound_response(peer_a, t0 + Duration::from_secs(1)));
        assert!(limiter.allow_inbound_response(peer_b, t0 + Duration::from_secs(1)));
        assert!(limiter.allow_inbound_response(peer_a, t0 + Duration::from_secs(3)));

        // Disconnecting a peer cleans up all rate-limit & pending slots.
        limiter.remove_peer(&peer_b);
        assert!(!limiter.allow_inbound_catch_up_votes(&peer_b, t0 + Duration::from_secs(1)));
        assert!(limiter.allow_inbound_response(peer_b, t0 + Duration::from_secs(1)));
    }
}
