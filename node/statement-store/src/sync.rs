//! Millisecond Negentropy range-based set reconciliation and body fetch wire protocol.

use crate::Store;
use codec::{Decode, DecodeAll, Encode};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtensor_statement::Hash;

/// Maximum Negentropy frame size in bytes (64 KiB).
pub const MAX_FRAME_BYTES: u64 = 64 * 1024;
/// Maximum consecutive rounds with zero learned IDs before splitting or aborting a range.
pub const MAX_STAGNANT_ROUNDS: usize = 16;
/// Hard safety cap on total rounds in one range session (~8M IDs at ~2,000 IDs/frame).
pub const MAX_TOTAL_ROUNDS: usize = 4_096;
/// Maximum hashes fetched in a single `Fetch` request.
pub const MAX_FETCH_HASHES: usize = 128;
/// Maximum encoded response size for a `Fetch` request (1 MiB).
pub const MAX_FETCH_BYTES: usize = 1024 * 1024;
/// Range slice span in milliseconds (6 hours). Also the max span accepted by `Reconcile`.
pub const SYNC_SLICE_MS: u64 = 6 * 3600 * 1000;
/// Maximum cached snapshots held by the inbound responder.
const MAX_CACHED_SNAPSHOTS: usize = 8;
/// Snapshot reuse TTL for multi-round range sessions.
const SNAPSHOT_TTL: Duration = Duration::from_secs(30);

/// Typed error returned by [`RangeSession::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncStepError {
    /// Too many consecutive rounds yielded no missing IDs.
    Stagnant,
    /// Exceeded hard safety round cap for a single range session.
    RoundCap,
    /// Protocol or decoding failure.
    Protocol(String),
}

impl std::fmt::Display for SyncStepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stagnant => f.write_str("reconciliation stalled with no progress"),
            Self::RoundCap => f.write_str("reconciliation exceeded max rounds for range"),
            Self::Protocol(msg) => write!(f, "reconciliation protocol error: {msg}"),
        }
    }
}

impl std::error::Error for SyncStepError {}

/// Request sent over `/<genesis>/statements-sync/1`.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum SyncRequest {
    Reconcile {
        min_time_ms: u64,
        max_time_ms: u64,
        msg: Vec<u8>,
    },
    Fetch {
        hashes: Vec<Hash>,
    },
}

/// Response sent over `/<genesis>/statements-sync/1`.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum SyncResponse {
    Reconcile {
        msg: Vec<u8>,
    },
    Fetch {
        /// `None` means no longer held (expired, evicted, or moderated); honest peers are not penalized.
        items: Vec<Option<Vec<u8>>>,
    },
}

/// Shared snapshot cache so multi-round reconciliations over the same range reuse one sealed
/// `NegentropyStorageVector`.
#[derive(Default)]
pub struct ResponderCache {
    snapshots: Mutex<HashMap<(u64, u64), (Instant, Arc<NegentropyStorageVector>)>>,
}

impl ResponderCache {
    pub fn get_or_build(
        &self,
        store: &Store,
        min_time_ms: u64,
        max_time_ms: u64,
    ) -> Result<Arc<NegentropyStorageVector>, String> {
        let now = Instant::now();
        {
            let guard = self.snapshots.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((built_at, snap)) = guard.get(&(min_time_ms, max_time_ms))
                && now.saturating_duration_since(*built_at) < SNAPSHOT_TTL
            {
                return Ok(snap.clone());
            }
        }
        let snap = Arc::new(build_storage(store, min_time_ms, max_time_ms)?);
        let mut guard = self.snapshots.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, (built_at, _)| now.saturating_duration_since(*built_at) < SNAPSHOT_TTL);
        if guard.len() >= MAX_CACHED_SNAPSHOTS
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, (built_at, _))| *built_at)
                .map(|(k, _)| *k)
        {
            guard.remove(&oldest_key);
        }
        guard.insert((min_time_ms, max_time_ms), (now, snap.clone()));
        Ok(snap)
    }
}

/// Builds a sealed `NegentropyStorageVector` from a store's `(time_ms, hash)` range.
pub fn build_storage(
    store: &Store,
    min_time_ms: u64,
    max_time_ms: u64,
) -> Result<NegentropyStorageVector, String> {
    let items = store
        .snapshot_time_range(min_time_ms, max_time_ms)
        .map_err(|e| format!("snapshot range: {e}"))?;
    let mut storage = NegentropyStorageVector::with_capacity(items.len());
    for (time_ms, hash) in items {
        storage
            .insert(time_ms, Id::from_byte_array(hash))
            .map_err(|e| format!("negentropy insert: {e}"))?;
    }
    storage
        .seal()
        .map_err(|e| format!("negentropy seal: {e}"))?;
    Ok(storage)
}

