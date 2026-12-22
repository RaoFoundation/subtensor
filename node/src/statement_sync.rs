//! Millisecond Negentropy range-based set reconciliation over `/<genesis>/statements-sync/1`.

use codec::{DecodeAll, Encode};
use futures::StreamExt;
use sc_network::{
    IfDisconnected, NetworkBackend, PeerId, ProtocolName, ReputationChange,
    request_responses::{IncomingRequest, OutgoingResponse},
    service::traits::NetworkService,
};
use sc_network_sync::SyncingService;
use sp_consensus::SyncOracle;
use sp_core::H256;
use sp_runtime::traits::Block as BlockT;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};
use subtensor_statement::{Hash, Statement, StatementSource, SubmitResult};
use subtensor_statement_store::{
    Store, now_ms,
    sync::{
        MAX_FETCH_BYTES, MAX_FETCH_HASHES, MAX_FRAME_BYTES, RangeSession, ResponderCache,
        SYNC_SLICE_MS, SyncRequest, SyncResponse, SyncStepError, handle_request_cached,
    },
};
use tokio::sync::Semaphore;

const SYNC_INTERVAL: Duration = Duration::from_secs(60);
const CATCHUP_RETRY_INTERVAL: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const RECENT_SYNC_SPAN_MS: u64 = 3600 * 1000;
const MAX_CONCURRENT_INBOUND: usize = 4;
const MIN_SPLIT_SPAN_MS: u64 = 1;

const INVALID_SYNC_STATEMENT_REP: ReputationChange =
    ReputationChange::new(-(1 << 12), "invalid statement from sync peer");

/// Protocol name for statement set reconciliation.
pub fn protocol_name(genesis_hash: H256, fork_id: Option<&str>) -> ProtocolName {
    let prefix = if let Some(fork_id) = fork_id {
        format!("/{}/{fork_id}", hex::encode(genesis_hash.as_bytes()))
    } else {
        format!("/{}", hex::encode(genesis_hash.as_bytes()))
    };
    ProtocolName::from(format!("{prefix}/statements-sync/1"))
}

/// Builds the `sc-network` request-response protocol config and inbound receiver.
pub fn protocol_config<B, NB>(
    genesis_hash: H256,
    fork_id: Option<&str>,
) -> (
    ProtocolName,
    NB::RequestResponseProtocolConfig,
    async_channel::Receiver<IncomingRequest>,
)
where
    B: BlockT,
    NB: NetworkBackend<B, B::Hash>,
{
    let name = protocol_name(genesis_hash, fork_id);
    let (tx, rx) = async_channel::bounded(64);
    let cfg = NB::request_response_config(
        name.clone(),
        Vec::new(),
        MAX_FRAME_BYTES.saturating_add(4096),
        (MAX_FETCH_BYTES as u64).saturating_add(4096),
        REQUEST_TIMEOUT,
        Some(tx),
    );
    (name, cfg, rx)
}

