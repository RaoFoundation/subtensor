//! JSON-RPC interface: `statement_submit`, `statement_read`, `statement_subscribe`.

use crate::{ReadPage, StatementStatus, Store};
use jsonrpsee::{
    PendingSubscriptionSink, SubscriptionMessage,
    core::{RpcResult, SubscriptionResult, async_trait},
    proc_macros::rpc,
    types::{ErrorCode, ErrorObjectOwned},
};
use serde::Serialize;
use sp_core::Bytes;
use std::{collections::HashSet, sync::Arc};
use subtensor_statement::{Filter, Hash, HexBytes32, Statement, StatementSource, SubmitResult};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Maximum concurrent subscription replay disk scans.
const MAX_CONCURRENT_REPLAYS: usize = 8;

/// Maximum concurrent active `statement_subscribe` streams per node.
const MAX_SUBSCRIPTIONS: usize = 256;

/// Notification event pushed by `statement_subscribe`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SubscriptionEvent {
    /// Initial bounded page (newest-first) with `truncated` flag.
    Page(ReadPage),
    /// Emitted once initial node catch-up completes.
    CaughtUp(bool),
    /// Newly admitted live statement bytes.
    Statement(Bytes),
}

struct SubGuard {
    store: Arc<Store>,
    sub_id: u64,
    _permit: OwnedSemaphorePermit,
}

impl Drop for SubGuard {
    fn drop(&mut self) {
        self.store.unsubscribe(self.sub_id);
    }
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
        name = "statement_subscribe" => "statement_event",
        unsubscribe = "statement_unsubscribe",
        item = SubscriptionEvent
    )]
    async fn subscribe(&self, filter: Filter) -> SubscriptionResult;
}

pub struct StatementRpc {
    store: Arc<Store>,
    replay_permits: Arc<Semaphore>,
    sub_permits: Arc<Semaphore>,
}

impl StatementRpc {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            replay_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_REPLAYS)),
            sub_permits: Arc::new(Semaphore::new(MAX_SUBSCRIPTIONS)),
        }
    }
}

fn invalid_params(msg: impl Into<String>) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(ErrorCode::InvalidParams.code(), msg.into(), None::<()>)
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
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.read(&filter))
            .await
            .map_err(|e| internal_error(format!("read worker failed: {e}")))?
            .map_err(|e| match e {
                crate::Error::InvalidFilter(m) => invalid_params(m),
                crate::Error::Db(m) => internal_error(m),
            })
    }

    async fn status(&self, account: Option<HexBytes32>) -> RpcResult<StatementStatus> {
        let store = self.store.clone();
        let acct = account.map(|h| h.0);
        tokio::task::spawn_blocking(move || store.status(acct))
            .await
            .map_err(|e| internal_error(format!("status worker failed: {e}")))?
            .map_err(|e| match e {
                crate::Error::InvalidFilter(m) => invalid_params(m),
                crate::Error::Db(m) => internal_error(m),
            })
    }

    async fn subscribe(
        &self,
        pending: PendingSubscriptionSink,
        filter: Filter,
    ) -> SubscriptionResult {
        let Ok(sub_permit) = self.sub_permits.clone().try_acquire_owned() else {
            pending
                .reject(internal_error("too many active statement subscriptions"))
                .await;
            return Ok(());
        };
        // Hold replay permit ONLY while registering and scanning disk (never across WS sends).
        let (page, sub_id, mut live_rx) = {
            let Ok(_permit) = self.replay_permits.clone().acquire_owned().await else {
                return Err(internal_error("server shutting down").into());
            };
            let store = self.store.clone();
            let filter_clone = filter.clone();
            match tokio::task::spawn_blocking(move || store.subscribe(&filter_clone)).await {
                Ok(Ok(res)) => res,
                Ok(Err(crate::Error::InvalidFilter(m))) => {
                    pending.reject(invalid_params(m)).await;
                    return Ok(());
                }
                Ok(Err(crate::Error::Db(m))) => {
                    pending.reject(internal_error(m)).await;
                    return Ok(());
                }
                Err(e) => {
                    pending
                        .reject(internal_error(format!("replay failed: {e}")))
                        .await;
                    return Ok(());
                }
            }
        };
        let _sub_guard = SubGuard {
            store: self.store.clone(),
            sub_id,
            _permit: sub_permit,
        };

        let sink = pending.accept().await?;
        let mut seen: HashSet<Hash> = page
            .statements
            .iter()
            .map(|b| Statement::hash_encoded(&b.0))
            .collect();

        let send_event = |evt: &SubscriptionEvent| -> Option<SubscriptionMessage> {
            SubscriptionMessage::from_json(evt).ok()
        };

        if let Some(msg) = send_event(&SubscriptionEvent::Page(page))
            && sink.send(msg).await.is_err()
        {
            return Ok(());
        }

        // Wait for initial catch-up while draining live events so bounded queue cannot overflow.
        let mut caught_up_rx = self.store.caught_up_receiver();
        let mut sent_caught_up = *caught_up_rx.borrow();
        if sent_caught_up
            && let Some(msg) = send_event(&SubscriptionEvent::CaughtUp(true))
            && sink.send(msg).await.is_err()
        {
            return Ok(());
        }

        loop {
            tokio::select! {
                _ = sink.closed() => break,
                res = caught_up_rx.changed(), if !sent_caught_up => {
                    if res.is_err() {
                        break;
                    }
                    if *caught_up_rx.borrow() {
                        sent_caught_up = true;
                        if let Some(msg) = send_event(&SubscriptionEvent::CaughtUp(true))
                            && sink.send(msg).await.is_err()
                        {
                            break;
                        }
                    }
                }
                maybe_raw = live_rx.recv() => {
                    let Some(raw) = maybe_raw else {
                        break;
                    };
                    let h = Statement::hash_encoded(&raw);
                    if seen.remove(&h) {
                        continue;
                    }
                    if let Some(msg) = send_event(&SubscriptionEvent::Statement(Bytes::from(raw)))
                        && sink.send(msg).await.is_err()
                    {
                        break;
                    }
                }
            }
        }

        Ok(())
    }
}
