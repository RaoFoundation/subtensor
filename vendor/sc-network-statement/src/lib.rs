// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0

// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

//! Live gossip handler for Subtensor statements on top of `sc-network`.

use crate::config::*;

use codec::{Compact, Decode, Encode, MaxEncodedLen};
use futures::{channel::oneshot, prelude::*, stream::FuturesUnordered};
use governor::{
    clock::DefaultClock,
    state::{InMemoryState, NotKeyed},
    Quota, RateLimiter,
};
use prometheus_endpoint::{
    exponential_buckets, register, Counter, Gauge, Histogram, HistogramOpts, PrometheusError,
    Registry, U64,
};
use sc_network::{
    config::{NonReservedPeerMode, SetConfig},
    error, multiaddr,
    peer_store::PeerStoreProvider,
    service::{
        traits::{NotificationEvent, NotificationService, ValidationResult},
        NotificationMetrics,
    },
    types::ProtocolName,
    utils::{interval, LruHashSet},
    NetworkBackend, NetworkEventStream, NetworkPeers,
};
use sc_network_sync::{SyncEvent, SyncEventStream};
use sc_network_types::PeerId;
use sp_runtime::traits::Block as BlockT;
use std::{
    collections::{hash_map::Entry, HashMap, HashSet},
    iter,
    num::{NonZeroU32, NonZeroUsize},
    pin::Pin,
    sync::Arc,
};
use subtensor_statement::{
    Hash, RefusalReason, Statement, StatementSource, StatementStore, SubmitResult,
};
use tokio::{sync::Notify, time::timeout};

pub mod config;

/// A batch of canonical encoded statements on the gossip wire.
pub type EncodedStatements = Vec<Vec<u8>>;

mod rep {
    use sc_network::ReputationChange as Rep;
    pub const ANY_STATEMENT: Rep = Rep::new(-(1 << 4), "Any statement");
    pub const ANY_STATEMENT_REFUND: Rep = Rep::new(1 << 4, "Any statement (refund)");
    pub const GOOD_STATEMENT: Rep = Rep::new(1 << 8, "Good statement");
    pub const INVALID_STATEMENT: Rep = Rep::new(-(1 << 12), "Invalid statement");
    pub const DUPLICATE_STATEMENT: Rep = Rep::new(-(1 << 7), "Duplicate statement");
}

const LOG_TARGET: &str = "statement-gossip";
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_STATEMENTS_PER_CHUNK: usize = DEFAULT_STATEMENTS_PER_SECOND as usize;

struct Metrics {
    propagated_statements: Counter<U64>,
    known_statements_received: Counter<U64>,
    skipped_oversized_statements: Counter<U64>,
    propagated_statements_chunks: Histogram,
    pending_statements: Gauge<U64>,
    ignored_statements: Counter<U64>,
    peers_connected: Gauge<U64>,
    statements_received: Counter<U64>,
    bytes_sent_total: Counter<U64>,
    bytes_received_total: Counter<U64>,
    sent_latency_seconds: Histogram,
    statement_flooding_detected: Counter<U64>,
}

