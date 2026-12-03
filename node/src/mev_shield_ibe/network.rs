use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use codec::{DecodeAll, Encode};
use futures::{FutureExt, StreamExt, channel::mpsc};
use sc_network::{
    PeerId,
    config::{
        NotificationHandshake, NotificationMetrics, PeerStoreProvider, ProtocolName, SetConfig,
    },
    service::traits::{NetworkBackend, NotificationEvent, NotificationService, ValidationResult},
};
use sc_service::SpawnTaskHandle;
use sp_core::blake2_256;
use sp_runtime::traits::Block as BlockT;
use stp_mev_shield_ibe::IbePartialDecryptionKeyShareV1;

use super::dkg_protocol::{DkgAcceptanceVoteV1, DkgDealerCommitmentV1, DkgOutputAttestationV1};
use mev_shield_ibe_runtime_api::DkgTransportKeyRegistration;

const PROTOCOL: &str = "/subtensor/mev-shield-ibe/3";
const MAX_NOTIFICATION_SIZE: u64 = 4 * 1024 * 1024;
const MAX_SEEN_MESSAGE_HASHES: usize = 8192;
const PEER_RATE_WINDOW: Duration = Duration::from_secs(1);
const MAX_MESSAGES_PER_PEER_PER_SEC: u32 = 256;
const MAX_BYTES_PER_PEER_PER_SEC: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Encode, codec::Decode)]
pub enum WireMessage {
    PartialDecryptionKeyShareV1(IbePartialDecryptionKeyShareV1),
    DkgDealerCommitmentV1(DkgDealerCommitmentV1),
    DkgAcceptanceVoteV1(DkgAcceptanceVoteV1),
    DkgOutputAttestationV1(DkgOutputAttestationV1),
    DkgTransportKeyV1(DkgTransportKeyRegistration),
}

#[derive(Clone)]
pub struct WireRouter {
    share_pool_tx: Option<mpsc::UnboundedSender<WireMessage>>,
    dkg_tx: Option<mpsc::UnboundedSender<WireMessage>>,
}

impl WireRouter {
    pub fn new(
        share_pool_tx: mpsc::UnboundedSender<WireMessage>,
        dkg_tx: mpsc::UnboundedSender<WireMessage>,
    ) -> Self {
        Self {
            share_pool_tx: Some(share_pool_tx),
            dkg_tx: Some(dkg_tx),
        }
    }

    /// Relay-only router for non-authority full/sentry nodes so DKG and partial-share
    /// gossip traverses multi-hop topologies instead of black-holing at non-validators.
    pub fn relay_only() -> Self {
        Self {
            share_pool_tx: None,
            dkg_tx: None,
        }
    }

    fn route(&self, msg: WireMessage) {
        match &msg {
            WireMessage::PartialDecryptionKeyShareV1(_) => {
                if let Some(tx) = &self.share_pool_tx {
                    let _ = tx.unbounded_send(msg);
                }
            }
            WireMessage::DkgDealerCommitmentV1(_)
            | WireMessage::DkgAcceptanceVoteV1(_)
            | WireMessage::DkgOutputAttestationV1(_)
            | WireMessage::DkgTransportKeyV1(_) => {
                if let Some(tx) = &self.dkg_tx {
                    let _ = tx.unbounded_send(msg);
                }
            }
        }
    }
}

struct SeenCache {
    order: VecDeque<[u8; 32]>,
    set: BTreeSet<[u8; 32]>,
    cap: usize,
}

impl SeenCache {
    fn new(cap: usize) -> Self {
        Self {
            order: VecDeque::with_capacity(cap),
            set: BTreeSet::new(),
            cap,
        }
    }

    /// Returns `true` if `hash` was newly inserted (not seen before).
    fn insert(&mut self, hash: [u8; 32]) -> bool {
        if !self.set.insert(hash) {
            return false;
        }
        self.order.push_back(hash);
        if self.order.len() > self.cap
            && let Some(oldest) = self.order.pop_front()
        {
            self.set.remove(&oldest);
        }
        true
    }
}

struct PeerRateState {
    window_start: Instant,
    messages: u32,
    bytes: usize,
}