/// Handles one inbound `SyncRequest` against `store` without snapshot caching (for tests).
pub fn handle_request(store: &Store, raw: &[u8]) -> Result<Vec<u8>, String> {
    handle_request_cached(store, None, raw)
}

/// Handles one inbound `SyncRequest` against `store` using an optional shared snapshot cache.
pub fn handle_request_cached(
    store: &Store,
    cache: Option<&ResponderCache>,
    raw: &[u8],
) -> Result<Vec<u8>, String> {
    let req =
        SyncRequest::decode_all(&mut &*raw).map_err(|e| format!("decode sync request: {e}"))?;
    let resp = match req {
        SyncRequest::Reconcile {
            min_time_ms,
            max_time_ms,
            msg,
        } => {
            if min_time_ms > max_time_ms
                || max_time_ms.saturating_sub(min_time_ms) > SYNC_SLICE_MS
                || msg.len() as u64 > MAX_FRAME_BYTES
            {
                return Err("invalid reconcile bounds or frame size".into());
            }
            let snap = match cache {
                Some(c) => c.get_or_build(store, min_time_ms, max_time_ms)?,
                None => Arc::new(build_storage(store, min_time_ms, max_time_ms)?),
            };
            let mut neg = Negentropy::borrowed(&*snap, MAX_FRAME_BYTES)
                .map_err(|e| format!("negentropy init: {e}"))?;
            let reply = neg
                .reconcile(&msg)
                .map_err(|e| format!("negentropy reconcile: {e}"))?;
            SyncResponse::Reconcile { msg: reply }
        }
        SyncRequest::Fetch { hashes } => {
            if hashes.len() > MAX_FETCH_HASHES {
                return Err("too many fetch hashes".into());
            }
            let mut items = Vec::with_capacity(hashes.len());
            let mut bytes = 0usize;
            for h in hashes {
                let encoded = store.encoded_statement(&h).map_err(|e| e.to_string())?;
                if let Some(ref raw_stmt) = encoded {
                    bytes = bytes.saturating_add(raw_stmt.len());
                    if !items.is_empty() && bytes > MAX_FETCH_BYTES {
                        break;
                    }
                }
                items.push(encoded);
            }
            SyncResponse::Fetch { items }
        }
    };
    Ok(resp.encode())
}

/// Initiator session over one `[min_time_ms, max_time_ms]` range.
pub struct RangeSession {
    neg: Negentropy<'static, NegentropyStorageVector>,
    rounds: usize,
    stagnant_rounds: usize,
}

impl RangeSession {
    pub fn start(
        store: &Store,
        min_time_ms: u64,
        max_time_ms: u64,
    ) -> Result<(Self, Vec<u8>), String> {
        let storage = build_storage(store, min_time_ms, max_time_ms)?;
        let mut neg = Negentropy::owned(storage, MAX_FRAME_BYTES)
            .map_err(|e| format!("negentropy init: {e}"))?;
        let initial = neg
            .initiate()
            .map_err(|e| format!("negentropy initiate: {e}"))?;
        Ok((
            Self {
                neg,
                rounds: 0,
                stagnant_rounds: 0,
            },
            initial,
        ))
    }

    /// Advances one reconciliation round and returns `(next_message, round_need_ids)` so callers
    /// can fetch and admit statements incrementally as each round arrives.
    pub fn step(
        &mut self,
        reply_msg: &[u8],
    ) -> Result<(Option<Vec<u8>>, Vec<Hash>), SyncStepError> {
        self.rounds = self.rounds.saturating_add(1);
        let mut have = Vec::new();
        let mut need = Vec::new();
        let next = self
            .neg
            .reconcile_with_ids(reply_msg, &mut have, &mut need)
            .map_err(|e| SyncStepError::Protocol(format!("negentropy step: {e}")))?;
        let round_need: Vec<Hash> = need.into_iter().map(|id| id.to_bytes()).collect();
        if round_need.is_empty() {
            self.stagnant_rounds = self.stagnant_rounds.saturating_add(1);
        } else {
            self.stagnant_rounds = 0;
        }
        if next.is_some() {
            if self.stagnant_rounds >= MAX_STAGNANT_ROUNDS {
                return Err(SyncStepError::Stagnant);
            }
            if self.rounds >= MAX_TOTAL_ROUNDS {
                return Err(SyncStepError::RoundCap);
            }
        }
        Ok((next, round_need))
    }
}
