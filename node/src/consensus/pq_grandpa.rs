//! Post-quantum and rotating GRANDPA finality engine, block/justification import,
//! BFT round state machine, P2P notification protocol, and warp-sync verifier.
//!
//! Operates on a dedicated P2P notification protocol (`/bittensor/pq-grandpa/1`) so legacy
//! classical GRANDPA (`/paritytech/grandpa/1`) remains completely untouched on historical
//! chains and during pre-cutover sync.

use crate::pq_keystore::PqKeystore;
use codec::{Decode, Encode};
use node_subtensor_runtime::opaque::{Block, Header};
use sc_client_api::{BlockBackend, Finalizer, HeaderBackend};
use sc_consensus::{
    BlockCheckParams, BlockImport, BlockImportParams, ImportResult, JustificationImport,
};
use sc_network::service::traits::{NotificationEvent, NotificationService, ValidationResult};
use sc_network::{NetworkBackend, PeerId, ProtocolName};
use sp_api::ProvideRuntimeApi;
use sp_consensus::Error as ConsensusError;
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
    #[allow(dead_code)]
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
    pub fn supermajority_prevote_target(&self) -> Option<(H256, u32)> {
        supermajority_target(&self.prevotes, &self.authority_map, self.threshold)
    }

    /// Return the target `(hash, number)` backed by strict `> 2/3` precommit weight, if reached.
    pub fn supermajority_precommit_target(&self) -> Option<(H256, u32)> {
        supermajority_target(&self.precommits, &self.authority_map, self.threshold)
    }

    /// Build and self-verify a [`PqGrandpaJustification`] once `> 2/3` precommits converge.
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
}

fn supermajority_target(
    votes: &BTreeMap<AuthorityIdHash, SignedPqGrandpaVote<H256, u32>>,
    authority_map: &BTreeMap<AuthorityIdHash, (AuthorityRecord, AuthorityWeight)>,
    threshold: u128,
) -> Option<(H256, u32)> {
    let mut tallies: BTreeMap<(u32, H256), u128> = BTreeMap::new();
    for (auth_id, signed) in votes {
        let Some((_, weight)) = authority_map.get(auth_id) else {
            continue;
        };
        let entry = tallies
            .entry((signed.vote.target_number, signed.vote.target_hash))
            .or_insert(0);
        *entry = entry.saturating_add(u128::from(*weight));
    }
    tallies.into_iter().rev().find_map(|((num, hash), weight)| {
        if weight >= threshold {
            Some((hash, num))
        } else {
            None
        }
    })
}

/// One authority-set transition step in a PQ/rotating warp-sync proof.
#[allow(dead_code)]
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
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PqWarpSyncProof<H> {
    /// Ordered transition fragments.
    pub fragments: Vec<PqWarpSyncFragment<H>>,
    /// Whether this proof terminates at the finalized tip.
    pub is_finished: bool,
}

/// Verify a chained [`PqWarpSyncProof`] starting from a trusted checkpoint `(set_id, authorities)`.
///
/// Returns `(final_set_id, final_authorities, finalized_header)`.
#[allow(dead_code)]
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
    let mut last_header: Option<H> = None;

    for (idx, fragment) in proof.fragments.iter().enumerate() {
        let header_hash = fragment.header.hash();
        let header_number = *fragment.header.number();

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
        if let Some((next_set_id, digest_list, expected_root)) = scheduled {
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
            current_set_id = next_set_id;
            current_authorities = next_auths.clone();
        } else if fragment.next_authorities.is_some() {
            return Err(format!(
                "warp sync fragment {idx} supplied next_authorities without ScheduledChange digest"
            ));
        }

        last_header = Some(fragment.header.clone());
    }

    let final_header = last_header.ok_or_else(|| "missing final warp sync header".to_string())?;
    Ok((current_set_id, current_authorities, final_header))
}