impl Metrics {
    fn register(r: &Registry) -> Result<Self, PrometheusError> {
        Ok(Self {
			propagated_statements: register(
				Counter::new(
					"substrate_sync_propagated_statements",
					"Number of statements propagated to at least one peer",
				)?,
				r,
			)?,
			known_statements_received: register(
				Counter::new(
					"substrate_sync_known_statement_received",
					"Number of statements received via gossiping that were already in the statement store",
				)?,
				r,
			)?,
			skipped_oversized_statements: register(
				Counter::new(
					"substrate_sync_skipped_oversized_statements",
					"Number of oversized statements that were skipped to be gossiped",
				)?,
				r,
			)?,
			propagated_statements_chunks: register(
				Histogram::with_opts(
					HistogramOpts::new(
						"substrate_sync_propagated_statements_chunks",
						"Distribution of chunk sizes when propagating statements",
					)
					.buckets(exponential_buckets(1.0, 2.0, 14)?),
				)?,
				r,
			)?,
			pending_statements: register(
				Gauge::new(
					"substrate_sync_pending_statement_validations",
					"Number of pending statement validations",
				)?,
				r,
			)?,
			ignored_statements: register(
				Counter::new(
					"substrate_sync_ignored_statements",
					"Number of statements ignored due to pending validation limits",
				)?,
				r,
			)?,
			peers_connected: register(
				Gauge::new(
					"substrate_sync_statement_peers_connected",
					"Number of peers connected using the statement protocol",
				)?,
				r,
			)?,
			statements_received: register(
				Counter::new(
					"substrate_sync_statements_received",
					"Total number of statements received from peers",
				)?,
				r,
			)?,
			bytes_sent_total: register(
				Counter::new(
					"substrate_sync_statement_bytes_sent_total",
					"Total bytes sent for statement protocol messages",
				)?,
				r,
			)?,
			bytes_received_total: register(
				Counter::new(
					"substrate_sync_statement_bytes_received_total",
					"Total bytes received for statement protocol messages",
				)?,
				r,
			)?,
			sent_latency_seconds: register(
				Histogram::with_opts(
					HistogramOpts::new(
						"substrate_sync_statement_sent_latency_seconds",
						"Time to send statement messages to peers",
					)
					.buckets(vec![0.000_001, 0.000_01, 0.000_1, 0.001, 0.01, 0.1, 1.0]),
				)?,
				r,
			)?,
			statement_flooding_detected: register(
				Counter::new(
					"substrate_sync_statement_flooding_detected",
					"Number of statement batches dropped for exceeding a peer's rate limit",
				)?,
				r,
			)?,
		})
    }
}

/// Prototype for a [`StatementHandler`].
pub struct StatementHandlerPrototype {
    protocol_name: ProtocolName,
    notification_service: Box<dyn NotificationService>,
}

impl StatementHandlerPrototype {
    /// Create a new instance.
    pub fn new<
        HashBytes: AsRef<[u8]>,
        Block: BlockT,
        Net: NetworkBackend<Block, <Block as BlockT>::Hash>,
    >(
        genesis_hash: HashBytes,
        fork_id: Option<&str>,
        metrics: NotificationMetrics,
        peer_store_handle: Arc<dyn PeerStoreProvider>,
    ) -> (Self, Net::NotificationProtocolConfig) {
        let genesis_hash = genesis_hash.as_ref();
        let protocol_name = if let Some(fork_id) = fork_id {
            format!(
                "/{}/{}/statement/1",
                array_bytes::bytes2hex("", genesis_hash),
                fork_id
            )
        } else {
            format!("/{}/statement/1", array_bytes::bytes2hex("", genesis_hash))
        };
        let (config, notification_service) = Net::notification_config(
            protocol_name.clone().into(),
            Vec::new(),
            MAX_STATEMENT_NOTIFICATION_SIZE,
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
                protocol_name: protocol_name.into(),
                notification_service,
            },
            config,
        )
    }

    /// Turns the prototype into the live gossip handler.
    #[allow(clippy::too_many_arguments)]
    pub fn build<
        N: NetworkPeers + NetworkEventStream,
        S: SyncEventStream + sp_consensus::SyncOracle,
    >(
        self,
        network: N,
        sync: S,
        statement_store: Arc<dyn StatementStore>,
        propagate_notify: Arc<Notify>,
        metrics_registry: Option<&Registry>,
        executor: impl Fn(Pin<Box<dyn Future<Output = ()> + Send>>) + Send,
        mut num_submission_workers: usize,
        statements_per_second: u32,
    ) -> error::Result<StatementHandler<N, S>> {
        let sync_event_stream = sync.event_stream("statement-handler-sync");
        let (queue_sender, queue_receiver) = async_channel::bounded::<(
            Vec<u8>,
            oneshot::Sender<SubmitResult>,
        )>(MAX_PENDING_STATEMENTS);

        if num_submission_workers == 0 {
            num_submission_workers = 1;
        }
        let statements_per_second = NonZeroU32::new(statements_per_second).unwrap_or_else(|| {
            NonZeroU32::new(DEFAULT_STATEMENTS_PER_SECOND)
                .expect("DEFAULT_STATEMENTS_PER_SECOND is nonzero")
        });
        let metrics = if let Some(r) = metrics_registry {
            Some(Metrics::register(r)?)
        } else {
            None
        };

        for _ in 0..num_submission_workers {
            let store = statement_store.clone();
            let mut queue_receiver = queue_receiver.clone();
            executor(
                async move {
                    while let Some((raw, completion)) = queue_receiver.next().await {
                        let store_job = store.clone();
                        let result = tokio::task::spawn_blocking(move || {
                            store_job.submit_encoded(raw, StatementSource::Network)
                        })
                        .await
                        .unwrap_or(SubmitResult::InternalError);
                        let _ = completion.send(result);
                    }
                }
                .boxed(),
            );
        }

        Ok(StatementHandler {
            protocol_name: self.protocol_name,
            notification_service: self.notification_service,
            propagate_timeout: (Box::pin(interval(PROPAGATE_TIMEOUT))
                as Pin<Box<dyn Stream<Item = ()> + Send>>)
                .fuse(),
            propagate_notify,
            pending_statements: FuturesUnordered::new(),
            pending_statements_peers: HashMap::new(),
            pending_bytes: 0,
            network,
            sync,
            sync_event_stream: sync_event_stream.fuse(),
            peers: HashMap::new(),
            statement_store,
            queue_sender,
            statements_per_second,
            metrics,
            deferred_peers: HashSet::new(),
        })
    }
}

