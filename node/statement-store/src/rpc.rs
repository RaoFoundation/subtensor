//! JSON-RPC API (`statement_submit`, `statement_read`, `statement_subscribe`, `statement_status`).

use crate::{MAX_FILTER_IDS, MAX_FILTER_SCOPES, ReadPage, StatementStatus, Store};
use jsonrpsee::{
    ConnectionId, PendingSubscriptionSink, SubscriptionMessage,
    core::{RpcResult, SubscriptionResult, async_trait},
    proc_macros::rpc,
    types::{ErrorCode, ErrorObjectOwned},
};
use parking_lot::Mutex;
use sp_core::Bytes;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use subtensor_statement::{Filter, HexBytes32, StatementSource, SubmitResult};
use tokio::sync::Semaphore;

/// Maximum concurrent disk scans across `statement_read` and `statement_subscribe`.
const MAX_CONCURRENT_SCANS: usize = 8;
/// Maximum concurrent active `statement_subscribe` sessions across the node.
pub const MAX_SUBSCRIPTIONS: usize = 4_096;
/// Maximum concurrent active `statement_subscribe` sessions per WebSocket connection.
pub const MAX_SUBSCRIPTIONS_PER_CONNECTION: usize = 32;
/// Maximum total indexed scope/author filter keys across all active subscriptions on the node.
pub const MAX_INDEXED_KEYS: usize = 262_144;
/// Maximum indexed scope/author filter keys per WebSocket connection.
pub const MAX_INDEXED_KEYS_PER_CONNECTION: usize = 1_024;
/// Retryable server-capacity JSON-RPC error code (outside `-32600..=-32603` permanent range).
const ERR_SUBSCRIPTION_LIMIT: i32 = -32000;

fn serialize_arc_bytes<S: serde::Serializer>(
    bytes: &Arc<[u8]>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    sp_core::bytes::serialize(bytes.as_ref(), serializer)
}

/// Event pushed over `statement_subscribe`.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SubscribeEvent {
    Page(ReadPage),
    CaughtUp(bool),
    Statement(#[serde(serialize_with = "serialize_arc_bytes")] Arc<[u8]>),
}

#[derive(Default)]
struct ConnUsage {
    subs: usize,
    keys: usize,
}

#[derive(Default)]
pub(crate) struct SubTracker {
    total_subs: usize,
    total_keys: usize,
    per_conn: HashMap<ConnectionId, ConnUsage>,
}

pub(crate) struct SubGuard {
    tracker: Arc<Mutex<SubTracker>>,
    conn_id: ConnectionId,
    keys: usize,
}

impl SubTracker {
    pub(crate) fn try_acquire(
        tracker: &Arc<Mutex<Self>>,
        conn_id: ConnectionId,
        keys: usize,
        max_subs: usize,
        max_subs_per_conn: usize,
        max_keys: usize,
        max_keys_per_conn: usize,
    ) -> Result<SubGuard, &'static str> {
        let mut inner = tracker.lock();
        let conn = inner.per_conn.get(&conn_id);
        let conn_subs = conn.map_or(0, |u| u.subs);
        let conn_keys = conn.map_or(0, |u| u.keys);
        if conn_subs >= max_subs_per_conn {
            return Err(
                "too many active statement subscriptions on this connection (multiplex scopes in one filter)",
            );
        }
        if conn_keys.saturating_add(keys) > max_keys_per_conn {
            return Err("too many indexed subscription scopes/authors on this connection");
        }
        if inner.total_subs >= max_subs || inner.total_keys.saturating_add(keys) > max_keys {
            return Err("too many active statement subscriptions");
        }
        inner.total_subs = inner.total_subs.saturating_add(1);
        inner.total_keys = inner.total_keys.saturating_add(keys);
        let usage = inner.per_conn.entry(conn_id).or_default();
        usage.subs = usage.subs.saturating_add(1);
        usage.keys = usage.keys.saturating_add(keys);
        Ok(SubGuard {
            tracker: tracker.clone(),
            conn_id,
            keys,
        })
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.total_subs == 0 && self.total_keys == 0 && self.per_conn.is_empty()
    }
}

impl Drop for SubGuard {
    fn drop(&mut self) {
        let mut inner = self.tracker.lock();
        inner.total_subs = inner.total_subs.saturating_sub(1);
        inner.total_keys = inner.total_keys.saturating_sub(self.keys);
        if let Some(usage) = inner.per_conn.get_mut(&self.conn_id) {
            usage.subs = usage.subs.saturating_sub(1);
            usage.keys = usage.keys.saturating_sub(self.keys);
            if usage.subs == 0 {
                inner.per_conn.remove(&self.conn_id);
            }
        }
    }
}

fn filter_key_count(filter: &Filter) -> Result<usize, crate::Error> {
    match filter {
        Filter::Scopes { scopes, .. } => {
            if scopes.is_empty() || scopes.len() > MAX_FILTER_SCOPES {
                return Err(crate::Error::InvalidFilter(
                    "scopes must contain 1..=512 entries",
                ));
            }
            let unique: HashSet<_> = scopes.iter().copied().collect();
            Ok(unique.len())
        }
        Filter::Authors { authors, .. } => {
            if authors.is_empty() || authors.len() > MAX_FILTER_IDS {
                return Err(crate::Error::InvalidFilter(
                    "authors must contain 1..=128 entries",
                ));
            }
            let unique: HashSet<_> = authors.iter().map(|h| h.0).collect();
            Ok(unique.len())
        }
        Filter::Ids { .. } => Err(crate::Error::InvalidFilter(
            "statement_subscribe requires a Scopes or Authors filter",
        )),
    }
}

