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
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtensor_statement::{Hash, Statement, StatementSource, SubmitResult};
use subtensor_statement_store::{
    Store, now_ms,
    sync::{
        BuildStorageError, MAX_FETCH_BYTES, MAX_FETCH_HASHES, MAX_FRAME_BYTES, MAX_RANGE_SPLITS,
        RangeSession, SYNC_SLICE_MS, SyncBound, SyncRequest, SyncResponse, SyncStepError,
        full_time_range, handle_request, split_sync_range,
    },
};

const LOG_TARGET: &str = "statement-sync";
const SYNC_INTERVAL: Duration = Duration::from_secs(60);
const CATCHUP_RETRY_INTERVAL: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RANGE_DURATION: Duration = Duration::from_secs(30);
const RECENT_SYNC_SPAN_MS: u64 = 3600 * 1000;
const MAX_CONCURRENT_INBOUND: usize = 4;
const INBOUND_PEER_WINDOW: Duration = Duration::from_secs(60);
const INBOUND_MAX_REQS_PER_WINDOW: usize = 256;
const INBOUND_MAX_BYTES_PER_WINDOW: usize = 64 * 1024 * 1024;

const INVALID_SYNC_STATEMENT_REP: ReputationChange =
    ReputationChange::new(-(1 << 12), "invalid statement from sync peer");
const STALLED_SYNC_PEER_REP: ReputationChange =
    ReputationChange::new(-(1 << 10), "stalled statement sync peer");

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
    let prefix = match fork_id {
        Some(fid) => format!("/{}/{fid}", hex::encode(genesis_hash.as_bytes())),
        None => format!("/{}", hex::encode(genesis_hash.as_bytes())),
    };
    let name = ProtocolName::from(format!("{prefix}/statements-sync/1"));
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
    inbound: async_channel::Receiver<IncomingRequest>,
    gossip_peers: Arc<Mutex<HashSet<PeerId>>>,
) {
    let active_peers: Arc<Mutex<HashSet<PeerId>>> = Arc::new(Mutex::new(HashSet::new()));
    let peer_usage: Arc<Mutex<HashMap<PeerId, (Instant, usize, usize)>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let store_in = store.clone();
    let sync_in = sync_service.clone();

    let inbound_task = inbound.for_each_concurrent(MAX_CONCURRENT_INBOUND, move |req| {
        let store_job = store_in.clone();
        let sync_job = sync_in.clone();
        let active_job = active_peers.clone();
        let usage_job = peer_usage.clone();
        async move {
            if sync_job.is_major_syncing() {
                drop(req.pending_response);
                return;
            }
            let peer = req.peer;
            {
                let mut usage = usage_job.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                if usage.len() > 2_048 {
                    usage.retain(|_, (since, _, _)| {
                        now.saturating_duration_since(*since) < INBOUND_PEER_WINDOW
                    });
                }
                let entry = usage.entry(peer).or_insert((now, 0, 0));
                if now.saturating_duration_since(entry.0) >= INBOUND_PEER_WINDOW {
                    *entry = (now, 0, 0);
                }
                if entry.1 >= INBOUND_MAX_REQS_PER_WINDOW || entry.2 >= INBOUND_MAX_BYTES_PER_WINDOW
                {
                    drop(req.pending_response);
                    return;
                }
                entry.1 = entry.1.saturating_add(1);
            }
            {
                let mut guard = active_job.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.insert(peer) {
                    drop(req.pending_response);
                    return;
                }
            }
            let payload = req.payload;
            let result = tokio::task::spawn_blocking(move || handle_request(&store_job, &payload))
                .await
                .unwrap_or_else(|e| Err(format!("sync worker panicked: {e}")));
            active_job
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&peer);

            let outgoing = match result {
                Ok(data) => {
                    let mut usage = usage_job.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = usage.get_mut(&peer) {
                        entry.2 = entry.2.saturating_add(data.len());
                    }
                    OutgoingResponse {
                        result: Ok(data),
                        reputation_changes: Vec::new(),
                        sent_feedback: None,
                    }
                }
                Err(err) => {
                    log::debug!(target: "statement-sync", "Bad sync request from {peer}: {err}");
                    OutgoingResponse {
                        result: Err(()),
                        reputation_changes: vec![STALLED_SYNC_PEER_REP],
                        sent_feedback: None,
                    }
                }
            };
            let _ = req.pending_response.send(outgoing);
        }
    });

    let outbound_task = async move {
        let mut caught_up_once = false;
        let mut catchup_cursor: Option<u64> = None;
        let mut peer_cursor: usize = 0;
        let mut rolling_slice_idx: u64 = 0;

        loop {
            tokio::time::sleep(if caught_up_once {
                SYNC_INTERVAL
            } else {
                CATCHUP_RETRY_INTERVAL
            })
            .await;
            if sync_service.is_major_syncing() {
                continue;
            }
            let mut peers: Vec<PeerId> = gossip_peers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .copied()
                .collect();
            if peers.is_empty() {
                continue;
            }
            peers.sort();

            let cfg = store.config();
            let now = now_ms();
            let window_start = now.saturating_sub(cfg.active_window_ms);
            let window_end = now.saturating_add(cfg.clock_skew_ms);

            if !caught_up_once {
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
                        &mut cursor,
                        slice_end,
                    )
                    .await
                    {
                        cursor = slice_end.saturating_add(1);
                        catchup_cursor = Some(cursor);
                        if slice_end == window_end {
                            break;
                        }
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
                let total_slices = window_end
                    .saturating_sub(window_start)
                    .div_ceil(SYNC_SLICE_MS)
                    .max(1);
                let slice_idx = rolling_slice_idx.checked_rem(total_slices).unwrap_or(0);
                let mut roll_lo =
                    window_start.saturating_add(slice_idx.saturating_mul(SYNC_SLICE_MS));
                let roll_hi = roll_lo.saturating_add(SYNC_SLICE_MS).min(window_end);
                let mut recent_lo = now.saturating_sub(RECENT_SYNC_SPAN_MS).max(window_start);

                let _ = reconcile_range_rotating(
                    &store,
                    &*network,
                    &protocol,
                    &peers,
                    &mut peer_cursor,
                    &mut recent_lo,
                    window_end,
                )
                .await;
                let _ = reconcile_range_rotating(
                    &store,
                    &*network,
                    &protocol,
                    &peers,
                    &mut peer_cursor,
                    &mut roll_lo,
                    roll_hi,
                )
                .await;
                rolling_slice_idx = rolling_slice_idx.wrapping_add(1);
            }
        }
    };

    futures::future::join(inbound_task, outbound_task).await;
}

