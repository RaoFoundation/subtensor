//! Live statement gossip over `/<genesis>/statement/1`.

use codec::{DecodeAll, Encode};
use futures::{FutureExt, StreamExt, stream::FuturesUnordered};
use sc_network::{
    NetworkBackend, NetworkPeers, NotificationMetrics, NotificationService, PeerId, ProtocolName,
    ReputationChange,
    config::{NonReservedPeerMode, SetConfig},
    multiaddr::{Multiaddr, Protocol},
    peer_store::PeerStoreProvider,
    service::traits::{NotificationEvent, ValidationResult},
};
use sc_network_sync::{SyncEventStream, SyncingService};
use sp_consensus::SyncOracle;
use sp_core::H256;
use sp_runtime::traits::Block as BlockT;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtensor_statement::{Hash, RefusalReason, Statement, StatementSource, SubmitResult};
use subtensor_statement_store::Store;
use tokio::sync::mpsc;

const LOG_TARGET: &str = "statement-gossip";
const MAX_NOTIFICATION_SIZE: u64 = 1024 * 1024;
const MAX_KNOWN_PER_PEER: usize = 8_192;
const MAX_PENDING_BYTES: usize = 32 * 1024 * 1024;
const MAX_PENDING_STATEMENTS: usize = 2_048;
const MAX_STATEMENTS_PER_CHUNK: usize = 256;
const MAX_CHUNK_BYTES: usize = 128 * 1024;
const MAX_PEER_OUTBOUND_CHUNKS: usize = 8;
const PEER_SEND_TIMEOUT: Duration = Duration::from_secs(2);
const RATE_PER_SEC: f64 = 256.0;
const RATE_BURST: f64 = 1024.0;

const REP_RECEIVED: ReputationChange = ReputationChange::new(-100, "Statement received");
const REP_REFUND: ReputationChange = ReputationChange::new(100, "Valid statement refund");
const REP_BAD: ReputationChange = ReputationChange::new(-(1 << 11), "Malformed statement");
const REP_FLOOD: ReputationChange = ReputationChange::new(-(1 << 11), "Statement flooding");

struct KnownRing {
    set: HashSet<Hash>,
    order: VecDeque<Hash>,
}