/// Live gossip handler for statements.
pub struct StatementHandler<
    N: NetworkPeers + NetworkEventStream,
    S: SyncEventStream + sp_consensus::SyncOracle,
> {
    protocol_name: ProtocolName,
    propagate_timeout: stream::Fuse<Pin<Box<dyn Stream<Item = ()> + Send>>>,
    propagate_notify: Arc<Notify>,
    pending_statements:
        FuturesUnordered<Pin<Box<dyn Future<Output = (Hash, usize, Option<SubmitResult>)> + Send>>>,
    pending_statements_peers: HashMap<Hash, HashSet<PeerId>>,
    pending_bytes: usize,
    network: N,
    sync: S,
    sync_event_stream: stream::Fuse<Pin<Box<dyn Stream<Item = SyncEvent> + Send>>>,
    notification_service: Box<dyn NotificationService>,
    peers: HashMap<PeerId, Peer>,
    statement_store: Arc<dyn StatementStore>,
    queue_sender: async_channel::Sender<(Vec<u8>, oneshot::Sender<SubmitResult>)>,
    statements_per_second: NonZeroU32,
    metrics: Option<Metrics>,
    deferred_peers: HashSet<PeerId>,
}

#[derive(Debug)]
struct PeerRateLimiter {
    limiter: RateLimiter<NotKeyed, InMemoryState, DefaultClock>,
}

impl PeerRateLimiter {
    fn new(statements_per_second: NonZeroU32, burst: NonZeroU32) -> Self {
        let quota = Quota::per_second(statements_per_second).allow_burst(burst);
        Self {
            limiter: RateLimiter::direct(quota),
        }
    }

    fn is_flooding(&self, count: usize) -> bool {
        if count > u32::MAX as usize {
            return true;
        }
        let Some(n) = NonZeroU32::new(count as u32) else {
            return false;
        };
        !matches!(self.limiter.check_n(n), Ok(Ok(())))
    }
}

#[derive(Debug)]
struct Peer {
    known_statements: LruHashSet<Hash>,
    rate_limiter: PeerRateLimiter,
}

enum ChunkResult {
    Send(usize),
    SkipOversized,
}

enum SendChunkResult {
    Sent(usize),
    Skipped,
    Empty,
    Failed,
}

