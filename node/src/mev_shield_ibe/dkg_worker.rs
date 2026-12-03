use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use codec::{DecodeAll, Encode};
use futures::future::{AbortHandle, Abortable};
use futures::{FutureExt, StreamExt, channel::mpsc};
use rand_core::OsRng;
use sc_client_api::HeaderBackend;
use sp_api::ProvideRuntimeApi;
use sp_core::H256;
use sp_keystore::KeystorePtr;
use sp_runtime::traits::{Block as BlockT, Zero};
use tokio::task::JoinHandle;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

use mev_shield_ibe_runtime_api::{
    DkgAuthorityInfo, DkgConsensusKeyKind, DkgConsensusSource, DkgTransportKeyRegistration,
    EpochDkgPublication, MevShieldDkgApi, MevShieldIbeApi,
};

use super::{
    crypto::EpochSecretShareBundle,
    dkg::{DkgKeySource, DkgOutputSink, ProductionDkgKeySource},
    dkg_protocol::{
        DkgAcceptanceVoteV1, DkgDealerCommitmentV1, DkgOutputAttestationV1, DkgRoundAccumulator,
        DkgRoundId, LocalDkgKeys, VerifiedDealerShare, acceptance_vote_payload_hash,
        build_dealer_commitment, dealer_commitment_payload_hash, decrypt_share,
        dkg_transport_key_payload_hash, dkg_transport_key_payload_hash_raw,
        epoch_publication_payload_hash, finalize_local_output, is_valid_x25519_public_key,
        output_attestation_payload_hash, plan_from_runtime_authorities, qual_dealers_hash,
        round_id_hash, verify_dealer_commitment_structure_and_pok, verify_plain_share,
        verify_sr25519_authority_signature,
    },
    dkg_weighting::DkgAtomPlan,
    network::WireMessage,
};

const MAX_PENDING_TRANSPORT_KEYS: usize = 2048;
const MAX_OUTPUT_ATTESTATION_HASHES_PER_ROUND: usize = 64;
const MAX_FINALIZED_QUAL_VARIANTS_PER_ROUND: usize = 8;
/// Number of ticks to wait for straggler transport keys after threshold stake is already ready.
const TRANSPORT_KEY_GRACE_TICKS: u32 = 2;
/// Number of ticks to wait for straggler acceptance votes after threshold dealers are accepted.
const QUAL_CONVERGENCE_GRACE_TICKS: u32 = 1;

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub struct LocalConsensusAuthority {
    pub consensus_key_kind: DkgConsensusKeyKind,
    pub authority_id: Vec<u8>,
    pub signature_key_hint: Vec<u8>,
}

#[derive(Clone)]
pub struct DkgWorkerConfig {
    pub poll_interval: Duration,
    pub max_atoms: u32,
    /// Optional live keystore for dynamic Aura/BABE key discovery across
    /// `author_rotateKeys`, late key insertion, and PoA->PoS transitions.
    pub keystore: Option<KeystorePtr>,
    /// Static fallback authoring keys (used in tests or alongside keystore).
    pub local_authorities: Vec<LocalConsensusAuthority>,
    pub x25519_static_secret_bytes: [u8; 32],
}

pub struct EpochAheadDkgWorkerGuard {
    abort_handle: AbortHandle,
    join_handle: JoinHandle<()>,
}

impl Drop for EpochAheadDkgWorkerGuard {
    fn drop(&mut self) {
        self.abort_handle.abort();
        self.join_handle.abort();
    }
}

pub trait AuthoritySigner: Send + Sync + 'static {
    fn sign(
        &self,
        key_kind: DkgConsensusKeyKind,
        key_hint: &[u8],
        payload_hash: H256,
    ) -> Result<Vec<u8>, String>;
}

#[derive(Clone)]
struct ActiveRoundContext {
    round: DkgRoundId,
    round_hash: H256,
    consensus_source: DkgConsensusSource,
    by_stake: BTreeMap<Vec<u8>, u128>,
    eligible_authority_ids: BTreeSet<Vec<u8>>,
    atom_plan_len: usize,
    threshold_atoms: usize,
    local_share_ids: BTreeSet<u32>,
}

struct FinalizedRoundOutput {
    bundle: EpochSecretShareBundle,
    publication_hash: H256,
    local_attestation: DkgOutputAttestationV1,
}

#[derive(Default)]
struct WorkerState {
    active_round: Option<ActiveRoundContext>,
    rounds: BTreeMap<DkgRoundId, DkgRoundAccumulator>,
    committed: BTreeMap<DkgRoundId, DkgDealerCommitmentV1>,
    finalized_outputs: BTreeMap<(DkgRoundId, H256), FinalizedRoundOutput>,
    last_publication_attestation_weight: BTreeMap<(DkgRoundId, H256), u128>,
    transport_keys: BTreeMap<(DkgRoundId, Vec<u8>), [u8; 32]>,
    pending_transport_keys: BTreeMap<(u64, H256, Vec<u8>), DkgTransportKeyRegistration>,
    transport_wait_ticks: BTreeMap<DkgRoundId, u32>,
    qual_wait_ticks: BTreeMap<DkgRoundId, u32>,
}

fn discover_local_authorities(cfg: &DkgWorkerConfig) -> Vec<LocalConsensusAuthority> {
    let mut out = cfg.local_authorities.clone();
    if let Some(keystore) = cfg.keystore.as_ref() {
        out.extend(super::dkg_runtime_keys::local_consensus_authorities(
            keystore,
        ));
    }
    out.sort_by(|a, b| {
        (a.consensus_key_kind, &a.authority_id).cmp(&(b.consensus_key_kind, &b.authority_id))
    });
    out.dedup_by(|a, b| {
        a.consensus_key_kind == b.consensus_key_kind && a.authority_id == b.authority_id
    });
    out
}

pub fn spawn_epoch_ahead_dkg_worker<Block, Client>(
    client: Arc<Client>,
    dkg_source: Arc<ProductionDkgKeySource>,
    cfg: DkgWorkerConfig,
    signer: Arc<dyn AuthoritySigner>,
    mut inbound: mpsc::UnboundedReceiver<WireMessage>,
    outbound: mpsc::UnboundedSender<WireMessage>,
    epoch_publication_tx: Option<mpsc::UnboundedSender<EpochDkgPublication>>,
) -> EpochAheadDkgWorkerGuard
where
    Block: BlockT,
    Client: ProvideRuntimeApi<Block> + HeaderBackend<Block> + Send + Sync + 'static,
    Client::Api: MevShieldDkgApi<Block> + MevShieldIbeApi<Block>,
{
    let (abort_handle, abort_registration) = AbortHandle::new_pair();
    let task = Abortable::new(
        async move {
            let x25519_secret = StaticSecret::from(cfg.x25519_static_secret_bytes);
            let x25519_public: [u8; 32] = X25519PublicKey::from(&x25519_secret).to_bytes();
            let initial_authorities = discover_local_authorities(&cfg);
            let mut local_keys = LocalDkgKeys {
                authority_id: initial_authorities
                    .first()
                    .map(|a| a.authority_id.clone())
                    .unwrap_or_default(),
                authority_ids: initial_authorities
                    .iter()
                    .map(|a| a.authority_id.clone())
                    .collect(),
                x25519_secret,
                x25519_public,
            };
            let mut state = WorkerState::default();
            // Run the first tick immediately so `active_round` is populated before peer gossip arrives.
            let mut interval = futures_timer::Delay::new(Duration::ZERO).fuse();
            loop {
                futures::select! {
                    msg = inbound.next().fuse() => {
                        let Some(msg) = msg else { break; };
                        import_dkg_wire_message(&mut state, &local_keys, msg);
                    }
                    _ = interval => {
                        interval = futures_timer::Delay::new(cfg.poll_interval).fuse();
                        let discovered = discover_local_authorities(&cfg);
                        local_keys.authority_ids = discovered
                            .iter()
                            .map(|a| a.authority_id.clone())
                            .collect();
                        if let Some(first) = discovered.first() {
                            local_keys.authority_id = first.authority_id.clone();
                        }
                        if let Err(err) = tick::<Block, Client>(
                            &client,
                            &dkg_source,
                            &cfg,
                            &discovered,
                            &local_keys,
                            signer.as_ref(),
                            &outbound,
                            epoch_publication_tx.as_ref(),
                            &mut state,
                        )
                        .await
                        {
                            log::warn!(target: "mev-shield-ibe", "epoch-ahead DKG tick failed: {err}");
                        }
                    }
                }
            }
        },
        abort_registration,
    )
    .map(|_| ());

    let join_handle = tokio::spawn(Box::pin(task));
    EpochAheadDkgWorkerGuard {
        abort_handle,
        join_handle,
    }
}

