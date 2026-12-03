//! Post-quantum and rotating GRANDPA finality engine, block/justification import,
//! BFT round state machine, P2P notification protocol, and warp-sync verifier.
//!
//! Operates on a dedicated P2P notification protocol (`/bittensor/pq-grandpa/1`) so legacy
//! classical GRANDPA (`/paritytech/grandpa/1`) remains completely untouched on historical
//! chains and during pre-cutover sync.

use crate::pq_keystore::PqKeystore;
use codec::{Decode, Encode};
use node_subtensor_runtime::opaque::{Block, Header};
use sc_client_api::{AuxStore, BlockBackend, Finalizer, HeaderBackend};
use sc_consensus::{
    BlockCheckParams, BlockImport, BlockImportParams, ImportResult, JustificationImport,
};
use sc_network::service::traits::{NotificationEvent, NotificationService, ValidationResult};
use sc_network::{NetworkBackend, PeerId, ProtocolName};
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_consensus::Error as ConsensusError;
use sp_consensus_grandpa::GRANDPA_ENGINE_ID as LEGACY_GRANDPA_ENGINE_ID;
use sp_core::H256;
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
pub const PQ_GRANDPA_WAL_KEY: &[u8] = b"pq-grandpa-voter-wal-v1";

/// Maximum duration to wait for a round to finalize before requesting catch-up and advancing.
const ROUND_TIMEOUT: Duration = Duration::from_secs(12);

/// Maximum round lookahead for triggering a peer `CatchUpRequest` on future-round votes.
const MAX_CATCHUP_ROUND_AHEAD: u64 = 64;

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

/// Deterministic two-phase BFT round state machine for PQ/rotating GRANDPA finality.
pub struct PqGrandpaVoterState {
    set_id: SetId,
    round: RoundNumber,
    authorities: Vec<(AuthorityRecord, AuthorityWeight)>,
    authority_map: BTreeMap<AuthorityIdHash, (AuthorityRecord, AuthorityWeight)>,
    threshold: u128,
    prevotes: BTreeMap<AuthorityIdHash, SignedPqGrandpaVote<H256, u32>>,
    precommits: BTreeMap<AuthorityIdHash, SignedPqGrandpaVote<H256, u32>>,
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
        Ok(Self {
            set_id,
            round,
            authorities,
            authority_map,
            threshold,
            prevotes: BTreeMap::new(),
            precommits: BTreeMap::new(),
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

    /// Advance to the next voting round under the same authority set.
    pub fn advance_round(&mut self, next_round: RoundNumber) {
        self.round = next_round;
        self.prevotes.clear();
        self.precommits.clear();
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

/// Durable write-ahead log persisted to `AuxStore` before broadcasting any local
/// PQ GRANDPA prevote or precommit, preventing restart-induced equivocation.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PersistedVoterState {
    /// Active authority set ID.
    pub set_id: SetId,
    /// Active voting round within `set_id`.
    pub round: RoundNumber,
    /// Local prevotes already signed and persisted for `(set_id, round)`.
    pub own_prevotes: Vec<SignedPqGrandpaVote<H256, u32>>,
    /// Local precommits already signed and persisted for `(set_id, round)`.
    pub own_precommits: Vec<SignedPqGrandpaVote<H256, u32>>,
}

impl PersistedVoterState {
    /// Create a fresh persisted voter record for `(set_id, round)`.
    pub fn new(set_id: SetId, round: RoundNumber) -> Self {
        Self {
            set_id,
            round,
            own_prevotes: Vec::new(),
            own_precommits: Vec::new(),
        }
    }

    /// Load the last persisted voter WAL from `AuxStore`, if present and valid.
    pub fn load<C: AuxStore>(client: &C) -> Option<Self> {
        let bytes = client.get_aux(PQ_GRANDPA_WAL_KEY).ok().flatten()?;
        Self::decode(&mut &bytes[..]).ok()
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
            PqGrandpaVoteKind::PrimaryPropose => return None,
        };
        list.iter().find(|v| &v.authority_id == authority_id)
    }

    /// Record a newly signed local vote if none exists yet for `(kind, authority_id)` in this
    /// `(set_id, round)`. If a vote was already persisted, returns the original persisted vote
    /// without overwriting it so the node can never double-sign after a restart.
    pub fn record_own_vote(
        &mut self,
        vote: SignedPqGrandpaVote<H256, u32>,
    ) -> Result<SignedPqGrandpaVote<H256, u32>, String> {
        let list = match vote.vote.kind {
            PqGrandpaVoteKind::Prevote => &mut self.own_prevotes,
            PqGrandpaVoteKind::Precommit => &mut self.own_precommits,
            PqGrandpaVoteKind::PrimaryPropose => {
                return Err("PrimaryPropose cannot be persisted in PQ GRANDPA WAL".to_string());
            }
        };
        if let Some(existing) = list.iter().find(|v| v.authority_id == vote.authority_id) {
            return Ok(existing.clone());
        }
        list.push(vote.clone());
        Ok(vote)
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

fn is_pq_grandpa_active_at<C>(client: &Arc<C>, at: H256) -> Result<bool, ConsensusError>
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

struct VoterContext {
    connected_peers: HashSet<PeerId>,
    voter_state: Option<PqGrandpaVoterState>,
    wal: Option<PersistedVoterState>,
    last_commit: Option<PqGrandpaJustification<Header>>,
    prevoted_round: Option<(SetId, RoundNumber)>,
    precommitted_round: Option<(SetId, RoundNumber)>,
    round_started_at: tokio::time::Instant,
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
            round_started_at: tokio::time::Instant::now(),
        }
    }

    fn advance_round<C: AuxStore>(&mut self, client: &C, next_round: RoundNumber) {
        let Some(state) = self.voter_state.as_mut() else {
            return;
        };
        if next_round <= state.round() {
            return;
        }
        let set_id = state.set_id();
        let next_wal = PersistedVoterState::new(set_id, next_round);
        if let Err(e) = next_wal.save(client) {
            log::error!(target: LOG_TARGET, "Failed to persist PQ GRANDPA round advance: {e}");
            return;
        }
        self.wal = Some(next_wal);
        state.advance_round(next_round);
        self.prevoted_round = None;
        self.precommitted_round = None;
        self.round_started_at = tokio::time::Instant::now();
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
                // restoring our durable WAL from `AuxStore` so restarts never double-sign.
                let needs_reset = ctx
                    .voter_state
                    .as_ref()
                    .is_none_or(|state| state.set_id() != set_id || state.authorities() != authorities.as_slice());
                if needs_reset {
                    let recovered_wal = PersistedVoterState::load(&*client)
                        .filter(|wal| wal.set_id == set_id);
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
                            ctx.round_started_at = tokio::time::Instant::now();
                        }
                        Err(e) => {
                            log::warn!(target: LOG_TARGET, "Failed to initialize PQ GRANDPA state: {e}");
                            continue;
                        }
                    }
                }

                if best_number <= finalized_number {
                    ctx.round_started_at = tokio::time::Instant::now();
                    continue;
                }

                // Determine the safe vote target capped at the earliest transition enactment block
                // (so set `S` finalizes `H_enact` before set `S + 1` takes over) and bounded by
                // `MAX_ANCESTRY_HEADERS`.
                let Some((target_hash, target_number)) = find_vote_target(
                    &client,
                    finalized_number,
                    best_hash,
                    best_number,
                    set_id,
                ) else {
                    continue;
                };

                // Round timeout & catch-up recovery when votes fail to converge.
                let current_round = match ctx.voter_state.as_ref() {
                    Some(state) => state.round(),
                    None => continue,
                };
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
                    ctx.advance_round(&*client, next_round);
                    continue;
                }