fn max_statement_payload_size() -> usize {
    MAX_STATEMENT_NOTIFICATION_SIZE as usize - Compact::<u32>::max_encoded_len()
}

fn find_sendable_chunk(statements: &[&Vec<u8>]) -> ChunkResult {
    if statements.is_empty() {
        return ChunkResult::Send(0);
    }
    let max_size = max_statement_payload_size();
    let mut accumulated_size = 0usize;
    let mut count = 0usize;
    for raw in statements {
        if count >= MAX_STATEMENTS_PER_CHUNK {
            break;
        }
        let item_size = raw.encoded_size();
        if accumulated_size.saturating_add(item_size) > max_size {
            break;
        }
        accumulated_size = accumulated_size.saturating_add(item_size);
        count += 1;
    }
    if count == 0 {
        ChunkResult::SkipOversized
    } else {
        ChunkResult::Send(count)
    }
}

impl<N, S> StatementHandler<N, S>
where
    N: NetworkPeers + NetworkEventStream,
    S: SyncEventStream + sp_consensus::SyncOracle,
{
    /// Runs the statement gossip event loop indefinitely.
    pub async fn run(mut self) {
        loop {
            futures::select_biased! {
                _ = self.propagate_notify.notified().fuse() => {
                    self.propagate_statements().await;
                },
                _ = self.propagate_timeout.next() => {
                    self.propagate_statements().await;
                    if let Some(ref metrics) = self.metrics {
                        metrics.pending_statements.set(self.pending_statements.len() as u64);
                    }
                },
                (hash, len, result) = self.pending_statements.select_next_some() => {
                    self.pending_bytes = self.pending_bytes.saturating_sub(len);
                    if let Some(peers) = self.pending_statements_peers.remove(&hash) {
                        if let Some(result) = result {
                            for p in peers {
                                self.on_handle_statement_import(p, &result);
                            }
                        }
                    }
                },
                sync_event = self.sync_event_stream.next() => {
                    if let Some(sync_event) = sync_event {
                        self.handle_sync_event(sync_event);
                    } else {
                        return;
                    }
                },
                event = self.notification_service.next_event().fuse() => {
                    if let Some(event) = event {
                        self.handle_notification_event(event).await;
                    } else {
                        return;
                    }
                },
            }

            if !self.sync.is_major_syncing() {
                self.drain_deferred_peers();
            }
        }
    }

    async fn send_statement_chunk(
        &mut self,
        peer: &PeerId,
        statements: &[&Vec<u8>],
    ) -> SendChunkResult {
        match find_sendable_chunk(statements) {
            ChunkResult::Send(0) => SendChunkResult::Empty,
            ChunkResult::Send(chunk_end) => {
                let chunk = &statements[..chunk_end];
                let encoded = chunk.encode();
                let bytes_to_send = encoded.len() as u64;
                let sent_latency_timer = self
                    .metrics
                    .as_ref()
                    .map(|m| m.sent_latency_seconds.start_timer());
                let send_result = timeout(
                    SEND_TIMEOUT,
                    self.notification_service
                        .send_async_notification(peer, encoded),
                )
                .await;
                drop(sent_latency_timer);

                if !matches!(send_result, Ok(Ok(()))) {
                    log::debug!(target: LOG_TARGET, "Failed to send notification to {peer}: {send_result:?}");
                    return SendChunkResult::Failed;
                }
                if let Some(ref metrics) = self.metrics {
                    metrics.propagated_statements.inc_by(chunk.len() as u64);
                    metrics.bytes_sent_total.inc_by(bytes_to_send);
                    metrics
                        .propagated_statements_chunks
                        .observe(chunk.len() as f64);
                }
                SendChunkResult::Sent(chunk_end)
            }
            ChunkResult::SkipOversized => {
                if let Some(ref metrics) = self.metrics {
                    metrics.skipped_oversized_statements.inc();
                }
                SendChunkResult::Skipped
            }
        }
    }

    fn drain_deferred_peers(&mut self) {
        if self.deferred_peers.is_empty() {
            return;
        }
        let addrs: HashSet<multiaddr::Multiaddr> = self
            .deferred_peers
            .drain()
            .map(|p| {
                iter::once(multiaddr::Protocol::P2p(p.into())).collect::<multiaddr::Multiaddr>()
            })
            .collect();
        if let Err(err) = self
            .network
            .add_peers_to_reserved_set(self.protocol_name.clone(), addrs)
        {
            log::warn!(target: LOG_TARGET, "Failed to add deferred peers: {err}");
        }
    }

    fn handle_sync_event(&mut self, event: SyncEvent) {
        match event {
            SyncEvent::PeerConnected(remote) => {
                if self.sync.is_major_syncing() {
                    self.deferred_peers.insert(remote);
                    return;
                }
                let addr = iter::once(multiaddr::Protocol::P2p(remote.into()))
                    .collect::<multiaddr::Multiaddr>();
                if let Err(err) = self.network.add_peers_to_reserved_set(
                    self.protocol_name.clone(),
                    iter::once(addr).collect(),
                ) {
                    log::error!(target: LOG_TARGET, "Add reserved peer failed: {err}");
                }
            }
            SyncEvent::PeerDisconnected(remote) => {
                if self.deferred_peers.remove(&remote) {
                    return;
                }
                if let Err(err) = self
                    .network
                    .remove_peers_from_reserved_set(self.protocol_name.clone(), vec![remote])
                {
                    log::error!(target: LOG_TARGET, "Failed to remove reserved peer: {err}");
                }
            }
        }
    }

    async fn handle_notification_event(&mut self, event: NotificationEvent) {
        match event {
            NotificationEvent::ValidateInboundSubstream {
                peer,
                handshake,
                result_tx,
                ..
            } => {
                let result = self
                    .network
                    .peer_role(peer, handshake)
                    .map_or(ValidationResult::Reject, |_| ValidationResult::Accept);
                let _ = result_tx.send(result);
            }
            NotificationEvent::NotificationStreamOpened { peer, .. } => {
                self.peers.insert(
                    peer,
                    Peer {
                        known_statements: LruHashSet::new(
                            NonZeroUsize::new(MAX_KNOWN_STATEMENTS).expect("nonzero"),
                        ),
                        rate_limiter: PeerRateLimiter::new(
                            self.statements_per_second,
                            NonZeroU32::new(
                                self.statements_per_second.get() * STATEMENTS_BURST_COEFFICIENT,
                            )
                            .expect("nonzero"),
                        ),
                    },
                );
                if let Some(ref metrics) = self.metrics {
                    metrics.peers_connected.set(self.peers.len() as u64);
                }
            }
            NotificationEvent::NotificationStreamClosed { peer } => {
                self.peers.remove(&peer);
                if let Some(ref metrics) = self.metrics {
                    metrics.peers_connected.set(self.peers.len() as u64);
                }
            }
            NotificationEvent::NotificationReceived { peer, notification } => {
                if let Some(ref metrics) = self.metrics {
                    metrics
                        .bytes_received_total
                        .inc_by(notification.len() as u64);
                }
                if self.sync.is_major_syncing() {
                    return;
                }
                if let Ok(statements) =
                    <EncodedStatements as Decode>::decode(&mut notification.as_ref())
                {
                    self.on_statements(peer, statements);
                } else {
                    self.network.report_peer(peer, rep::INVALID_STATEMENT);
                }
            }
        }
    }

    fn on_statements(&mut self, who: PeerId, statements: EncodedStatements) {
        if let Some(ref metrics) = self.metrics {
            metrics.statements_received.inc_by(statements.len() as u64);
        }
        let Some(peer) = self.peers.get_mut(&who) else {
            return;
        };
        if peer.rate_limiter.is_flooding(statements.len()) {
            if let Some(ref metrics) = self.metrics {
                metrics.statement_flooding_detected.inc();
            }
            return;
        }
        let mut statements_left = statements.len() as u64;
        for raw in statements {
            let len = raw.len();
            if self.pending_statements.len() >= MAX_PENDING_STATEMENTS
                || self.pending_bytes.saturating_add(len) > MAX_PENDING_BYTES
            {
                if let Some(ref metrics) = self.metrics {
                    metrics.ignored_statements.inc_by(statements_left);
                }
                break;
            }
            let hash = Statement::hash_encoded(&raw);
            peer.known_statements.insert(hash);

            if self.statement_store.has_statement(&hash) {
                if let Some(ref metrics) = self.metrics {
                    metrics.known_statements_received.inc();
                }
                if self
                    .pending_statements_peers
                    .get(&hash)
                    .is_some_and(|p| p.contains(&who))
                {
                    self.network.report_peer(who, rep::DUPLICATE_STATEMENT);
                }
                statements_left -= 1;
                continue;
            }

            self.network.report_peer(who, rep::ANY_STATEMENT);
            match self.pending_statements_peers.entry(hash) {
                Entry::Vacant(entry) => {
                    let (tx, rx) = oneshot::channel();
                    if self.queue_sender.try_send((raw, tx)).is_ok() {
                        self.pending_bytes = self.pending_bytes.saturating_add(len);
                        self.pending_statements
                            .push(async move { (hash, len, rx.await.ok()) }.boxed());
                        entry.insert(HashSet::from_iter([who]));
                    } else {
                        self.network.report_peer(who, rep::ANY_STATEMENT_REFUND);
                    }
                }
                Entry::Occupied(mut entry) => {
                    if !entry.get_mut().insert(who) {
                        self.network.report_peer(who, rep::DUPLICATE_STATEMENT);
                    }
                }
            }
            statements_left -= 1;
        }
    }

    fn on_handle_statement_import(&mut self, who: PeerId, import: &SubmitResult) {
        match import {
            SubmitResult::New => self.network.report_peer(who, rep::GOOD_STATEMENT),
            // Local view / timing / budget refusals never penalize peers: explicitly refund ANY_STATEMENT.
            SubmitResult::Known
            | SubmitResult::InternalError
            | SubmitResult::Refused(
                RefusalReason::OutOfWindow
                | RefusalReason::Removed
                | RefusalReason::Banned
                | RefusalReason::Superseded
                | RefusalReason::BudgetExceeded
                | RefusalReason::RateLimited,
            ) => self.network.report_peer(who, rep::ANY_STATEMENT_REFUND),
            // Unauthorized statements keep the ANY_STATEMENT cost so unregistered spam is not free.
            SubmitResult::Refused(RefusalReason::Unauthorized) => {}
            SubmitResult::Malformed => self.network.report_peer(who, rep::INVALID_STATEMENT),
        }
    }

    async fn send_statements_to_peer(&mut self, who: &PeerId, statements: &[(Hash, Vec<u8>)]) {
        let Some(peer) = self.peers.get_mut(who) else {
            return;
        };
        let to_send: Vec<&Vec<u8>> = statements
            .iter()
            .filter_map(|(hash, raw)| peer.known_statements.insert(*hash).then_some(raw))
            .collect();
        if to_send.is_empty() {
            return;
        }
        let mut offset = 0;
        while offset < to_send.len() {
            match self.send_statement_chunk(who, &to_send[offset..]).await {
                SendChunkResult::Sent(n) => offset += n,
                SendChunkResult::Skipped => offset += 1,
                SendChunkResult::Empty | SendChunkResult::Failed => return,
            }
        }
    }

    async fn propagate_statements(&mut self) {
        if self.sync.is_major_syncing() {
            return;
        }
        let statements = self.statement_store.take_recent_statements();
        if statements.is_empty() {
            return;
        }
        let peers: Vec<PeerId> = self.peers.keys().copied().collect();
        for who in peers {
            self.send_statements_to_peer(&who, &statements).await;
        }
    }
}