/// Extract a `PqGrandpaConsensusLog` authority-set change digest from a block header, if present.
#[allow(dead_code)]
pub fn find_pq_grandpa_scheduled_change(
    digest: &sp_runtime::Digest,
) -> Option<(SetId, Vec<(AuthorityIdHash, AuthorityWeight)>, [u8; 32])> {
    digest.logs().iter().find_map(|item| match item {
        DigestItem::Consensus(engine_id, data) if *engine_id == PQ_GRANDPA_ENGINE_ID => {
            match PqGrandpaConsensusLog::decode(&mut &data[..]).ok()? {
                PqGrandpaConsensusLog::ScheduledChange {
                    set_id,
                    next_authorities,
                    pk_merkle_root,
                    ..
                }
                | PqGrandpaConsensusLog::ForcedChange {
                    set_id,
                    next_authorities,
                    pk_merkle_root,
                    ..
                } => Some((set_id, next_authorities, pk_merkle_root)),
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

#[async_trait::async_trait]
impl<Inner, C, BE> BlockImport<Block> for PqGrandpaBlockImport<Inner, C, BE>
where
    Inner: BlockImport<Block, Error = ConsensusError> + Send + Sync,
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block> + Send + Sync + 'static,
    C::Api: PqGrandpaApi<Block>,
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
        mut block: BlockImportParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        // If the block carries a PQ GRANDPA justification, verify it strictly before import.
        let pq_justification = block
            .justifications
            .as_mut()
            .and_then(|j| j.get(PQ_GRANDPA_ENGINE_ID).cloned());

        if let Some(encoded) = pq_justification {
            let justification = PqGrandpaJustification::<Header>::decode(&mut &encoded[..])
                .map_err(|e| {
                    ConsensusError::ClientImport(format!("invalid PQ GRANDPA justification: {e}"))
                })?;
            let at = *block.header.parent_hash();
            let api = self.client.runtime_api();
            let set_id = api.pq_grandpa_set_id(at).map_err(|e| {
                ConsensusError::ClientImport(format!("pq_grandpa_set_id failed: {e}"))
            })?;
            let authorities = api.pq_grandpa_authorities(at).map_err(|e| {
                ConsensusError::ClientImport(format!("pq_grandpa_authorities failed: {e}"))
            })?;
            justification
                .verify(set_id, &authorities)
                .map_err(ConsensusError::ClientImport)?;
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
    C::Api: PqGrandpaApi<Block>,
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
        if justification.0 != PQ_GRANDPA_ENGINE_ID {
            return self
                .inner
                .import_justification(hash, number, justification)
                .await;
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
            .pq_grandpa_set_id(hash)
            .map_err(|e| ConsensusError::ClientImport(format!("pq_grandpa_set_id failed: {e}")))?;
        let authorities = api.pq_grandpa_authorities(hash).map_err(|e| {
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
        + Send
        + Sync
        + 'static,
    C::Api: PqGrandpaApi<Block>,
    BE: sc_client_api::Backend<Block> + 'static,
{
    let PqGrandpaVoterParams {
        client,
        pq_keystore,
        mut notification_service,
        is_authority,
        round_interval,
    } = params;

    let mut connected_peers: HashSet<PeerId> = HashSet::new();
    let mut voter_state: Option<PqGrandpaVoterState> = None;
    let mut last_commit: Option<PqGrandpaJustification<Header>> = None;
    let mut prevoted_round: Option<(SetId, RoundNumber)> = None;
    let mut precommitted_round: Option<(SetId, RoundNumber)> = None;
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
                        connected_peers.insert(peer);
                    }
                    NotificationEvent::NotificationStreamClosed { peer } => {
                        connected_peers.remove(&peer);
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
                            &connected_peers,
                            &mut voter_state,
                            &mut last_commit,
                            peer,
                            msg,
                        );
                    }
                }
            }
            _ = tick.tick() => {
                let info = client.info();
                let best_hash = info.best_hash;
                let best_number = info.best_number;
                let finalized_number = info.finalized_number;

                let is_active = client
                    .runtime_api()
                    .is_pq_grandpa_active(best_hash)
                    .unwrap_or(false);
                if !is_active {
                    continue;
                }

                let Ok(set_id) = client.runtime_api().pq_grandpa_set_id(best_hash) else {
                    continue;
                };
                let Ok(authorities) = client.runtime_api().pq_grandpa_authorities(best_hash) else {
                    continue;
                };
                if authorities.is_empty() {
                    continue;
                }

                // Refresh voter state when starting up or transitioning to a new set_id.
                let needs_reset = voter_state
                    .as_ref()
                    .is_none_or(|state| state.set_id() != set_id || state.authorities() != authorities.as_slice());
                if needs_reset {
                    match PqGrandpaVoterState::new(set_id, 1, authorities.clone()) {
                        Ok(state) => {
                            voter_state = Some(state);
                            prevoted_round = None;
                            precommitted_round = None;
                        }
                        Err(e) => {
                            log::warn!(target: LOG_TARGET, "Failed to initialize PQ GRANDPA state: {e}");
                            continue;
                        }
                    }
                }

                if best_number <= finalized_number {
                    continue;
                }

                let Some(state) = voter_state.as_mut() else {
                    continue;
                };
                let current_round = state.round();

                // Phase 1: Broadcast Prevote if we hold a local active GRANDPA authority key.
                if is_authority && prevoted_round != Some((set_id, current_round)) {
                    for (rec, _) in &authorities {
                        if !pq_keystore.has_key(ConsensusRole::Grandpa, &rec.authority_id) {
                            continue;
                        }
                        let vote = PqGrandpaVote {
                            kind: PqGrandpaVoteKind::Prevote,
                            target_hash: best_hash,
                            target_number: best_number,
                        };
                        if let Ok(signed) = pq_keystore.sign_grandpa_vote(
                            &rec.authority_id,
                            rec.generation,
                            vote,
                            current_round,
                            set_id,
                        ) {
                            let _ = state.ingest_vote(current_round, set_id, signed.clone());
                            broadcast_message(
                                &mut *notification_service,
                                &connected_peers,
                                &PqGrandpaMessage::<Header>::Prevote {
                                    round: current_round,
                                    set_id,
                                    vote: signed,
                                },
                            );
                        }
                    }
                    prevoted_round = Some((set_id, current_round));
                }

                // Phase 2: Once >2/3 prevotes agree, broadcast Precommit.
                if is_authority
                    && precommitted_round != Some((set_id, current_round))
                    && let Some((pv_hash, pv_num)) = state.supermajority_prevote_target()
                {
                    for (rec, _) in &authorities {
                        if !pq_keystore.has_key(ConsensusRole::Grandpa, &rec.authority_id) {
                            continue;
                        }
                        let vote = PqGrandpaVote {
                            kind: PqGrandpaVoteKind::Precommit,
                            target_hash: pv_hash,
                            target_number: pv_num,
                        };
                        if let Ok(signed) = pq_keystore.sign_grandpa_vote(
                            &rec.authority_id,
                            rec.generation,
                            vote,
                            current_round,
                            set_id,
                        ) {
                            let _ = state.ingest_vote(current_round, set_id, signed.clone());
                            broadcast_message(
                                &mut *notification_service,
                                &connected_peers,
                                &PqGrandpaMessage::<Header>::Precommit {
                                    round: current_round,
                                    set_id,
                                    vote: signed,
                                },
                            );
                        }
                    }
                    precommitted_round = Some((set_id, current_round));
                }

                // Phase 3: Once >2/3 precommits agree, build justification, finalize, and gossip Commit.
                if let Some(justification) = state.try_build_justification::<Header>(Vec::new()) {
                    finalize_with_justification(
                        &client,
                        &mut *notification_service,
                        &connected_peers,
                        state,
                        &mut last_commit,
                        justification,
                        true,
                    );
                }
            }
        }
    }
}

fn handle_network_message<C, BE>(
    client: &Arc<C>,
    notification_service: &mut dyn NotificationService,
    connected_peers: &HashSet<PeerId>,
    voter_state: &mut Option<PqGrandpaVoterState>,
    last_commit: &mut Option<PqGrandpaJustification<Header>>,
    peer: PeerId,
    msg: PqGrandpaMessage<Header>,
) where
    C: ProvideRuntimeApi<Block>
        + HeaderBackend<Block>
        + Finalizer<Block, BE>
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
            let Some(state) = voter_state.as_mut() else {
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
                    if let Some(justification) = state.try_build_justification::<Header>(Vec::new())
                    {
                        finalize_with_justification(
                            client,
                            notification_service,
                            connected_peers,
                            state,
                            last_commit,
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
            let Some(state) = voter_state.as_mut() else {
                return;
            };
            if justification
                .verify(state.set_id(), state.authorities())
                .is_ok()
            {
                finalize_with_justification(
                    client,
                    notification_service,
                    connected_peers,
                    state,
                    last_commit,
                    justification,
                    false,
                );
            }
        }
        PqGrandpaMessage::CatchUpRequest { round, set_id } => {
            if let Some(commit) = last_commit.as_ref()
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
    connected_peers: &HashSet<PeerId>,
    state: &mut PqGrandpaVoterState,
    last_commit: &mut Option<PqGrandpaJustification<Header>>,
    justification: PqGrandpaJustification<Header>,
    gossip_commit: bool,
) where
    C: HeaderBackend<Block> + Finalizer<Block, BE>,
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
            connected_peers,
            &PqGrandpaMessage::Commit(justification.clone()),
        );
    }
    let next_round = justification.round.saturating_add(1);
    *last_commit = Some(justification);
    if next_round > state.round() {
        state.advance_round(next_round);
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
}