impl PeerRateState {
    fn allow(&mut self, msg_bytes: usize) -> bool {
        let now = Instant::now();
        if now.duration_since(self.window_start) >= PEER_RATE_WINDOW {
            self.window_start = now;
            self.messages = 0;
            self.bytes = 0;
        }
        let next_msgs = self.messages.saturating_add(1);
        let next_bytes = self.bytes.saturating_add(msg_bytes);
        if next_msgs > MAX_MESSAGES_PER_PEER_PER_SEC || next_bytes > MAX_BYTES_PER_PEER_PER_SEC {
            return false;
        }
        self.messages = next_msgs;
        self.bytes = next_bytes;
        true
    }
}

pub fn protocol_config<NB, Block>(
    metrics: NotificationMetrics,
    peer_store_handle: Arc<dyn PeerStoreProvider>,
) -> (NB::NotificationProtocolConfig, Box<dyn NotificationService>)
where
    Block: BlockT,
    NB: NetworkBackend<Block, <Block as BlockT>::Hash>,
{
    let set_config = SetConfig {
        in_peers: 25,
        out_peers: 75,
        ..SetConfig::default()
    };
    NB::notification_config(
        ProtocolName::from(PROTOCOL),
        Vec::new(),
        MAX_NOTIFICATION_SIZE,
        Some(NotificationHandshake::from_bytes(vec![3])),
        set_config,
        metrics,
        peer_store_handle,
    )
}

pub fn spawn_network_task(
    spawn_handle: &SpawnTaskHandle,
    service: Box<dyn NotificationService>,
    router: WireRouter,
    outbound: mpsc::UnboundedReceiver<WireMessage>,
) {
    spawn_network_task_inner(spawn_handle, service, router, Some(outbound));
}

/// Spawn a relay-only MEV Shield IBE network loop for non-authority full/sentry nodes.
///
/// Participating in gossip relay prevents validator mesh partitioning when validators
/// connect through sentry nodes or non-validator full nodes.
pub fn spawn_relay_network_task(
    spawn_handle: &SpawnTaskHandle,
    service: Box<dyn NotificationService>,
) {
    spawn_network_task_inner(spawn_handle, service, WireRouter::relay_only(), None);
}

fn spawn_network_task_inner(
    spawn_handle: &SpawnTaskHandle,
    mut service: Box<dyn NotificationService>,
    router: WireRouter,
    mut outbound: Option<mpsc::UnboundedReceiver<WireMessage>>,
) {
    spawn_handle.spawn(
        "mev-shield-ibe-network",
        None,
        Box::pin(async move {
            let mut peers = BTreeSet::<PeerId>::new();
            let mut peer_rates = BTreeMap::<PeerId, PeerRateState>::new();
            let mut seen = SeenCache::new(MAX_SEEN_MESSAGE_HASHES);
            loop {
                let outbound_next = async {
                    match outbound.as_mut() {
                        Some(rx) => rx.next().await,
                        None => futures::future::pending().await,
                    }
                };
                futures::select! {
                    event = service.next_event().fuse() => {
                        match event {
                            Some(NotificationEvent::ValidateInboundSubstream { result_tx, .. }) => {
                                let _ = result_tx.send(ValidationResult::Accept);
                            }
                            Some(NotificationEvent::NotificationStreamOpened { peer, .. }) => {
                                peers.insert(peer);
                            }
                            Some(NotificationEvent::NotificationStreamClosed { peer }) => {
                                peers.remove(&peer);
                                peer_rates.remove(&peer);
                            }
                            Some(NotificationEvent::NotificationReceived { peer, notification }) => {
                                let rate = peer_rates.entry(peer).or_insert_with(|| PeerRateState {
                                    window_start: Instant::now(),
                                    messages: 0,
                                    bytes: 0,
                                });
                                if !rate.allow(notification.len()) {
                                    continue;
                                }
                                let msg_hash = blake2_256(&notification);
                                if !seen.insert(msg_hash) {
                                    continue;
                                }
                                if let Ok(msg) = WireMessage::decode_all(&mut &notification[..]) {
                                    // Multi-hop gossip relay to connected peers (excluding sender).
                                    for other_peer in peers.iter() {
                                        if *other_peer != peer {
                                            service.send_sync_notification(other_peer, notification.clone());
                                        }
                                    }
                                    router.route(msg);
                                }
                            }
                            None => break,
                        }
                    }
                    msg = outbound_next.fuse() => {
                        let Some(msg) = msg else { break; };
                        let bytes = msg.encode();
                        seen.insert(blake2_256(&bytes));
                        for peer in peers.iter() {
                            service.send_sync_notification(peer, bytes.clone());
                        }
                    }
                }
            }
        }),
    );
}