fn decrypt_and_verify_dealer_shares(
    acc: &mut DkgRoundAccumulator,
    local_secret: &StaticSecret,
    expected_sender_x25519: [u8; 32],
    local_authority_ids: &[Vec<u8>],
    local_share_ids: &BTreeSet<u32>,
    threshold_atoms: usize,
    commitment: &DkgDealerCommitmentV1,
) {
    if !is_valid_x25519_public_key(&expected_sender_x25519) {
        return;
    }
    for encrypted in &commitment.encrypted_shares {
        if encrypted.sender_authority_id != commitment.dealer_authority_id {
            continue;
        }
        if !local_authority_ids.contains(&encrypted.recipient_authority_id) {
            continue;
        }
        if !local_share_ids.contains(&encrypted.share_id) {
            continue;
        }
        let share_key = (commitment.dealer_authority_id.clone(), encrypted.share_id);
        if acc.local_verified_shares.contains_key(&share_key) {
            continue;
        }
        if let Ok(plain) = decrypt_share(
            local_secret,
            expected_sender_x25519,
            &commitment.round,
            encrypted,
        ) && verify_plain_share(commitment, &plain, threshold_atoms).is_ok()
            && let Ok(scalar) =
                super::dkg_protocol::scalar_from_bytes_for_worker(&plain.secret_scalar)
        {
            acc.local_verified_shares.insert(
                share_key,
                VerifiedDealerShare {
                    dealer_authority_id: plain.dealer_authority_id,
                    share_id: plain.share_id,
                    scalar,
                },
            );
        }
    }
}

fn import_dkg_wire_message(state: &mut WorkerState, local_keys: &LocalDkgKeys, msg: WireMessage) {
    match msg {
        WireMessage::DkgTransportKeyV1(registration) => {
            if !is_valid_x25519_public_key(&registration.dkg_x25519_public_key) {
                return;
            }
            if let Some(active) = state.active_round.as_ref() {
                if registration.epoch != active.round.epoch
                    || registration.round_hash != active.round_hash
                    || !active.by_stake.contains_key(&registration.authority_id)
                {
                    return;
                }
                let transport_key = (active.round.clone(), registration.authority_id.clone());
                if state.transport_keys.contains_key(&transport_key) {
                    return;
                }
            }
            let payload = dkg_transport_key_payload_hash_raw(
                registration.epoch,
                registration.round_hash,
                &registration.authority_id,
                &registration.dkg_x25519_public_key,
            );
            if !verify_sr25519_authority_signature(
                &registration.authority_id,
                payload,
                &registration.signature,
            ) {
                return;
            }
            if let Some(active) = state.active_round.as_ref() {
                state
                    .transport_keys
                    .entry((active.round.clone(), registration.authority_id.clone()))
                    .or_insert(registration.dkg_x25519_public_key);
                return;
            }
            let key = (
                registration.epoch,
                registration.round_hash,
                registration.authority_id.clone(),
            );
            if !state.pending_transport_keys.contains_key(&key)
                && state.pending_transport_keys.len() < MAX_PENDING_TRANSPORT_KEYS
            {
                state.pending_transport_keys.insert(key, registration);
            }
        }
        WireMessage::DkgDealerCommitmentV1(commitment) => {
            let Some(active) = state.active_round.as_ref() else {
                return;
            };
            if commitment.version != stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION
                || commitment.round != active.round
                || !active
                    .eligible_authority_ids
                    .contains(&commitment.dealer_authority_id)
                || active.by_stake.get(&commitment.dealer_authority_id)
                    != Some(&commitment.dealer_stake)
                || commitment.encrypted_shares.len() > active.atom_plan_len
            {
                return;
            }
            let acc = state.rounds.entry(commitment.round.clone()).or_default();
            // Never overwrite an already-verified dealer commitment (prevents equivocation/DoS).
            if acc
                .commitments
                .contains_key(&commitment.dealer_authority_id)
            {
                return;
            }
            let payload_hash = dealer_commitment_payload_hash(&commitment);
            if !verify_sr25519_authority_signature(
                &commitment.dealer_authority_id,
                payload_hash,
                &commitment.authority_signature,
            ) {
                return;
            }
            if verify_dealer_commitment_structure_and_pok(&commitment, active.threshold_atoms)
                .is_err()
            {
                return;
            }
            let dealer_id = commitment.dealer_authority_id.clone();
            acc.commitments
                .insert(dealer_id.clone(), commitment.clone());
            if let Some(sender_x25519) = state
                .transport_keys
                .get(&(active.round.clone(), dealer_id))
                .copied()
            {
                decrypt_and_verify_dealer_shares(
                    acc,
                    &local_keys.x25519_secret,
                    sender_x25519,
                    &local_keys.authority_ids,
                    &active.local_share_ids,
                    active.threshold_atoms,
                    &commitment,
                );
            }
        }
        WireMessage::DkgAcceptanceVoteV1(vote) => {
            let Some(active) = state.active_round.as_ref() else {
                return;
            };
            if vote.version != stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION
                || vote.round != active.round
                || !active
                    .eligible_authority_ids
                    .contains(&vote.voter_authority_id)
                || !active
                    .eligible_authority_ids
                    .contains(&vote.accepted_dealer_authority_id)
            {
                return;
            }
            let vote_key = (
                vote.voter_authority_id.clone(),
                vote.accepted_dealer_authority_id.clone(),
            );
            let acc = state.rounds.entry(vote.round.clone()).or_default();
            if acc.accepted_votes.contains_key(&vote_key) {
                return;
            }
            if !verify_sr25519_authority_signature(
                &vote.voter_authority_id,
                acceptance_vote_payload_hash(&vote),
                &vote.authority_signature,
            ) {
                return;
            }
            acc.accepted_votes.insert(vote_key, vote);
        }
        WireMessage::DkgOutputAttestationV1(att) => {
            let Some(active) = state.active_round.as_ref() else {
                return;
            };
            if att.version != stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION
                || att.round != active.round
                || att.consensus_source != active.consensus_source
                || !active.eligible_authority_ids.contains(&att.authority_id)
                || active.by_stake.get(&att.authority_id) != Some(&att.stake)
            {
                return;
            }
            let acc = state.rounds.entry(att.round.clone()).or_default();
            let att_key = (att.public_output_hash, att.authority_id.clone());
            if acc.output_attestations.contains_key(&att_key) {
                return;
            }
            // Bound distinct output hashes tracked in a round to avoid memory amplification.
            let known_hashes: BTreeSet<H256> = acc
                .output_attestations
                .keys()
                .map(|(hash, _)| *hash)
                .collect();
            if !known_hashes.contains(&att.public_output_hash)
                && known_hashes.len() >= MAX_OUTPUT_ATTESTATION_HASHES_PER_ROUND
            {
                return;
            }
            if !verify_sr25519_authority_signature(
                &att.authority_id,
                output_attestation_payload_hash(&att),
                &att.authority_signature,
            ) {
                return;
            }
            acc.output_attestations.insert(att_key, att);
        }
        WireMessage::PartialDecryptionKeyShareV1(_) => {}
    }
}

fn select_local_authority<'a>(
    local_authorities: &'a [LocalConsensusAuthority],
    plan: &'a mev_shield_ibe_runtime_api::EpochDkgPlan,
) -> Option<(&'a LocalConsensusAuthority, &'a DkgAuthorityInfo)> {
    for local in local_authorities {
        if let Some(info) = plan.authorities.iter().find(|a| {
            a.consensus_key_kind == local.consensus_key_kind && a.authority_id == local.authority_id
        }) {
            return Some((local, info));
        }
    }
    None
}

fn prune_worker_state_to_round(state: &mut WorkerState, active_round: &DkgRoundId) {
    state.rounds.retain(|round, _| round == active_round);
    state.committed.retain(|round, _| round == active_round);
    state
        .finalized_outputs
        .retain(|(round, _), _| round == active_round);
    state
        .last_publication_attestation_weight
        .retain(|(round, _), _| round == active_round);
    state
        .transport_keys
        .retain(|(round, _), _| round == active_round);
    state
        .pending_transport_keys
        .retain(|(epoch, _, _), _| *epoch >= active_round.epoch);
    state
        .transport_wait_ticks
        .retain(|round, _| round == active_round);
    state
        .qual_wait_ticks
        .retain(|round, _| round == active_round);
}

fn local_commitment_path(dkg_source: &ProductionDkgKeySource, round: &DkgRoundId) -> PathBuf {
    dkg_source.root_dir().join("rounds").join(format!(
        "commitment-{}-{}.scale",
        round.epoch,
        hex::encode(round_id_hash(round).as_bytes())
    ))
}