                // Phase 1: Persist to WAL and broadcast Prevote if we hold a local GRANDPA key.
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
                                target_hash,
                                target_number,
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
                            let Ok(recorded) = wal.record_own_vote(fresh_signed) else {
                                all_persisted = false;
                                break;
                            };
                            if let Err(e) = wal.save(&*client) {
                                log::error!(target: LOG_TARGET, "Skipping Prevote broadcast after WAL failure: {e}");
                                all_persisted = false;
                                break;
                            }
                            recorded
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

                // Phase 2: Once >2/3 prevotes converge via GHOST ancestry aggregation, persist & broadcast Precommit.
                let prevote_target = ctx.voter_state.as_ref().and_then(|state| {
                    state.supermajority_prevote_target_with_ancestry(|h| {
                        client.header(h).ok().flatten().and_then(|hdr| {
                            hdr.number()
                                .checked_sub(1)
                                .map(|parent_num| (*hdr.parent_hash(), parent_num))
                        })
                    })
                });
                if is_authority
                    && ctx.precommitted_round != Some((set_id, current_round))
                    && let Some((pv_hash, pv_num)) = prevote_target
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
                            let Ok(recorded) = wal.record_own_vote(fresh_signed) else {
                                all_persisted = false;
                                break;
                            };
                            if let Err(e) = wal.save(&*client) {
                                log::error!(target: LOG_TARGET, "Skipping Precommit broadcast after WAL failure: {e}");
                                all_persisted = false;
                                break;
                            }
                            recorded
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
            let Some(state) = ctx.voter_state.as_mut() else {
                return;
            };
            if set_id == state.set_id()
                && round > state.round()
                && round <= state.round().saturating_add(MAX_CATCHUP_ROUND_AHEAD)
            {
                let req = PqGrandpaMessage::<Header>::CatchUpRequest {
                    round: state.round(),
                    set_id,
                }
                .encode();
                notification_service.send_sync_notification(&peer, req);
                return;
            }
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
            if let Some(commit) = ctx.last_commit.as_ref()
                && commit.set_id == set_id
                && commit.round >= round
            {
                let encoded = PqGrandpaMessage::CatchUpResponse(commit.clone()).encode();
                notification_service.send_sync_notification(&peer, encoded);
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
    C: HeaderBackend<Block> + Finalizer<Block, BE> + AuxStore,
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
    let next_round = justification.round.saturating_add(1);
    ctx.last_commit = Some(justification);
    ctx.advance_round(&**client, next_round);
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
        let mut reloaded = PersistedVoterState::load(&store).unwrap();
        assert_eq!(reloaded.set_id, 1);
        assert_eq!(reloaded.round, 7);
        let returned = reloaded.record_own_vote(vote_b).unwrap();
        // WAL MUST return the original vote_a and refuse to overwrite with conflicting vote_b.
        assert_eq!(returned.vote, vote_a.vote);
        assert_eq!(reloaded.own_prevotes.len(), 1);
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
}