/// Runs the inbound responder and outbound catch-up + recent + rolling self-healing sync.
pub async fn run_sync<B: BlockT>(
    store: Arc<Store>,
    protocol: ProtocolName,
    network: Arc<dyn NetworkService>,
    sync_service: Arc<SyncingService<B>>,
    mut inbound: async_channel::Receiver<IncomingRequest>,
) {
    let active_peers: Arc<Mutex<HashSet<PeerId>>> = Arc::new(Mutex::new(HashSet::new()));
    let inbound_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_INBOUND));
    let responder_cache = Arc::new(ResponderCache::default());

    let store_in = store.clone();
    let sync_in = sync_service.clone();
    let active_in = active_peers.clone();
    let sem_in = inbound_sem.clone();
    let cache_in = responder_cache.clone();
    let inbound_task = async move {
        while let Some(req) = inbound.next().await {
            if sync_in.is_major_syncing() {
                drop(req.pending_response);
                continue;
            }
            let peer = req.peer;
            let Ok(permit) = sem_in.clone().try_acquire_owned() else {
                drop(req.pending_response);
                continue;
            };
            {
                let mut guard = active_in.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.insert(peer) {
                    drop(permit);
                    drop(req.pending_response);
                    continue;
                }
            }
            let store_job = store_in.clone();
            let cache_job = cache_in.clone();
            let active_job = active_in.clone();
            tokio::spawn(async move {
                let payload = req.payload;
                let result = tokio::task::spawn_blocking(move || {
                    handle_request_cached(&store_job, Some(&cache_job), &payload)
                })
                .await
                .unwrap_or_else(|e| Err(format!("sync worker panicked: {e}")));
                {
                    let mut guard = active_job.lock().unwrap_or_else(|e| e.into_inner());
                    guard.remove(&peer);
                }
                drop(permit);
                let outgoing = match result {
                    Ok(data) => OutgoingResponse {
                        result: Ok(data),
                        reputation_changes: Vec::new(),
                        sent_feedback: None,
                    },
                    Err(err) => {
                        log::debug!(target: "statement-sync", "Bad sync request from {peer}: {err}");
                        OutgoingResponse {
                            result: Err(()),
                            reputation_changes: vec![ReputationChange::new(
                                -(1 << 10),
                                "invalid statement sync request",
                            )],
                            sent_feedback: None,
                        }
                    }
                };
                let _ = req.pending_response.send(outgoing);
            });
        }
    };

    let outbound_task = async move {
        let mut caught_up_once = false;
        let mut catchup_cursor: Option<u64> = None;
        let mut peer_cursor: usize = 0;
        let mut rolling_slice_idx: u64 = 0;

        loop {
            let delay = if caught_up_once {
                SYNC_INTERVAL
            } else {
                CATCHUP_RETRY_INTERVAL
            };
            tokio::time::sleep(delay).await;
            if sync_service.is_major_syncing() {
                continue;
            }
            let peers: Vec<PeerId> = match sync_service.peers_info().await {
                Ok(list) => list.into_iter().map(|(p, _)| p).collect(),
                Err(_) => continue,
            };
            if peers.is_empty() {
                continue;
            }

            let cfg = store.config();
            let now = now_ms();
            let window_start = now
                .saturating_sub(cfg.retention_ms)
                .max(store.disk_horizon_ms());
            let window_end = now.saturating_add(cfg.clock_skew_ms);

            if !caught_up_once {
                // Full catch-up in 6-hour slices, resuming from the last incomplete slice across
                // rotating peers so a busy or failing peer never resets completed progress.
                let mut cursor = catchup_cursor.unwrap_or(window_start).max(window_start);
                let mut completed = true;
                while cursor <= window_end {
                    let slice_end = cursor.saturating_add(SYNC_SLICE_MS).min(window_end);
                    if reconcile_range_rotating(
                        &store,
                        &*network,
                        &protocol,
                        &peers,
                        &mut peer_cursor,
                        cursor,
                        slice_end,
                    )
                    .await
                    {
                        if slice_end == u64::MAX {
                            break;
                        }
                        cursor = slice_end.saturating_add(1);
                        catchup_cursor = Some(cursor);
                    } else {
                        catchup_cursor = Some(cursor);
                        completed = false;
                        break;
                    }
                }
                if completed {
                    store.set_caught_up(true);
                    caught_up_once = true;
                }
            } else {
                // 1. Recent 1-hour pass + 2. One rolling 6-hour slice across the active window.
                let active_span = window_end.saturating_sub(window_start);
                let total_slices = active_span.div_ceil(SYNC_SLICE_MS).max(1);
                let slice_idx = rolling_slice_idx.checked_rem(total_slices).unwrap_or(0);
                let roll_lo = window_start.saturating_add(slice_idx.saturating_mul(SYNC_SLICE_MS));
                let roll_hi = roll_lo.saturating_add(SYNC_SLICE_MS).min(window_end);
                let recent_lo = now.saturating_sub(RECENT_SYNC_SPAN_MS).max(window_start);

                let _ = reconcile_range_rotating(
                    &store,
                    &*network,
                    &protocol,
                    &peers,
                    &mut peer_cursor,
                    recent_lo,
                    window_end,
                )
                .await;
                let _ = reconcile_range_rotating(
                    &store,
                    &*network,
                    &protocol,
                    &peers,
                    &mut peer_cursor,
                    roll_lo,
                    roll_hi,
                )
                .await;
                // Always advance the rolling slice index so one congested slice cannot stall sync.
                rolling_slice_idx = rolling_slice_idx.wrapping_add(1);
            }
        }
    };

    futures::future::join(inbound_task, outbound_task).await;
}

async fn reconcile_range_rotating(
    store: &Arc<Store>,
    network: &dyn NetworkService,
    protocol: &ProtocolName,
    peers: &[PeerId],
    peer_cursor: &mut usize,
    min_time_ms: u64,
    max_time_ms: u64,
) -> bool {
    let n = peers.len();
    if n == 0 {
        return false;
    }
    for step in 0..n {
        let Some(idx) = peer_cursor.wrapping_add(step).checked_rem(n) else {
            continue;
        };
        let Some(&peer) = peers.get(idx) else {
            continue;
        };
        if reconcile_range(store, network, protocol, peer, min_time_ms, max_time_ms)
            .await
            .is_ok()
        {
            *peer_cursor = idx.wrapping_add(1);
            return true;
        }
    }
    false
}

async fn reconcile_range(
    store: &Arc<Store>,
    network: &dyn NetworkService,
    protocol: &ProtocolName,
    peer: PeerId,
    min_time_ms: u64,
    max_time_ms: u64,
) -> Result<(), String> {
    let mut stack = vec![(min_time_ms, max_time_ms)];
    while let Some((lo, hi)) = stack.pop() {
        match reconcile_slice(store, network, protocol, peer, lo, hi).await {
            Ok(()) => {}
            Err(SliceError::Split) if hi.saturating_sub(lo) >= MIN_SPLIT_SPAN_MS => {
                let mid = lo.saturating_add(hi.saturating_sub(lo) / 2);
                // Reconcile the newer half first so recent messages heal ahead of older ones.
                stack.push((lo, mid));
                stack.push((mid.saturating_add(1), hi));
            }
            Err(SliceError::Split) => return Err("reconciliation stalled at 1 ms span".into()),
            Err(SliceError::Fatal(e)) => return Err(e),
        }
    }
    Ok(())
}