async fn send_request(
    network: &dyn NetworkService,
    protocol: &ProtocolName,
    peer: PeerId,
    req: &SyncRequest,
) -> Result<SyncResponse, String> {
    let (raw_resp, _) = network
        .request(
            peer,
            protocol.clone(),
            req.encode(),
            None,
            IfDisconnected::ImmediateError,
        )
        .await
        .map_err(|e| format!("sync request failed: {e}"))?;
    SyncResponse::decode_all(&mut raw_resp.as_slice())
        .map_err(|e| format!("decode sync response: {e}"))
}

async fn reconcile_range_rotating(
    store: &Arc<Store>,
    network: &dyn NetworkService,
    protocol: &ProtocolName,
    peers: &[PeerId],
    peer_cursor: &mut usize,
    min_time_ms: &mut u64,
    max_time_ms: u64,
) -> bool {
    let n = peers.len();
    for step in 0..n {
        let Some(idx) = peer_cursor.wrapping_add(step).checked_rem(n) else {
            continue;
        };
        let Some(&peer) = peers.get(idx) else {
            continue;
        };
        match reconcile_range(store, network, protocol, peer, min_time_ms, max_time_ms).await {
            Ok(()) => {
                *peer_cursor = peer_cursor.wrapping_add(step).wrapping_add(1);
                return true;
            }
            Err(RangeError::Stalled) => {
                log::debug!(target: LOG_TARGET, "statement sync stalled with peer {peer:?}");
                network.report_peer(peer, STALLED_SYNC_PEER_REP);
            }
            Err(RangeError::Failed(reason)) => {
                log::debug!(target: LOG_TARGET, "statement sync failed with peer {peer:?}: {reason}");
            }
        }
    }
    false
}

enum RangeError {
    Stalled,
    Failed(String),
}

enum SliceError {
    Split,
    Stalled,
    Fatal(String),
}

/// Reconciles `[min_time_ms, max_time_ms]` in ascending order, moving `min_time_ms` past what is done
/// so that another attempt continues there.
async fn reconcile_range(
    store: &Arc<Store>,
    network: &dyn NetworkService,
    protocol: &ProtocolName,
    peer: PeerId,
    min_time_ms: &mut u64,
    max_time_ms: u64,
) -> Result<(), RangeError> {
    let deadline = Instant::now()
        .checked_add(MAX_RANGE_DURATION)
        .unwrap_or_else(Instant::now);
    let mut stack = vec![full_time_range(*min_time_ms, max_time_ms)];
    let mut splits = 0usize;
    while let Some((lo, hi)) = stack.pop() {
        *min_time_ms = lo.0;
        if Instant::now() >= deadline {
            return Err(RangeError::Stalled);
        }
        match reconcile_slice(store, network, protocol, peer, lo, hi, deadline).await {
            Ok(()) => {}
            Err(SliceError::Split) if splits < MAX_RANGE_SPLITS => {
                let Some((left, right)) = split_sync_range(lo, hi) else {
                    return Err(RangeError::Stalled);
                };
                splits = splits.saturating_add(1);
                stack.push(right);
                stack.push(left);
            }
            Err(SliceError::Split | SliceError::Stalled) => return Err(RangeError::Stalled),
            Err(SliceError::Fatal(e)) => return Err(RangeError::Failed(e)),
        }
    }
    Ok(())
}