fn prune_stale_local_commitments(dkg_source: &ProductionDkgKeySource, active_epoch: u64) {
    let dir = dkg_source.root_dir().join("rounds");
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(rest) = name_str.strip_prefix("commitment-") else {
            continue;
        };
        let Some((epoch_str, _)) = rest.split_once('-') else {
            continue;
        };
        if let Ok(epoch) = epoch_str.parse::<u64>()
            && epoch < active_epoch
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn load_or_create_local_commitment(
    dkg_source: &ProductionDkgKeySource,
    round: &DkgRoundId,
    local_authority: &LocalConsensusAuthority,
    active_local_keys: &LocalDkgKeys,
    local_stake: u128,
    atom_plan: &DkgAtomPlan<Vec<u8>>,
    threshold_atoms: usize,
    signer: &dyn AuthoritySigner,
) -> Result<DkgDealerCommitmentV1, String> {
    let path = local_commitment_path(dkg_source, round);
    if let Ok(bytes) = fs::read(&path)
        && let Ok(existing) = DkgDealerCommitmentV1::decode_all(&mut &bytes[..])
        && existing.round == *round
        && existing.dealer_authority_id == local_authority.authority_id
        && existing.dealer_stake == local_stake
        && verify_dealer_commitment_structure_and_pok(&existing, threshold_atoms).is_ok()
        && verify_sr25519_authority_signature(
            &existing.dealer_authority_id,
            dealer_commitment_payload_hash(&existing),
            &existing.authority_signature,
        )
    {
        return Ok(existing);
    }

    let mut commitment = build_dealer_commitment(
        &mut OsRng,
        round.clone(),
        active_local_keys,
        local_stake,
        atom_plan,
        Vec::new(),
    )?;
    let commitment_hash = dealer_commitment_payload_hash(&commitment);
    commitment.authority_signature = signer.sign(
        local_authority.consensus_key_kind,
        &local_authority.signature_key_hint,
        commitment_hash,
    )?;
    ProductionDkgKeySource::atomic_write_with_mode(&path, &commitment.encode(), true)?;
    prune_stale_local_commitments(dkg_source, round.epoch);
    Ok(commitment)
}

#[allow(clippy::too_many_arguments)]
async fn tick<Block, Client>(
    client: &Arc<Client>,
    dkg_source: &Arc<ProductionDkgKeySource>,
    cfg: &DkgWorkerConfig,
    discovered_authorities: &[LocalConsensusAuthority],
    local_keys: &LocalDkgKeys,
    signer: &dyn AuthoritySigner,
    outbound: &mpsc::UnboundedSender<WireMessage>,
    epoch_publication_tx: Option<&mpsc::UnboundedSender<EpochDkgPublication>>,
    state: &mut WorkerState,
) -> Result<(), String>
where
    Block: BlockT,
    Client: ProvideRuntimeApi<Block> + HeaderBackend<Block> + Send + Sync + 'static,
    Client::Api: MevShieldDkgApi<Block> + MevShieldIbeApi<Block>,
{
    let info = client.info();
    // Query finalized state to prevent fork-induced DKG equivocation.
    // Only fall back to best_hash when GRANDPA has not yet finalized any block (e.g. manual-seal dev).
    let plan_block_hash = if info.finalized_number.is_zero() {
        info.best_hash
    } else {
        info.finalized_hash
    };
    let api = client.runtime_api();
    let Some(plan) = api
        .next_epoch_dkg_plan(plan_block_hash)
        .map_err(|e| format!("runtime DKG plan call failed: {e:?}"))?
    else {
        return Ok(());
    };

    // If this epoch key is already published on-chain, cache it locally and skip further DKG work.
    if let Ok(Some(published_epoch_key)) = api.ibe_epoch_public_key(plan_block_hash, plan.epoch) {
        dkg_source.cache_runtime_epoch_public_key(published_epoch_key);
        return Ok(());
    }

    if cfg.max_atoms > 0 && plan.max_atoms > cfg.max_atoms {
        return Err(format!(
            "runtime DKG plan atom budget {} exceeds configured node max_atoms {}",
            plan.max_atoms, cfg.max_atoms
        ));
    }

    let Some((local_authority, local_info)) = select_local_authority(discovered_authorities, &plan)
    else {
        return Ok(());
    };
    let local_stake = local_info.stake;

    let plan_hash = H256::from(sp_core::blake2_256(&plan.encode()));
    let key_id = super::dkg_protocol::derive_key_id(
        dkg_source.genesis_hash(),
        plan.epoch,
        plan.first_block,
        plan.last_block,
        plan_hash,
    );
    let round = DkgRoundId {
        epoch: plan.epoch,
        key_id,
        first_block: plan.first_block,
        last_block: plan.last_block,
        genesis_hash: dkg_source.genesis_hash(),
    };
    let round_hash = round_id_hash(&round);

    prune_worker_state_to_round(state, &round);
    state
        .transport_keys
        .entry((round.clone(), local_authority.authority_id.clone()))
        .or_insert(local_keys.x25519_public);

    // Seed transport keys from any valid non-zero runtime-provided X25519 keys.
    for authority in &plan.authorities {
        if is_valid_x25519_public_key(&authority.dkg_x25519_public_key) {
            state
                .transport_keys
                .entry((round.clone(), authority.authority_id.clone()))
                .or_insert(authority.dkg_x25519_public_key);
        }
    }

    // Drain any buffered transport keys verified before `active_round` was set.
    let by_stake: BTreeMap<Vec<u8>, u128> = plan
        .authorities
        .iter()
        .map(|a| (a.authority_id.clone(), a.stake))
        .collect();
    let matching_pending: Vec<_> = state
        .pending_transport_keys
        .iter()
        .filter(|((epoch, r_hash, auth_id), _)| {
            *epoch == round.epoch && *r_hash == round_hash && by_stake.contains_key(auth_id)
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (pending_key, registration) in matching_pending {
        state.pending_transport_keys.remove(&pending_key);
        if is_valid_x25519_public_key(&registration.dkg_x25519_public_key) {
            let payload = dkg_transport_key_payload_hash(
                &round,
                &registration.authority_id,
                &registration.dkg_x25519_public_key,
            );
            if verify_sr25519_authority_signature(
                &registration.authority_id,
                payload,
                &registration.signature,
            ) {
                state
                    .transport_keys
                    .entry((round.clone(), registration.authority_id))
                    .or_insert(registration.dkg_x25519_public_key);
            }
        }
    }

    let transport_hash = dkg_transport_key_payload_hash(
        &round,
        &local_authority.authority_id,
        &local_keys.x25519_public,
    );
    let transport_signature = signer.sign(
        local_authority.consensus_key_kind,
        &local_authority.signature_key_hint,
        transport_hash,
    )?;
    let _ = outbound.unbounded_send(WireMessage::DkgTransportKeyV1(
        DkgTransportKeyRegistration {
            epoch: round.epoch,
            round_hash,
            authority_id: local_authority.authority_id.clone(),
            dkg_x25519_public_key: local_keys.x25519_public,
            signature: transport_signature,
        },
    ));

    let mut effective_authorities = plan.authorities.clone();
    for authority in effective_authorities.iter_mut() {
        if let Some(public_key) = state
            .transport_keys
            .get(&(round.clone(), authority.authority_id.clone()))
        {
            authority.dkg_x25519_public_key = *public_key;
        }
    }

    let authorities = effective_authorities
        .iter()
        .map(|a| (a.authority_id.clone(), a.stake, a.dkg_x25519_public_key))
        .collect::<Vec<_>>();
    let atom_plan = plan_from_runtime_authorities(authorities, plan.max_atoms)?;
    let threshold_atoms: usize = atom_plan
        .threshold_weight
        .try_into()
        .map_err(|_| "DKG threshold_weight overflows usize".to_string())?;
    let local_share_ids = local_share_ids_for_authority(&atom_plan, &local_authority.authority_id);
    let eligible_dealer_ids = eligible_authority_ids(&atom_plan);

    // Publish active round context so inbound wire messages can be authenticated immediately.
    state.active_round = Some(ActiveRoundContext {
        round: round.clone(),
        round_hash,
        consensus_source: plan.consensus_source,
        by_stake: by_stake.clone(),
        eligible_authority_ids: eligible_dealer_ids.clone(),
        atom_plan_len: atom_plan.atoms.len(),
        threshold_atoms,
        local_share_ids: local_share_ids.clone(),
    });

    if local_share_ids.is_empty() {
        log::debug!(
            target: "mev-shield-ibe",
            "local DKG authority is below the stake-weighted zero-share cutoff for epoch {}",
            plan.epoch
        );
        return Ok(());
    }

    // Re-attempt decryption of any already-verified commitments whose transport key just arrived.
    {
        let acc = state.rounds.entry(round.clone()).or_default();
        let commitments_snapshot: Vec<DkgDealerCommitmentV1> =
            acc.commitments.values().cloned().collect();
        for commitment in &commitments_snapshot {
            if let Some(sender_x25519) = state
                .transport_keys
                .get(&(round.clone(), commitment.dealer_authority_id.clone()))
                .copied()
            {
                decrypt_and_verify_dealer_shares(
                    acc,
                    &local_keys.x25519_secret,
                    sender_x25519,
                    &local_keys.authority_ids,
                    &local_share_ids,
                    threshold_atoms,
                    commitment,
                );
            }
        }
    }

    // Require at least threshold atom weight to have valid contributory X25519 keys.
    // Wait up to TRANSPORT_KEY_GRACE_TICKS for remaining online peers before dealing so
    // 1 offline validator cannot halt DKG for the entire epoch.
    let ready_atom_weight: u128 = atom_plan
        .atoms
        .iter()
        .filter(|atom| is_valid_x25519_public_key(&atom.dkg_x25519_public_key))
        .fold(0u128, |sum, atom| sum.saturating_add(atom.weight));
    if !state.committed.contains_key(&round) {
        if ready_atom_weight < atom_plan.threshold_weight {
            log::debug!(
                target: "mev-shield-ibe",
                "waiting for DKG transport keys for epoch {} ({}/{} ready atom weight; threshold {})",
                plan.epoch,
                ready_atom_weight,
                atom_plan.total_weight,
                atom_plan.threshold_weight,
            );
            return Ok(());
        }
        if ready_atom_weight < atom_plan.total_weight {
            let waited = state.transport_wait_ticks.entry(round.clone()).or_insert(0);
            if *waited < TRANSPORT_KEY_GRACE_TICKS {
                *waited = waited.saturating_add(1);
                log::debug!(
                    target: "mev-shield-ibe",
                    "waiting grace tick {}/{} for straggler DKG transport keys ({}/{} ready atom weight)",
                    *waited,
                    TRANSPORT_KEY_GRACE_TICKS,
                    ready_atom_weight,
                    atom_plan.total_weight,
                );
                return Ok(());
            }
        }
    }

    let active_local_keys = LocalDkgKeys {
        authority_id: local_authority.authority_id.clone(),
        authority_ids: local_keys.authority_ids.clone(),
        x25519_secret: local_keys.x25519_secret.clone(),
        x25519_public: local_keys.x25519_public,
    };

    let local_commitment = if let Some(existing) = state.committed.get(&round).cloned() {
        existing
    } else {
        let commitment = load_or_create_local_commitment(
            dkg_source,
            &round,
            local_authority,
            &active_local_keys,
            local_stake,
            &atom_plan,
            threshold_atoms,
            signer,
        )?;
        {
            let acc = state.rounds.entry(round.clone()).or_default();
            acc.commitments
                .entry(local_authority.authority_id.clone())
                .or_insert_with(|| commitment.clone());
            decrypt_and_verify_dealer_shares(
                acc,
                &local_keys.x25519_secret,
                local_keys.x25519_public,
                &local_keys.authority_ids,
                &local_share_ids,
                threshold_atoms,
                &commitment,
            );
        }
        state.committed.insert(round.clone(), commitment.clone());
        commitment
    };

    // Rebroadcast our persisted commitment while this epoch remains unpublished so late peers recover.
    let _ = outbound.unbounded_send(WireMessage::DkgDealerCommitmentV1(local_commitment));

    let acc = state.rounds.entry(round.clone()).or_default();
    for (dealer_id, commitment) in acc.commitments.clone() {
        if !eligible_dealer_ids.contains(&dealer_id) {
            continue;
        }
        let vote_key = (local_authority.authority_id.clone(), dealer_id.clone());
        if let Some(existing_vote) = acc.accepted_votes.get(&vote_key).cloned() {
            let _ = outbound.unbounded_send(WireMessage::DkgAcceptanceVoteV1(existing_vote));
            continue;
        }
        let dealer_hash = dealer_commitment_payload_hash(&commitment);
        if !verify_sr25519_authority_signature(
            &dealer_id,
            dealer_hash,
            &commitment.authority_signature,
        ) {
            continue;
        }
        if verify_dealer_commitment_structure_and_pok(&commitment, threshold_atoms).is_err() {
            continue;
        }
        if !all_local_atom_shares_verified_for_dealer(&local_share_ids, &dealer_id, acc) {
            continue;
        }
        let mut vote = DkgAcceptanceVoteV1 {
            version: stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION,
            round: round.clone(),
            voter_authority_id: local_authority.authority_id.clone(),
            accepted_dealer_authority_id: dealer_id.clone(),
            vote_hash: dealer_hash,
            authority_signature: Vec::new(),
        };
        let sig = signer.sign(
            local_authority.consensus_key_kind,
            &local_authority.signature_key_hint,
            acceptance_vote_payload_hash(&vote),
        )?;
        vote.authority_signature = sig;
        outbound
            .unbounded_send(WireMessage::DkgAcceptanceVoteV1(vote.clone()))
            .map_err(|e| format!("broadcast DKG vote: {e}"))?;
        acc.accepted_votes.insert(vote_key, vote);
    }

    let accepted_dealers = select_threshold_accepted_dealers_with_eligible(
        &plan.authorities,
        &eligible_dealer_ids,
        threshold_atoms,
        acc,
    )?;
    if accepted_dealers.is_empty() {
        return Ok(());
    }

    // Give straggler acceptance votes a short grace tick to converge on a single canonical QUAL
    // before computing our first finalized output when not all eligible dealers are accepted yet.
    let existing_variants_for_round = state
        .finalized_outputs
        .keys()
        .filter(|(r, _)| r == &round)
        .count();
    if existing_variants_for_round == 0 && accepted_dealers.len() < eligible_dealer_ids.len() {
        let waited = state.qual_wait_ticks.entry(round.clone()).or_insert(0);
        if *waited < QUAL_CONVERGENCE_GRACE_TICKS {
            *waited = waited.saturating_add(1);
            return Ok(());
        }
    }

    let qual_hash = qual_dealers_hash(&accepted_dealers);
    let output_key = (round.clone(), qual_hash);
    if !state.finalized_outputs.contains_key(&output_key)
        && existing_variants_for_round < MAX_FINALIZED_QUAL_VARIANTS_PER_ROUND
    {
        let local_verified = acc
            .local_verified_shares
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let round_clone = round.clone();
        let consensus_source = plan.consensus_source;
        let atom_plan_clone = atom_plan.clone();
        let local_auth_id = local_authority.authority_id.clone();
        let accepted_dealers_clone = accepted_dealers.clone();
        let bundle = tokio::task::spawn_blocking(move || {
            finalize_local_output(
                &round_clone,
                consensus_source,
                &atom_plan_clone,
                &local_auth_id,
                &accepted_dealers_clone,
                &local_verified,
            )
        })
        .await
        .map_err(|e| format!("finalize_local_output task panicked: {e}"))??;

        let output_key_id = bundle.public.epoch_key.key_id;
        let master_public_key = bundle
            .public
            .epoch_key
            .master_public_key
            .clone()
            .into_inner();
        let publication_hash = epoch_publication_payload_hash(
            round.genesis_hash,
            plan.epoch,
            output_key_id,
            plan.first_block,
            plan.last_block,
            plan.consensus_source,
            &master_public_key,
            bundle.public.epoch_key.total_weight,
            bundle.public.epoch_key.threshold_weight,
            &bundle.public.epoch_key.public_atoms,
        );
        dkg_source.upsert_public_output(bundle.public.clone())?;
        dkg_source.upsert_secret_bundle(bundle.clone())?;

        let mut att = DkgOutputAttestationV1 {
            version: stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION,
            round: round.clone(),
            consensus_source: plan.consensus_source,
            output_key_id,
            authority_id: local_authority.authority_id.clone(),
            stake: local_stake,
            public_output_hash: publication_hash,
            authority_signature: Vec::new(),
        };
        att.authority_signature = signer.sign(
            local_authority.consensus_key_kind,
            &local_authority.signature_key_hint,
            output_attestation_payload_hash(&att),
        )?;
        acc.output_attestations
            .entry((publication_hash, local_authority.authority_id.clone()))
            .or_insert_with(|| att.clone());

        state.finalized_outputs.insert(
            output_key.clone(),
            FinalizedRoundOutput {
                bundle,
                publication_hash,
                local_attestation: att,
            },
        );
    }

    // Rebroadcast our local output attestation(s) and check if ANY finalized QUAL variant
    // has gathered threshold attestations for on-chain publication.
    let round_outputs: Vec<(H256, H256, DkgOutputAttestationV1, EpochSecretShareBundle)> = state
        .finalized_outputs
        .iter()
        .filter(|((r, _), _)| r == &round)
        .map(|((_, qh), out)| {
            (
                *qh,
                out.publication_hash,
                out.local_attestation.clone(),
                out.bundle.clone(),
            )
        })
        .collect();

    let acc = state.rounds.entry(round.clone()).or_default();
    for (variant_qual_hash, publication_hash, local_att, bundle) in round_outputs {
        let _ = outbound.unbounded_send(WireMessage::DkgOutputAttestationV1(local_att));

        let (attestation_weight, attestation_threshold, attestations) =
            verified_output_attestations_for_publication(
                &plan.authorities,
                &eligible_dealer_ids,
                acc,
                publication_hash,
            )?;
        if attestation_weight < attestation_threshold {
            log::debug!(
                target: "mev-shield-ibe",
                "DKG output for epoch {} (qual {:?}) finalized locally with {} attested stake; waiting for threshold {}",
                plan.epoch,
                variant_qual_hash,
                attestation_weight,
                attestation_threshold,
            );
            continue;
        }

        let pub_key = (round.clone(), variant_qual_hash);
        let previous_publication_weight = state
            .last_publication_attestation_weight
            .get(&pub_key)
            .copied()
            .unwrap_or(0);
        if attestation_weight <= previous_publication_weight {
            continue;
        }

        if let Some(tx) = epoch_publication_tx {
            let publication = EpochDkgPublication {
                epoch: plan.epoch,
                key_id: bundle.public.epoch_key.key_id,
                first_block: plan.first_block,
                last_block: plan.last_block,
                consensus_source: plan.consensus_source,
                master_public_key: bundle
                    .public
                    .epoch_key
                    .master_public_key
                    .clone()
                    .into_inner(),
                total_weight: bundle.public.epoch_key.total_weight,
                threshold_weight: bundle.public.epoch_key.threshold_weight,
                public_atoms: bundle
                    .public
                    .epoch_key
                    .public_atoms
                    .iter()
                    .cloned()
                    .collect(),
                public_output_hash: publication_hash,
                attestations,
            };
            if tx.unbounded_send(publication).is_ok() {
                state
                    .last_publication_attestation_weight
                    .insert(pub_key, attestation_weight);
            }
        }
    }

    Ok(())
}

fn verified_output_attestations_for_publication(
    authorities: &[DkgAuthorityInfo],
    eligible_authority_ids: &BTreeSet<Vec<u8>>,
    acc: &DkgRoundAccumulator,
    publication_hash: H256,
) -> Result<
    (
        u128,
        u128,
        Vec<mev_shield_ibe_runtime_api::DkgOutputAttestation>,
    ),
    String,
> {
    let total_stake = authorities.iter().try_fold(0u128, |sum, authority| {
        sum.checked_add(authority.stake)
            .ok_or_else(|| "DKG output attestation total stake overflow".to_string())
    })?;
    let threshold_stake = super::dkg_weighting::two_thirds_plus_one(total_stake)
        .map_err(|err| format!("DKG output attestation threshold calculation failed: {err:?}"))?;

    let by_authority: BTreeMap<Vec<u8>, u128> = authorities
        .iter()
        .map(|authority| (authority.authority_id.clone(), authority.stake))
        .collect();

    let mut seen = BTreeSet::<Vec<u8>>::new();
    let mut attested_stake = 0u128;
    let mut attestations = Vec::new();

    for ((hash, _), attestation) in acc.output_attestations.iter() {
        if *hash != publication_hash
            || attestation.version != stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION
            || attestation.public_output_hash != publication_hash
            || !eligible_authority_ids.contains(&attestation.authority_id)
            || !seen.insert(attestation.authority_id.clone())
        {
            continue;
        }

        let Some(expected_stake) = by_authority.get(&attestation.authority_id).copied() else {
            continue;
        };
        if attestation.stake != expected_stake {
            continue;
        }

        if !verify_sr25519_authority_signature(
            &attestation.authority_id,
            output_attestation_payload_hash(attestation),
            &attestation.authority_signature,
        ) {
            continue;
        }

        attested_stake = attested_stake.saturating_add(expected_stake);
        attestations.push(mev_shield_ibe_runtime_api::DkgOutputAttestation {
            authority_id: attestation.authority_id.clone(),
            stake: expected_stake,
            public_output_hash: attestation.public_output_hash,
            signature: attestation.authority_signature.clone(),
        });
    }

    Ok((attested_stake, threshold_stake, attestations))
}

fn local_share_ids_for_authority(
    atom_plan: &super::dkg_weighting::DkgAtomPlan<Vec<u8>>,
    authority_id: &[u8],
) -> BTreeSet<u32> {
    atom_plan
        .atoms
        .iter()
        .filter(|atom| atom.authority_id.as_slice() == authority_id)
        .map(|atom| atom.share_id)
        .collect()
}

fn eligible_authority_ids(
    atom_plan: &super::dkg_weighting::DkgAtomPlan<Vec<u8>>,
) -> BTreeSet<Vec<u8>> {
    atom_plan
        .atoms
        .iter()
        .map(|atom| atom.authority_id.clone())
        .collect()
}

fn all_local_atom_shares_verified_for_dealer(
    local_share_ids: &BTreeSet<u32>,
    dealer_id: &[u8],
    acc: &DkgRoundAccumulator,
) -> bool {
    !local_share_ids.is_empty()
        && local_share_ids.iter().all(|share_id| {
            acc.local_verified_shares
                .contains_key(&(dealer_id.to_vec(), *share_id))
        })
}

#[cfg(test)]
fn select_threshold_accepted_dealers(
    authorities: &[DkgAuthorityInfo],
    threshold_atoms: usize,
    acc: &DkgRoundAccumulator,
) -> Result<Vec<DkgDealerCommitmentV1>, String> {
    let eligible_dealer_ids = authorities
        .iter()
        .map(|a| a.authority_id.clone())
        .collect::<BTreeSet<_>>();
    select_threshold_accepted_dealers_with_eligible(
        authorities,
        &eligible_dealer_ids,
        threshold_atoms,
        acc,
    )
}

fn select_threshold_accepted_dealers_with_eligible(
    authorities: &[DkgAuthorityInfo],
    eligible_dealer_ids: &BTreeSet<Vec<u8>>,
    threshold_atoms: usize,
    acc: &DkgRoundAccumulator,
) -> Result<Vec<DkgDealerCommitmentV1>, String> {
    let by_stake: BTreeMap<Vec<u8>, u128> = authorities
        .iter()
        .map(|a| (a.authority_id.clone(), a.stake))
        .collect();
    let total_stake = authorities
        .iter()
        .fold(0u128, |s, a| s.saturating_add(a.stake));
    let threshold = super::dkg_weighting::two_thirds_plus_one(total_stake)
        .map_err(|e| format!("DKG dealer threshold calculation failed: {e:?}"))?;
    let mut valid_commitments = BTreeMap::<Vec<u8>, DkgDealerCommitmentV1>::new();
    let mut commitment_hashes = BTreeMap::<Vec<u8>, H256>::new();
    for (dealer_id, commitment) in acc.commitments.iter() {
        if !eligible_dealer_ids.contains(dealer_id) {
            continue;
        }
        let Some(expected_stake) = by_stake.get(dealer_id).copied() else {
            continue;
        };
        if commitment.dealer_stake != expected_stake
            || commitment.version != stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION
        {
            continue;
        }
        if verify_dealer_commitment_structure_and_pok(commitment, threshold_atoms).is_err() {
            continue;
        }
        let hash = dealer_commitment_payload_hash(commitment);
        if verify_sr25519_authority_signature(dealer_id, hash, &commitment.authority_signature) {
            valid_commitments.insert(dealer_id.clone(), commitment.clone());
            commitment_hashes.insert(dealer_id.clone(), hash);
        }
    }
    let mut valid_votes_for_dealer = BTreeMap::<Vec<u8>, BTreeSet<Vec<u8>>>::new();
    for ((voter_id, dealer_id), vote) in acc.accepted_votes.iter() {
        if !eligible_dealer_ids.contains(voter_id)
            || !valid_commitments.contains_key(dealer_id)
            || !by_stake.contains_key(voter_id)
        {
            continue;
        }
        let Some(expected_hash) = commitment_hashes.get(dealer_id) else {
            continue;
        };
        if vote.vote_hash != *expected_hash
            || vote.version != stp_mev_shield_ibe::MEV_SHIELD_IBE_VERSION
        {
            continue;
        }
        if verify_sr25519_authority_signature(
            voter_id,
            acceptance_vote_payload_hash(vote),
            &vote.authority_signature,
        ) {
            valid_votes_for_dealer
                .entry(dealer_id.clone())
                .or_default()
                .insert(voter_id.clone());
        }
    }
    // Deterministically collect ALL dealers whose acceptance votes reach threshold,
    // without early-breaking on the first subset that crosses threshold.
    let mut accepted = Vec::new();
    let mut accepted_dealer_weight = 0u128;
    for (dealer_id, commitment) in valid_commitments.iter() {
        let vote_weight = valid_votes_for_dealer
            .get(dealer_id)
            .into_iter()
            .flat_map(|voters| voters.iter())
            .filter_map(|voter| by_stake.get(voter))
            .fold(0u128, |s, w| s.saturating_add(*w));
        if vote_weight >= threshold {
            accepted_dealer_weight =
                accepted_dealer_weight.saturating_add(*by_stake.get(dealer_id).unwrap_or(&0));
            accepted.push(commitment.clone());
        }
    }
    if accepted_dealer_weight >= threshold {
        Ok(accepted)
    } else {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod mev_shield_dkg_worker_unit_tests {
    use super::*;
    use crate::mev_shield_ibe::crypto::Scalar;
    use crate::mev_shield_ibe::dkg_protocol::VerifiedDealerShare;
    use crate::mev_shield_ibe::dkg_weighting::{DkgAtomPlan, DkgShareAtom};

    fn atom(authority_id: Vec<u8>, share_id: u32) -> DkgShareAtom<Vec<u8>> {
        DkgShareAtom {
            authority_id,
            dkg_x25519_public_key: [share_id as u8; 32],
            share_id,
            weight: 1,
        }
    }

    fn verified(dealer: &[u8], share_id: u32) -> VerifiedDealerShare {
        VerifiedDealerShare {
            dealer_authority_id: dealer.to_vec(),
            share_id,
            scalar: Scalar::from(u64::from(share_id)),
        }
    }

    #[test]
    fn local_share_ids_select_only_this_authority_atoms() {
        let local = b"local".to_vec();
        let other = b"other".to_vec();
        let plan = DkgAtomPlan {
            atoms: vec![
                atom(local.clone(), 1),
                atom(other, 2),
                atom(local.clone(), 3),
            ],
            total_weight: 3,
            threshold_weight: 3,
        };

        let ids = local_share_ids_for_authority(&plan, &local);
        assert_eq!(ids.iter().copied().collect::<Vec<_>>(), vec![1, 3]);
    }

    #[test]
    fn dealer_vote_requires_every_local_atom_share() {
        let dealer = b"dealer".to_vec();
        let local_ids = [1_u32, 3_u32].into_iter().collect::<BTreeSet<_>>();
        let mut acc = DkgRoundAccumulator::default();

        assert!(!all_local_atom_shares_verified_for_dealer(
            &local_ids, &dealer, &acc
        ));

        acc.local_verified_shares
            .insert((dealer.clone(), 1), verified(&dealer, 1));
        assert!(!all_local_atom_shares_verified_for_dealer(
            &local_ids, &dealer, &acc
        ));

        acc.local_verified_shares
            .insert((dealer.clone(), 3), verified(&dealer, 3));
        assert!(all_local_atom_shares_verified_for_dealer(
            &local_ids, &dealer, &acc
        ));
    }

    #[test]
    fn dealer_vote_rejects_empty_local_atom_assignment() {
        let acc = DkgRoundAccumulator::default();
        assert!(!all_local_atom_shares_verified_for_dealer(
            &BTreeSet::new(),
            b"dealer",
            &acc
        ));
    }

    #[test]
    fn dealer_vote_does_not_count_other_dealers_shares() {
        let dealer = b"dealer-a".to_vec();
        let other = b"dealer-b".to_vec();
        let local_ids = [1_u32].into_iter().collect::<BTreeSet<_>>();
        let mut acc = DkgRoundAccumulator::default();
        acc.local_verified_shares
            .insert((other.clone(), 1), verified(&other, 1));

        assert!(!all_local_atom_shares_verified_for_dealer(
            &local_ids, &dealer, &acc
        ));
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::field_reassign_with_default,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]
mod comprehensive_green_path_tests {
    use super::*;
    use crate::mev_shield_ibe::crypto::{
        combine_identity_key, derive_partial_identity_key, verify_partial_identity_key,
    };
    use crate::mev_shield_ibe::dkg_weighting::two_thirds_plus_one;
    use mev_shield_ibe_runtime_api::{DkgConsensusSource, DkgOutputAttestation};
    use sp_core::{Pair, crypto::ByteArray, sr25519};
    use stp_mev_shield_ibe::{KEY_ID_LEN, MEV_SHIELD_IBE_VERSION};
    use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

    struct TestAuthority {
        pair: sr25519::Pair,
        authority_id: Vec<u8>,
        stake: u128,
        x25519_seed: [u8; 32],
        x25519_public: [u8; 32],
    }

    impl TestAuthority {
        fn new(seed: u8, stake: u128) -> Self {
            let pair = sr25519::Pair::from_seed(&[seed; 32]);
            let authority_id = pair.public().to_raw_vec();
            let x25519_seed = [seed.wrapping_add(100); 32];
            let x25519_public = X25519PublicKey::from(&StaticSecret::from(x25519_seed)).to_bytes();
            Self {
                pair,
                authority_id,
                stake,
                x25519_seed,
                x25519_public,
            }
        }

        fn local_keys(&self) -> LocalDkgKeys {
            LocalDkgKeys {
                authority_id: self.authority_id.clone(),
                authority_ids: vec![self.authority_id.clone()],
                x25519_secret: StaticSecret::from(self.x25519_seed),
                x25519_public: self.x25519_public,
            }
        }

        fn runtime_info(&self) -> DkgAuthorityInfo {
            DkgAuthorityInfo {
                hotkey_account_id: self.authority_id.clone(),
                consensus_key_kind: DkgConsensusKeyKind::BabeSr25519,
                authority_id: self.authority_id.clone(),
                stake: self.stake,
                dkg_x25519_public_key: self.x25519_public,
            }
        }

        fn sign_hash(&self, hash: H256) -> Vec<u8> {
            self.pair.sign(hash.as_fixed_bytes()).to_raw_vec()
        }
    }

    #[test]
    fn stake_weighted_dkg_green_path_reconstructs_finality_bound_block_key() {
        let authorities = vec![
            TestAuthority::new(11, 60),
            TestAuthority::new(22, 25),
            TestAuthority::new(33, 14),
            TestAuthority::new(44, 7),
            TestAuthority::new(55, 4),
        ];
        let runtime_authorities = authorities
            .iter()
            .map(TestAuthority::runtime_info)
            .collect::<Vec<_>>();
        let plan = mev_shield_ibe_runtime_api::EpochDkgPlan {
            epoch: 41,
            first_block: 4_000,
            last_block: 4_999,
            consensus_source: DkgConsensusSource::PosBabeRootValidators,
            authorities: runtime_authorities.clone(),
            max_atoms: 31,
        };
        let atom_plan = plan_from_runtime_authorities(
            runtime_authorities
                .iter()
                .map(|a| (a.authority_id.clone(), a.stake, a.dkg_x25519_public_key))
                .collect(),
            plan.max_atoms,
        )
        .expect("stake weighted atom plan builds");
        assert_eq!(atom_plan.total_weight, u128::from(plan.max_atoms));
        assert_eq!(
            atom_plan.threshold_weight,
            two_thirds_plus_one(atom_plan.total_weight).expect("threshold computes")
        );
        assert!(
            authorities.iter().all(|authority| atom_plan
                .atoms
                .iter()
                .any(|atom| atom.authority_id == authority.authority_id)),
            "every active validator receives at least one atom"
        );

        let local = &authorities[0];
        let local_share_ids = local_share_ids_for_authority(&atom_plan, &local.authority_id);
        assert!(local_share_ids.len() > 1);

        let round = DkgRoundId {
            epoch: plan.epoch,
            key_id: [77u8; KEY_ID_LEN],
            first_block: plan.first_block,
            last_block: plan.last_block,
            genesis_hash: H256::repeat_byte(9),
        };

        let mut commitments = BTreeMap::<Vec<u8>, DkgDealerCommitmentV1>::new();
        for authority in &authorities {
            let keys = authority.local_keys();
            let mut commitment = build_dealer_commitment(
                &mut OsRng,
                round.clone(),
                &keys,
                authority.stake,
                &atom_plan,
                Vec::new(),
            )
            .expect("dealer commitment builds");
            let hash = dealer_commitment_payload_hash(&commitment);
            commitment.authority_signature = authority.sign_hash(hash);
            assert!(verify_sr25519_authority_signature(
                &authority.authority_id,
                hash,
                &commitment.authority_signature
            ));
            assert_eq!(commitment.encrypted_shares.len(), atom_plan.atoms.len());
            commitments.insert(authority.authority_id.clone(), commitment);
        }

        let mut verified_by_recipient = BTreeMap::<Vec<u8>, Vec<VerifiedDealerShare>>::new();
        let mut worker_acc = DkgRoundAccumulator::default();
        worker_acc.commitments = commitments.clone();

        let threshold_atoms = usize::try_from(atom_plan.threshold_weight).unwrap();
        let x25519_by_authority: BTreeMap<Vec<u8>, [u8; 32]> = authorities
            .iter()
            .map(|a| (a.authority_id.clone(), a.x25519_public))
            .collect();

        for commitment in commitments.values() {
            let dealer_x25519 = x25519_by_authority[&commitment.dealer_authority_id];
            for authority in &authorities {
                let keys = authority.local_keys();
                let mut verified_share_ids = BTreeSet::new();
                for encrypted in commitment
                    .encrypted_shares
                    .iter()
                    .filter(|share| share.recipient_authority_id == authority.authority_id)
                {
                    let plain =
                        decrypt_share(&keys.x25519_secret, dealer_x25519, &round, encrypted)
                            .expect("recipient decrypts its addressed DKG atom share");
                    verify_plain_share(commitment, &plain, threshold_atoms)
                        .expect("plain DKG atom share verifies against dealer commitments");
                    let scalar = crate::mev_shield_ibe::dkg_protocol::scalar_from_bytes_for_worker(
                        &plain.secret_scalar,
                    )
                    .expect("plain share scalar decodes");
                    let verified = VerifiedDealerShare {
                        dealer_authority_id: plain.dealer_authority_id.clone(),
                        share_id: plain.share_id,
                        scalar,
                    };
                    verified_share_ids.insert(plain.share_id);
                    verified_by_recipient
                        .entry(authority.authority_id.clone())
                        .or_default()
                        .push(verified.clone());
                    if authority.authority_id == local.authority_id {
                        worker_acc.local_verified_shares.insert(
                            (plain.dealer_authority_id.clone(), plain.share_id),
                            verified,
                        );
                    }
                }
                assert_eq!(
                    verified_share_ids,
                    local_share_ids_for_authority(&atom_plan, &authority.authority_id)
                );
            }
        }

        let first_dealer_id = authorities[0].authority_id.clone();
        let first_local_share = worker_acc
            .local_verified_shares
            .iter()
            .find(|((dealer_id, _), _)| *dealer_id == first_dealer_id)
            .map(|(key, share)| (key.clone(), share.clone()))
            .expect("first dealer has local shares");
        let mut partial_acc = DkgRoundAccumulator::default();
        partial_acc
            .local_verified_shares
            .insert(first_local_share.0, first_local_share.1);
        assert!(!all_local_atom_shares_verified_for_dealer(
            &local_share_ids,
            &first_dealer_id,
            &partial_acc
        ));
        assert!(all_local_atom_shares_verified_for_dealer(
            &local_share_ids,
            &first_dealer_id,
            &worker_acc
        ));

        for commitment in commitments.values() {
            let vote_hash = dealer_commitment_payload_hash(commitment);
            for voter in &authorities {
                let mut vote = DkgAcceptanceVoteV1 {
                    version: MEV_SHIELD_IBE_VERSION,
                    round: round.clone(),
                    voter_authority_id: voter.authority_id.clone(),
                    accepted_dealer_authority_id: commitment.dealer_authority_id.clone(),
                    vote_hash,
                    authority_signature: Vec::new(),
                };
                vote.authority_signature = voter.sign_hash(acceptance_vote_payload_hash(&vote));
                assert!(verify_sr25519_authority_signature(
                    &voter.authority_id,
                    acceptance_vote_payload_hash(&vote),
                    &vote.authority_signature
                ));
                worker_acc.accepted_votes.insert(
                    (
                        voter.authority_id.clone(),
                        commitment.dealer_authority_id.clone(),
                    ),
                    vote,
                );
            }
        }

        let accepted_dealers =
            select_threshold_accepted_dealers(&runtime_authorities, threshold_atoms, &worker_acc)
                .expect("threshold accepted dealers are selected");
        // All 5 accepted dealers must be included (no early break on first subset crossing threshold).
        assert_eq!(accepted_dealers.len(), authorities.len());
        let by_stake = runtime_authorities
            .iter()
            .map(|a| (a.authority_id.clone(), a.stake))
            .collect::<BTreeMap<_, _>>();
        let total_stake = runtime_authorities
            .iter()
            .fold(0u128, |sum, authority| sum.saturating_add(authority.stake));
        let stake_threshold =
            crate::mev_shield_ibe::dkg_weighting::two_thirds_plus_one(total_stake)
                .expect("stake threshold computes");
        let accepted_stake = accepted_dealers.iter().fold(0u128, |sum, dealer| {
            sum.saturating_add(*by_stake.get(&dealer.dealer_authority_id).unwrap())
        });
        assert!(accepted_stake >= stake_threshold);

        let mut bundles = Vec::new();
        for authority in &authorities {
            let verified = verified_by_recipient
                .get(&authority.authority_id)
                .expect("recipient has verified shares")
                .clone();
            let bundle = finalize_local_output(
                &round,
                plan.consensus_source,
                &atom_plan,
                &authority.authority_id,
                &accepted_dealers,
                &verified,
            )
            .expect("local DKG output finalizes");
            let expected_local_ids =
                local_share_ids_for_authority(&atom_plan, &authority.authority_id);
            assert_eq!(bundle.validator_authority, authority.authority_id);
            assert_eq!(bundle.local_atoms.len(), expected_local_ids.len());
            assert!(
                bundle
                    .local_atoms
                    .iter()
                    .all(|atom| expected_local_ids.contains(&atom.public.share_id))
            );
            assert_eq!(bundle.public.epoch_key.epoch, round.epoch);
            assert_ne!(bundle.public.epoch_key.key_id, [0u8; KEY_ID_LEN]);
            assert_eq!(bundle.public.epoch_key.first_block, round.first_block);
            assert_eq!(bundle.public.epoch_key.last_block, round.last_block);
            assert_eq!(bundle.public.epoch_key.total_weight, atom_plan.total_weight);
            assert_eq!(
                bundle.public.epoch_key.threshold_weight,
                atom_plan.threshold_weight
            );
            assert_eq!(bundle.public.public_atoms.len(), atom_plan.atoms.len());
            assert_eq!(bundle.public.total_public_weight(), atom_plan.total_weight);
            bundles.push(bundle);
        }
        for bundle in bundles.iter().skip(1) {
            assert_eq!(bundle.public.encode(), bundles[0].public.encode());
        }
        let output_key_id = bundles[0].public.epoch_key.key_id;

        let target_block = round.first_block + 2;
        let finalized_number = target_block
            .checked_sub(1)
            .expect("target block has a finalized ordering predecessor");
        let finalized_hash = H256::repeat_byte(88);
        let mut partial_identity_shares = Vec::new();
        for bundle in &bundles {
            for atom in &bundle.local_atoms {
                let share = derive_partial_identity_key(
                    round.genesis_hash,
                    bundle,
                    target_block,
                    stp_mev_shield_ibe::IbeIdentityKind::Block,
                    atom,
                    finalized_number,
                    finalized_hash,
                )
                .expect("partial identity key derives");
                let public_atom = bundle
                    .public
                    .public_atom(share.share_id)
                    .expect("public atom exists for partial identity share");
                assert!(verify_partial_identity_key(
                    round.genesis_hash,
                    public_atom,
                    &share
                ));
                partial_identity_shares.push(share);
            }
        }
        let block_key = combine_identity_key(
            round.genesis_hash,
            &bundles[0].public,
            target_block,
            stp_mev_shield_ibe::IbeIdentityKind::Block,
            Some(finalized_hash),
            &partial_identity_shares,
        )
        .expect("threshold partial identity shares combine into a block decryption key");
        assert_eq!(block_key.version, MEV_SHIELD_IBE_VERSION);
        assert_eq!(block_key.epoch, round.epoch);
        assert_eq!(block_key.target_block, target_block);
        assert_eq!(block_key.key_id, output_key_id);
        assert_eq!(block_key.finalized_ordering_block_number, finalized_number);
        assert_eq!(block_key.finalized_ordering_block_hash, finalized_hash);
        assert!(!block_key.identity_decryption_key.is_empty());

        let master_public_key = bundles[0]
            .public
            .epoch_key
            .master_public_key
            .as_slice()
            .to_vec();
        let publication_hash = epoch_publication_payload_hash(
            round.genesis_hash,
            plan.epoch,
            output_key_id,
            round.first_block,
            round.last_block,
            plan.consensus_source,
            &master_public_key,
            bundles[0].public.epoch_key.total_weight,
            bundles[0].public.epoch_key.threshold_weight,
            &bundles[0].public.epoch_key.public_atoms,
        );
        let mut publication_attestations = Vec::new();
        for authority in &authorities {
            let mut attestation = DkgOutputAttestationV1 {
                version: MEV_SHIELD_IBE_VERSION,
                round: round.clone(),
                consensus_source: plan.consensus_source,
                output_key_id,
                authority_id: authority.authority_id.clone(),
                stake: authority.stake,
                public_output_hash: publication_hash,
                authority_signature: Vec::new(),
            };
            attestation.authority_signature =
                authority.sign_hash(output_attestation_payload_hash(&attestation));
            assert!(verify_sr25519_authority_signature(
                &authority.authority_id,
                output_attestation_payload_hash(&attestation),
                &attestation.authority_signature
            ));
            publication_attestations.push(DkgOutputAttestation {
                authority_id: attestation.authority_id,
                stake: attestation.stake,
                public_output_hash: attestation.public_output_hash,
                signature: attestation.authority_signature,
            });
        }
        let publication = EpochDkgPublication {
            epoch: plan.epoch,
            key_id: output_key_id,
            first_block: round.first_block,
            last_block: round.last_block,
            consensus_source: plan.consensus_source,
            master_public_key,
            total_weight: bundles[0].public.epoch_key.total_weight,
            threshold_weight: bundles[0].public.epoch_key.threshold_weight,
            public_atoms: bundles[0]
                .public
                .epoch_key
                .public_atoms
                .iter()
                .cloned()
                .collect(),
            public_output_hash: publication_hash,
            attestations: publication_attestations,
        };
        assert_eq!(publication.attestations.len(), authorities.len());
        assert_eq!(publication.public_output_hash, publication_hash);
        assert!(
            publication
                .attestations
                .iter()
                .fold(0u128, |sum, att| sum.saturating_add(att.stake))
                >= stake_threshold
        );
    }

    #[test]
    fn import_rejects_unauthenticated_overwrites_and_low_order_x25519() {
        let authorities = vec![
            TestAuthority::new(1, 50),
            TestAuthority::new(2, 30),
            TestAuthority::new(3, 20),
        ];
        let runtime_authorities: Vec<_> = authorities
            .iter()
            .map(TestAuthority::runtime_info)
            .collect();
        let atom_plan = plan_from_runtime_authorities(
            runtime_authorities
                .iter()
                .map(|a| (a.authority_id.clone(), a.stake, a.dkg_x25519_public_key))
                .collect(),
            20,
        )
        .unwrap();
        let threshold_atoms = usize::try_from(atom_plan.threshold_weight).unwrap();
        let round = DkgRoundId {
            epoch: 5,
            key_id: [3u8; KEY_ID_LEN],
            first_block: 500,
            last_block: 599,
            genesis_hash: H256::repeat_byte(7),
        };
        let round_hash = round_id_hash(&round);

        let mut state = WorkerState::default();
        state.active_round = Some(ActiveRoundContext {
            round: round.clone(),
            round_hash,
            consensus_source: DkgConsensusSource::PosBabeRootValidators,
            by_stake: runtime_authorities
                .iter()
                .map(|a| (a.authority_id.clone(), a.stake))
                .collect(),
            eligible_authority_ids: eligible_authority_ids(&atom_plan),
            atom_plan_len: atom_plan.atoms.len(),
            threshold_atoms,
            local_share_ids: local_share_ids_for_authority(
                &atom_plan,
                &authorities[0].authority_id,
            ),
        });
        for auth in &authorities {
            state.transport_keys.insert(
                (round.clone(), auth.authority_id.clone()),
                auth.x25519_public,
            );
        }
        let local_keys = authorities[0].local_keys();

        // Low-order X25519 key registration must be dropped even with a valid signature.
        let low_order = [0u8; 32];
        let mut reg = DkgTransportKeyRegistration {
            epoch: round.epoch,
            round_hash,
            authority_id: authorities[1].authority_id.clone(),
            dkg_x25519_public_key: low_order,
            signature: Vec::new(),
        };
        reg.signature = authorities[1].sign_hash(dkg_transport_key_payload_hash(
            &round,
            &reg.authority_id,
            &reg.dkg_x25519_public_key,
        ));
        import_dkg_wire_message(&mut state, &local_keys, WireMessage::DkgTransportKeyV1(reg));
        assert_eq!(
            state
                .transport_keys
                .get(&(round.clone(), authorities[1].authority_id.clone()))
                .copied(),
            Some(authorities[1].x25519_public)
        );

        // Valid signed commitment from authority[1] is accepted.
        let mut valid_commitment = build_dealer_commitment(
            &mut OsRng,
            round.clone(),
            &authorities[1].local_keys(),
            authorities[1].stake,
            &atom_plan,
            Vec::new(),
        )
        .unwrap();
        valid_commitment.authority_signature =
            authorities[1].sign_hash(dealer_commitment_payload_hash(&valid_commitment));
        let original_hash = dealer_commitment_payload_hash(&valid_commitment);
        import_dkg_wire_message(
            &mut state,
            &local_keys,
            WireMessage::DkgDealerCommitmentV1(valid_commitment.clone()),
        );
        assert_eq!(
            dealer_commitment_payload_hash(
                &state.rounds[&round].commitments[&authorities[1].authority_id]
            ),
            original_hash
        );

        // Forged / spoofed replacement commitment must NOT overwrite the verified entry.
        let mut forged = valid_commitment.clone();
        forged.pok_response = vec![0xAA; 32];
        forged.authority_signature = vec![0xBB; 64];
        import_dkg_wire_message(
            &mut state,
            &local_keys,
            WireMessage::DkgDealerCommitmentV1(forged),
        );
        assert_eq!(
            dealer_commitment_payload_hash(
                &state.rounds[&round].commitments[&authorities[1].authority_id]
            ),
            original_hash
        );

        // Second valid equivocating commitment from the same dealer must ALSO NOT overwrite.
        let mut equivocating = build_dealer_commitment(
            &mut OsRng,
            round.clone(),
            &authorities[1].local_keys(),
            authorities[1].stake,
            &atom_plan,
            Vec::new(),
        )
        .unwrap();
        equivocating.authority_signature =
            authorities[1].sign_hash(dealer_commitment_payload_hash(&equivocating));
        import_dkg_wire_message(
            &mut state,
            &local_keys,
            WireMessage::DkgDealerCommitmentV1(equivocating),
        );
        assert_eq!(
            dealer_commitment_payload_hash(
                &state.rounds[&round].commitments[&authorities[1].authority_id]
            ),
            original_hash
        );
    }

    #[test]
    fn offline_minority_peer_without_transport_key_does_not_halt_dkg() {
        // Authority 3 (10% stake) is offline and never registers an X25519 transport key.
        let online = vec![
            TestAuthority::new(10, 40),
            TestAuthority::new(20, 30),
            TestAuthority::new(30, 20),
        ];
        let offline = TestAuthority::new(40, 10);
        let mut runtime_authorities: Vec<_> =
            online.iter().map(TestAuthority::runtime_info).collect();
        let mut offline_info = offline.runtime_info();
        offline_info.dkg_x25519_public_key = [0u8; 32];
        runtime_authorities.push(offline_info);

        let atom_plan = plan_from_runtime_authorities(
            runtime_authorities
                .iter()
                .map(|a| (a.authority_id.clone(), a.stake, a.dkg_x25519_public_key))
                .collect(),
            30,
        )
        .unwrap();
        let threshold_atoms = usize::try_from(atom_plan.threshold_weight).unwrap();
        let round = DkgRoundId {
            epoch: 9,
            key_id: [12u8; KEY_ID_LEN],
            first_block: 900,
            last_block: 999,
            genesis_hash: H256::repeat_byte(3),
        };

        // Online dealers build commitments skipping the offline peer's zero X25519 key.
        let mut commitments = Vec::new();
        for auth in &online {
            let mut c = build_dealer_commitment(
                &mut OsRng,
                round.clone(),
                &auth.local_keys(),
                auth.stake,
                &atom_plan,
                Vec::new(),
            )
            .expect("dealer commitment succeeds with 1 offline minority peer");
            c.authority_signature = auth.sign_hash(dealer_commitment_payload_hash(&c));
            commitments.push(c);
        }

        // All online authorities decrypt, verify, and finalize identical public outputs.
        let mut bundles = Vec::new();
        for recipient in &online {
            let keys = recipient.local_keys();
            let mut verified = Vec::new();
            for (dealer, commitment) in online.iter().zip(commitments.iter()) {
                for enc in commitment
                    .encrypted_shares
                    .iter()
                    .filter(|s| s.recipient_authority_id == recipient.authority_id)
                {
                    let plain =
                        decrypt_share(&keys.x25519_secret, dealer.x25519_public, &round, enc)
                            .unwrap();
                    verify_plain_share(commitment, &plain, threshold_atoms).unwrap();
                    let scalar = crate::mev_shield_ibe::dkg_protocol::scalar_from_bytes_for_worker(
                        &plain.secret_scalar,
                    )
                    .unwrap();
                    verified.push(VerifiedDealerShare {
                        dealer_authority_id: plain.dealer_authority_id,
                        share_id: plain.share_id,
                        scalar,
                    });
                }
            }
            let bundle = finalize_local_output(
                &round,
                DkgConsensusSource::PosBabeRootValidators,
                &atom_plan,
                &recipient.authority_id,
                &commitments,
                &verified,
            )
            .expect("online authority finalizes despite offline minority peer");
            bundles.push(bundle);
        }
        for bundle in bundles.iter().skip(1) {
            assert_eq!(bundle.public.encode(), bundles[0].public.encode());
        }
    }
}

#[cfg(test)]
mod epoch_publication_public_atoms_regression {
    #[test]
    fn epoch_dkg_publication_never_uses_empty_public_atoms() {
        let source = include_str!("dkg_worker.rs");
        let forbidden = ["public_atoms", ": ", "Vec", "::new()"].concat();
        assert!(
            !source.contains(&forbidden),
            "EpochDkgPublication must publish the public share atoms bound by its output hash",
        );
    }
}