enum SliceError {
    Split,
    Fatal(String),
}

async fn reconcile_slice(
    store: &Arc<Store>,
    network: &dyn NetworkService,
    protocol: &ProtocolName,
    peer: PeerId,
    min_time_ms: u64,
    max_time_ms: u64,
) -> Result<(), SliceError> {
    let store_start = store.clone();
    let (mut session, mut msg) = tokio::task::spawn_blocking(move || {
        RangeSession::start(&store_start, min_time_ms, max_time_ms)
    })
    .await
    .map_err(|e| SliceError::Fatal(format!("range start join error: {e}")))?
    .map_err(SliceError::Fatal)?;

    loop {
        let req = SyncRequest::Reconcile {
            min_time_ms,
            max_time_ms,
            msg,
        }
        .encode();
        let (raw_resp, _) = network
            .request(
                peer,
                protocol.clone(),
                req,
                None,
                IfDisconnected::ImmediateError,
            )
            .await
            .map_err(|e| SliceError::Fatal(format!("reconcile request failed: {e}")))?;
        let SyncResponse::Reconcile { msg: reply } =
            SyncResponse::decode_all(&mut raw_resp.as_slice())
                .map_err(|e| SliceError::Fatal(format!("decode reconcile response: {e}")))?
        else {
            return Err(SliceError::Fatal("unexpected response variant".into()));
        };
        let (next_opt, round_need) = match session.step(&reply) {
            Ok(pair) => pair,
            Err(SyncStepError::Stagnant | SyncStepError::RoundCap) => {
                return Err(SliceError::Split);
            }
            Err(SyncStepError::Protocol(e)) => return Err(SliceError::Fatal(e)),
        };

        // Fetch and admit learned IDs incrementally per round so memory stays bounded and
        // progress is preserved even on dense timestamp slices.
        if !round_need.is_empty() {
            fetch_and_admit(store, network, protocol, peer, round_need).await?;
        }

        match next_opt {
            Some(next) => msg = next,
            None => break,
        }
    }
    Ok(())
}

async fn fetch_and_admit(
    store: &Arc<Store>,
    network: &dyn NetworkService,
    protocol: &ProtocolName,
    peer: PeerId,
    need_ids: Vec<Hash>,
) -> Result<(), SliceError> {
    let now = now_ms();
    // Fetch newest IDs first (Negentropy yields ascending timestamp order) so an author near
    // their token-bucket limit always converges on their newest retained statements first.
    let mut missing: Vec<Hash> = need_ids
        .into_iter()
        .filter(|h| !store.should_skip_sync_hash(h, now))
        .collect();
    missing.reverse();

    let mut offset = 0usize;
    while offset < missing.len() {
        let end = offset.saturating_add(MAX_FETCH_HASHES).min(missing.len());
        let Some(batch) = missing.get(offset..end) else {
            break;
        };
        let req = SyncRequest::Fetch {
            hashes: batch.to_vec(),
        }
        .encode();
        let (raw_resp, _) = network
            .request(
                peer,
                protocol.clone(),
                req,
                None,
                IfDisconnected::ImmediateError,
            )
            .await
            .map_err(|e| SliceError::Fatal(format!("fetch request failed: {e}")))?;
        let SyncResponse::Fetch { items } = SyncResponse::decode_all(&mut raw_resp.as_slice())
            .map_err(|e| SliceError::Fatal(format!("decode fetch response: {e}")))?
        else {
            return Err(SliceError::Fatal(
                "unexpected fetch response variant".into(),
            ));
        };
        if items.is_empty() || items.len() > batch.len() {
            return Err(SliceError::Fatal(
                "fetch response empty or exceeded requested batch".into(),
            ));
        }
        let returned = items.len();
        let batch_owned: Vec<Hash> = batch.iter().take(returned).copied().collect();
        let store_job = store.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            for (expected_hash, opt_item) in batch_owned.into_iter().zip(items.into_iter()) {
                let Some(raw) = opt_item else {
                    continue;
                };
                if Statement::hash_encoded(&raw) != expected_hash {
                    return Err("peer returned statement with mismatched hash");
                }
                match store_job.submit_bytes(raw, StatementSource::Sync) {
                    SubmitResult::Malformed => {
                        return Err("peer sent malformed statement");
                    }
                    SubmitResult::Refused(reason) => {
                        store_job.record_refused_sync_hash(expected_hash, reason, now_ms());
                    }
                    SubmitResult::New | SubmitResult::Known | SubmitResult::InternalError => {}
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| SliceError::Fatal(format!("sync admit join error: {e}")))?;

        if let Err(reason) = outcome {
            network.report_peer(peer, INVALID_SYNC_STATEMENT_REP);
            return Err(SliceError::Fatal(reason.into()));
        }
        offset = offset.saturating_add(returned);
    }
    Ok(())
}