async fn reconcile_slice(
    store: &Arc<Store>,
    network: &dyn NetworkService,
    protocol: &ProtocolName,
    peer: PeerId,
    min: SyncBound,
    max: SyncBound,
    deadline: Instant,
) -> Result<(), SliceError> {
    let store_start = store.clone();
    let (mut session, mut msg) =
        tokio::task::spawn_blocking(move || RangeSession::start(&store_start, min, max))
            .await
            .map_err(|e| SliceError::Fatal(format!("range start join error: {e}")))?
            .map_err(|e| match e {
                BuildStorageError::RangeTooLarge => SliceError::Split,
                BuildStorageError::Other(msg) => SliceError::Fatal(msg),
            })?;

    loop {
        if Instant::now() >= deadline {
            return Err(SliceError::Stalled);
        }
        let reply = match send_request(
            network,
            protocol,
            peer,
            &SyncRequest::Reconcile { min, max, msg },
        )
        .await
        .map_err(SliceError::Fatal)?
        {
            SyncResponse::Reconcile { msg: reply } => reply,
            SyncResponse::RangeTooLarge => return Err(SliceError::Split),
            SyncResponse::Fetch { .. } => {
                return Err(SliceError::Fatal("unexpected response variant".into()));
            }
        };
        let (next_opt, round_need) = match session.step(&reply) {
            Ok(pair) => pair,
            Err(SyncStepError::Stalled) => return Err(SliceError::Split),
            Err(SyncStepError::Protocol(e)) => return Err(SliceError::Fatal(e)),
        };

        let admitted = if round_need.is_empty() {
            0
        } else {
            fetch_and_admit(store, network, protocol, peer, round_need, deadline).await?
        };
        if next_opt.is_some() && session.note_admitted(admitted).is_err() {
            return Err(SliceError::Split);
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
    hashes: Vec<Hash>,
    deadline: Instant,
) -> Result<usize, SliceError> {
    let now = now_ms();
    let missing: Vec<Hash> = hashes
        .into_iter()
        .filter(|h| !store.should_skip_sync_hash(h, now))
        .collect();
    let mut admitted_total = 0usize;

    for chunk in missing.chunks(MAX_FETCH_HASHES) {
        let mut remaining: &[Hash] = chunk;
        while !remaining.is_empty() {
            if Instant::now() >= deadline {
                return Err(SliceError::Stalled);
            }
            let SyncResponse::Fetch { items } = send_request(
                network,
                protocol,
                peer,
                &SyncRequest::Fetch {
                    hashes: remaining.to_vec(),
                },
            )
            .await
            .map_err(SliceError::Fatal)?
            else {
                return Err(SliceError::Fatal("unexpected fetch response".into()));
            };
            if items.is_empty() || items.len() > remaining.len() {
                return Err(SliceError::Fatal(
                    "fetch response length out of bounds".into(),
                ));
            }
            let count = items.len();
            let batch_expected: Vec<Hash> = remaining.get(..count).unwrap_or(&[]).to_vec();
            let mut bad_peer = false;
            let mut admitted = 0usize;
            let ts = now_ms();
            for (expected, raw_opt) in batch_expected.into_iter().zip(items) {
                let Some(raw) = raw_opt else {
                    continue;
                };
                if Statement::hash_encoded(&raw) != expected {
                    bad_peer = true;
                    break;
                }
                match store.submit_bytes_async(raw, StatementSource::Sync).await {
                    SubmitResult::New => admitted = admitted.saturating_add(1),
                    SubmitResult::Known => {}
                    SubmitResult::InternalError => {
                        return Err(SliceError::Fatal("local store internal error".into()));
                    }
                    SubmitResult::Malformed => {
                        bad_peer = true;
                        break;
                    }
                    SubmitResult::Refused(reason) => {
                        store.record_refused_sync_hash(expected, reason, ts);
                    }
                }
            }

            if bad_peer {
                network.report_peer(peer, INVALID_SYNC_STATEMENT_REP);
                return Err(SliceError::Fatal("peer sent invalid statement".into()));
            }
            admitted_total = admitted_total.saturating_add(admitted);
            remaining = remaining.get(count..).unwrap_or(&[]);
        }
    }
    Ok(admitted_total)
}
