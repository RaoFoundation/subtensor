//! JSON-RPC API (`statement_submit`, `statement_read`, `statement_subscribe`, `statement_status`).

use crate::{ReadPage, StatementStatus, Store};
use jsonrpsee::{
    PendingSubscriptionSink, SubscriptionMessage,
    core::{RpcResult, SubscriptionResult, async_trait},
    proc_macros::rpc,
    types::{ErrorCode, ErrorObjectOwned},
};
use sp_core::Bytes;
use std::sync::Arc;
use subtensor_statement::{Filter, HexBytes32, StatementSource, SubmitResult};
use tokio::sync::{Semaphore, broadcast::error::RecvError};

/// Maximum concurrent disk scans across `statement_read` and `statement_subscribe`.
const MAX_CONCURRENT_SCANS: usize = 8;
/// Maximum concurrent active `statement_subscribe` sessions.
const MAX_SUBSCRIPTIONS: usize = 256;

/// Event pushed over `statement_subscribe`.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SubscribeEvent {
    Page(ReadPage),
    CaughtUp(bool),
    Statement(Bytes),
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
    sub_permits: Arc<Semaphore>,
}

impl StatementRpc {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            scan_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_SCANS)),
            sub_permits: Arc::new(Semaphore::new(MAX_SUBSCRIPTIONS)),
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
        let Ok(sub_permit) = self.sub_permits.clone().try_acquire_owned() else {
            pending
                .reject(internal_error("too many active statement subscriptions"))
                .await;
            return Ok(());
        };
        let (page, matcher, mut live_rx) = {
            let Ok(_permit) = self.scan_permits.clone().acquire_owned().await else {
                return Err(internal_error("server shutting down").into());
            };
            let store = self.store.clone();
            match tokio::task::spawn_blocking(move || store.subscribe(&filter)).await {
                Ok(Ok(triple)) => triple,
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
            drop(sub_permit);
            return Ok(());
        }

        let mut caught_up_rx = self.store.caught_up_receiver();
        let mut caught_up_sent = false;
        if *caught_up_rx.borrow() {
            if let Ok(fut) = send(&SubscribeEvent::CaughtUp(true))
                && fut.await.is_err()
            {
                drop(sub_permit);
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
                ev = live_rx.recv() => {
                    match ev {
                        Ok(item) => {
                            if matcher.matches(&item)
                                && let Ok(fut) = send(&SubscribeEvent::Statement(Bytes::from(item.raw)))
                                && fut.await.is_err()
                            {
                                break;
                            }
                        }
                        Err(RecvError::Lagged(_)) | Err(RecvError::Closed) => break,
                    }
                }
            }
        }

        drop(sub_permit);
        Ok(())
    }
}