impl KnownRing {
    fn new() -> Self {
        Self {
            set: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    fn contains(&self, h: &Hash) -> bool {
        self.set.contains(h)
    }

    fn insert(&mut self, h: Hash) {
        if self.set.insert(h) {
            self.order.push_back(h);
            if self.order.len() > MAX_KNOWN_PER_PEER
                && let Some(old) = self.order.pop_front()
            {
                self.set.remove(&old);
            }
        }
    }
}

struct PeerState {
    known: KnownRing,
    tokens: f64,
    last_refill: Instant,
    outbound_tx: Option<mpsc::Sender<Vec<u8>>>,
}

impl PeerState {
    fn new(outbound_tx: Option<mpsc::Sender<Vec<u8>>>) -> Self {
        Self {
            known: KnownRing::new(),
            tokens: RATE_BURST,
            last_refill: Instant::now(),
            outbound_tx,
        }
    }

    fn take(&mut self, count: usize) -> bool {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        self.tokens = (self.tokens + dt * RATE_PER_SEC).min(RATE_BURST);
        self.last_refill = now;
        let cost = count as f64;
        if self.tokens < cost {
            return false;
        }
        self.tokens -= cost;
        true
    }
}

/// Notification protocol handle created during network setup.
pub struct GossipPrototype {
    protocol_name: ProtocolName,
    notification_service: Box<dyn NotificationService>,
}

impl GossipPrototype {
    pub fn new<B, NB>(
        genesis_hash: H256,
        fork_id: Option<&str>,
        metrics: NotificationMetrics,
        peer_store_handle: Arc<dyn PeerStoreProvider>,
    ) -> (Self, NB::NotificationProtocolConfig)
    where
        B: BlockT,
        NB: NetworkBackend<B, B::Hash>,
    {
        let prefix = match fork_id {
            Some(fid) => format!("/{}/{fid}", hex::encode(genesis_hash.as_bytes())),
            None => format!("/{}", hex::encode(genesis_hash.as_bytes())),
        };
        let protocol_name = ProtocolName::from(format!("{prefix}/statement/1"));
        let (cfg, notification_service) = NB::notification_config(
            protocol_name.clone(),
            Vec::new(),
            MAX_NOTIFICATION_SIZE,
            None,
            SetConfig {
                in_peers: 0,
                out_peers: 0,
                reserved_nodes: Vec::new(),
                non_reserved_mode: NonReservedPeerMode::Deny,
            },
            metrics,
            peer_store_handle,
        );
        (
            Self {
                protocol_name,
                notification_service,
            },
            cfg,
        )
    }

    /// Runs the statement gossip event loop until the network or sync stream ends.
    pub async fn run<B: BlockT>(
        mut self,
        network: Arc<dyn sc_network::service::traits::NetworkService>,
        sync_service: Arc<SyncingService<B>>,
        store: Arc<Store>,
        mut gossip_rx: mpsc::Receiver<(Hash, Vec<u8>)>,
        active_peers: Arc<Mutex<HashSet<PeerId>>>,
    ) {
        let mut sync_events = sync_service.event_stream("statement-gossip").fuse();
        let mut peers: HashMap<PeerId, PeerState> = HashMap::new();
        let mut pending: FuturesUnordered<
            Pin<Box<dyn std::future::Future<Output = (Hash, usize, SubmitResult)> + Send>>,
        > = FuturesUnordered::new();
        let mut pending_peers: HashMap<Hash, HashSet<PeerId>> = HashMap::new();
        let mut pending_bytes: usize = 0;

        loop {
            futures::select_biased! {
                first = gossip_rx.recv().fuse() => {
                    let Some(first) = first else { return; };
                    let mut batch = vec![first];
                    while batch.len() < MAX_STATEMENTS_PER_CHUNK {
                        match gossip_rx.try_recv() {
                            Ok(item) => batch.push(item),
                            Err(_) => break,
                        }
                    }
                    propagate_batch(
                        &*network,
                        &self.protocol_name,
                        &mut peers,
                        &pending_peers,
                        &batch,
                    );
                }
                (hash, len, result) = pending.select_next_some() => {
                    pending_bytes = pending_bytes.saturating_sub(len);
                    if let Some(from_peers) = pending_peers.remove(&hash) {
                        let rep = match result {
                            SubmitResult::Malformed => Some(REP_BAD),
                            SubmitResult::Refused(RefusalReason::Unauthorized) => None,
                            SubmitResult::New
                            | SubmitResult::Known
                            | SubmitResult::Refused(_)
                            | SubmitResult::InternalError => Some(REP_REFUND),
                        };
                        let remember = !matches!(result, SubmitResult::Malformed);
                        for p in from_peers {
                            if remember && let Some(st) = peers.get_mut(&p) {
                                st.known.insert(hash);
                            }
                            if let Some(change) = rep {
                                network.report_peer(p, change);
                            }
                        }
                    }
                }
                sync_ev = sync_events.next() => {
                    let Some(ev) = sync_ev else { return; };
                    match ev {
                        sc_network_sync::SyncEvent::PeerConnected(peer) => {
                            let addr: Multiaddr =
                                std::iter::once(Protocol::P2p(peer.into())).collect();
                            let _ = network.add_peers_to_reserved_set(
                                self.protocol_name.clone(),
                                HashSet::from([addr]),
                            );
                        }
                        sc_network_sync::SyncEvent::PeerDisconnected(peer) => {
                            let _ = network.remove_peers_from_reserved_set(
                                self.protocol_name.clone(),
                                vec![peer],
                            );
                        }
                    }
                }
                notif = self.notification_service.next_event().fuse() => {
                    let Some(event) = notif else { return; };
                    match event {
                        NotificationEvent::ValidateInboundSubstream { result_tx, .. } => {
                            let _ = result_tx.send(ValidationResult::Accept);
                        }
                        NotificationEvent::NotificationStreamOpened { peer, .. } => {
                            let outbound_tx =
                                self.notification_service.message_sink(&peer).map(|sink| {
                                    let (tx, mut rx) =
                                        mpsc::channel::<Vec<u8>>(MAX_PEER_OUTBOUND_CHUNKS);
                                    let net = network.clone();
                                    let proto = self.protocol_name.clone();
                                    tokio::spawn(async move {
                                        while let Some(payload) = rx.recv().await {
                                            match tokio::time::timeout(
                                                PEER_SEND_TIMEOUT,
                                                sink.send_async_notification(payload),
                                            )
                                            .await
                                            {
                                                Ok(Ok(())) => {}
                                                _ => {
                                                    net.disconnect_peer(peer, proto);
                                                    break;
                                                }
                                            }
                                        }
                                    });
                                    tx
                                });
                            peers.insert(peer, PeerState::new(outbound_tx));
                            active_peers
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(peer);
                        }
                        NotificationEvent::NotificationStreamClosed { peer } => {
                            peers.remove(&peer);
                            active_peers
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&peer);
                        }
                        NotificationEvent::NotificationReceived { peer, notification } => {
                            if sync_service.is_major_syncing() {
                                continue;
                            }
                            let Some(state) = peers.get_mut(&peer) else {
                                continue;
                            };
                            if !state.take(1) {
                                log::debug!(target: LOG_TARGET, "Rate-limiting flooding peer {peer}");
                                network.report_peer(peer, REP_FLOOD);
                                continue;
                            }
                            let Ok(raw_list) = Vec::<Vec<u8>>::decode_all(&mut notification.as_ref()) else {
                                network.report_peer(peer, REP_BAD);
                                continue;
                            };
                            if raw_list.len() > MAX_STATEMENTS_PER_CHUNK {
                                network.report_peer(peer, REP_BAD);
                                continue;
                            }
                            if raw_list.len() > 1 && !state.take(raw_list.len().saturating_sub(1)) {
                                log::debug!(target: LOG_TARGET, "Rate-limiting flooding peer {peer}");
                                network.report_peer(peer, REP_FLOOD);
                                continue;
                            }
                            for raw in raw_list {
                                let hash = Statement::hash_encoded(&raw);
                                if store.has_statement_id(&hash) {
                                    state.known.insert(hash);
                                    continue;
                                }
                                network.report_peer(peer, REP_RECEIVED);
                                if let Some(set) = pending_peers.get_mut(&hash) {
                                    set.insert(peer);
                                    continue;
                                }
                                if pending.len() >= MAX_PENDING_STATEMENTS
                                    || pending_bytes.saturating_add(raw.len()) > MAX_PENDING_BYTES
                                {
                                    network.report_peer(peer, REP_REFUND);
                                    continue;
                                }
                                let len = raw.len();
                                pending_bytes = pending_bytes.saturating_add(len);
                                pending_peers.insert(hash, HashSet::from([peer]));
                                let st = store.clone();
                                pending.push(Box::pin(async move {
                                    let res = st
                                        .submit_bytes_async(raw, StatementSource::Network)
                                        .await;
                                    (hash, len, res)
                                }));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn propagate_batch(
    network: &dyn NetworkPeers,
    protocol: &ProtocolName,
    peers: &mut HashMap<PeerId, PeerState>,
    pending_peers: &HashMap<Hash, HashSet<PeerId>>,
    batch: &[(Hash, Vec<u8>)],
) {
    for (&peer, state) in peers.iter_mut() {
        let Some(outbound_tx) = state.outbound_tx.as_ref() else {
            continue;
        };
        let to_send: Vec<(Hash, &Vec<u8>)> = batch
            .iter()
            .filter(|(h, _)| {
                !state.known.contains(h)
                    && !pending_peers.get(h).is_some_and(|ps| ps.contains(&peer))
            })
            .map(|(h, raw)| (*h, raw))
            .collect();
        if to_send.is_empty() {
            continue;
        }
        let mut offset = 0usize;
        while offset < to_send.len() {
            let mut end = offset;
            let mut acc = 0usize;
            while end < to_send.len() && end.saturating_sub(offset) < MAX_STATEMENTS_PER_CHUNK {
                let Some((_, raw)) = to_send.get(end) else {
                    break;
                };
                let sz = raw.len().saturating_add(4);
                if end > offset && acc.saturating_add(sz) > MAX_CHUNK_BYTES {
                    break;
                }
                acc = acc.saturating_add(sz);
                end = end.saturating_add(1);
            }
            let Some(slice) = to_send.get(offset..end) else {
                break;
            };
            let payload: Vec<&Vec<u8>> = slice.iter().map(|(_, r)| *r).collect();
            if outbound_tx.try_send(payload.encode()).is_err() {
                network.disconnect_peer(peer, protocol.clone());
                break;
            }
            for (h, _) in slice {
                state.known.insert(*h);
            }
            offset = end;
        }
    }
}