fn limit_error(msg: &'static str) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(ERR_SUBSCRIPTION_LIMIT, msg, None::<()>)
}

#[rpc(server)]
pub trait StatementApi {
    #[method(name = "statement_submit")]
    async fn submit(&self, statement: Bytes) -> RpcResult<SubmitResult>;

    #[method(name = "statement_read")]
    async fn read(&self, filter: Filter) -> RpcResult<ReadPage>;

    #[method(name = "statement_status")]
    async fn status(&self, account: Option<HexBytes32>) -> RpcResult<StatementStatus>;

    #[subscription(
        name = "statement_subscribe" => "statement_subscription",
        unsubscribe = "statement_unsubscribe",
        item = SubscribeEvent,
    )]
    async fn subscribe(&self, filter: Filter) -> SubscriptionResult;
}

/// JSON-RPC handler backed by [`Store`].
pub struct StatementRpc {
    store: Arc<Store>,
    scan_permits: Arc<Semaphore>,
    subs: Arc<Mutex<SubTracker>>,
}

impl StatementRpc {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            scan_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_SCANS)),
            subs: Arc::new(Mutex::new(SubTracker::default())),
        }
    }
}

fn map_store_error(err: crate::Error) -> ErrorObjectOwned {
    match err {
        crate::Error::InvalidFilter(m) => {
            ErrorObjectOwned::owned(ErrorCode::InvalidParams.code(), m, None::<()>)
        }
        crate::Error::Db(m) => internal_error(m),
    }
}

fn internal_error(msg: impl Into<String>) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(ErrorCode::InternalError.code(), msg.into(), None::<()>)
}

#[async_trait]
impl StatementApiServer for StatementRpc {
    async fn submit(&self, statement: Bytes) -> RpcResult<SubmitResult> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.submit_bytes(statement.0, StatementSource::Local))
            .await
            .map_err(|e| internal_error(format!("submit worker failed: {e}")))
    }

    async fn read(&self, filter: Filter) -> RpcResult<ReadPage> {
        let _permit = self
            .scan_permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| internal_error("server shutting down"))?;
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.read(&filter))
            .await
            .map_err(|e| internal_error(format!("read worker failed: {e}")))?
            .map_err(map_store_error)
    }

    async fn status(&self, account: Option<HexBytes32>) -> RpcResult<StatementStatus> {
        let store = self.store.clone();
        let acct = account.map(|h| h.0);
        tokio::task::spawn_blocking(move || store.status(acct))
            .await
            .map_err(|e| internal_error(format!("status worker failed: {e}")))?
            .map_err(map_store_error)
    }

    async fn subscribe(
        &self,
        pending: PendingSubscriptionSink,
        filter: Filter,
    ) -> SubscriptionResult {
        let key_count = match filter_key_count(&filter) {
            Ok(n) => n,
            Err(err) => {
                pending.reject(map_store_error(err)).await;
                return Ok(());
            }
        };
        let _sub_guard = match SubTracker::try_acquire(
            &self.subs,
            pending.connection_id(),
            key_count,
            MAX_SUBSCRIPTIONS,
            MAX_SUBSCRIPTIONS_PER_CONNECTION,
            MAX_INDEXED_KEYS,
            MAX_INDEXED_KEYS_PER_CONNECTION,
        ) {
            Ok(guard) => guard,
            Err(msg) => {
                pending.reject(limit_error(msg)).await;
                return Ok(());
            }
        };
        let (page, mut live_sub) = {
            let Ok(_permit) = self.scan_permits.clone().acquire_owned().await else {
                return Err(internal_error("server shutting down").into());
            };
            let store = self.store.clone();
            match tokio::task::spawn_blocking(move || store.subscribe(&filter)).await {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => {
                    pending.reject(map_store_error(err)).await;
                    return Ok(());
                }
                Err(e) => {
                    pending
                        .reject(internal_error(format!("subscribe worker failed: {e}")))
                        .await;
                    return Ok(());
                }
            }
        };

        let sink = pending.accept().await?;
        let send =
            |ev: &SubscribeEvent| SubscriptionMessage::from_json(ev).map(|msg| sink.send(msg));
        if let Ok(fut) = send(&SubscribeEvent::Page(page))
            && fut.await.is_err()
        {
            return Ok(());
        }

        let mut caught_up_rx = self.store.caught_up_receiver();
        let mut caught_up_sent = false;
        if *caught_up_rx.borrow() {
            if let Ok(fut) = send(&SubscribeEvent::CaughtUp(true))
                && fut.await.is_err()
            {
                return Ok(());
            }
            caught_up_sent = true;
        }

        loop {
            tokio::select! {
                _ = sink.closed() => break,
                res = caught_up_rx.changed(), if !caught_up_sent => {
                    if res.is_ok() && *caught_up_rx.borrow() {
                        caught_up_sent = true;
                        if let Ok(fut) = send(&SubscribeEvent::CaughtUp(true))
                            && fut.await.is_err()
                        {
                            break;
                        }
                    }
                }
                ev = live_sub.recv() => {
                    match ev {
                        Some(raw) => {
                            if let Ok(fut) = send(&SubscribeEvent::Statement(raw))
                                && fut.await.is_err()
                            {
                                break;
                            }
                        }
                        None => return Err("statement subscription lagged".into()),
                    }
                }
            }
        }

        Ok(())
    }
}
