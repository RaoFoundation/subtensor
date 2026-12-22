//! Millisecond Negentropy range-based set reconciliation and body fetch wire protocol.

use crate::Store;
use codec::{Decode, DecodeAll, Encode};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use subtensor_statement::Hash;

/// Maximum Negentropy frame size in bytes (64 KiB).
pub const MAX_FRAME_BYTES: u64 = 64 * 1024;
/// Maximum consecutive rounds with zero newly admitted statements before splitting/rotating.
pub const MAX_STAGNANT_ROUNDS: usize = 16;
/// Hard safety cap on total rounds in one range session.
pub const MAX_TOTAL_ROUNDS: usize = 4_096;
/// Maximum hashes fetched in a single `Fetch` request.
pub const MAX_FETCH_HASHES: usize = 128;
/// Maximum encoded response size for a `Fetch` request (1 MiB).
pub const MAX_FETCH_BYTES: usize = 1024 * 1024;
/// Range slice span in milliseconds (6 hours). Also the max span accepted by `Reconcile`.
pub const SYNC_SLICE_MS: u64 = 6 * 3600 * 1000;

/// Error returned by [`RangeSession::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncStepError {
    /// Stalled or hit round cap; caller should split the time range or rotate peers.
    Stalled,
    /// Protocol or decoding failure.
    Protocol(String),
}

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
    Reconcile { msg: Vec<u8> },
    Fetch { items: Vec<Option<Vec<u8>>> },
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

/// Handles one inbound `SyncRequest` against `store`.
pub fn handle_request(store: &Store, raw: &[u8]) -> Result<Vec<u8>, String> {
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
            let snap = build_storage(store, min_time_ms, max_time_ms)?;
            let mut neg = Negentropy::borrowed(&snap, MAX_FRAME_BYTES)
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

    /// Advances one reconciliation round and returns `(next_message, round_need_ids)`.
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
        if next.is_some() && self.rounds >= MAX_TOTAL_ROUNDS {
            return Err(SyncStepError::Stalled);
        }
        Ok((next, round_need))
    }

    /// Records how many statements were actually admitted from this round's fetch.
    /// Bogus or already-known "need" IDs do not reset stagnation.
    pub fn note_admitted(&mut self, admitted: usize) -> Result<(), SyncStepError> {
        if admitted > 0 {
            self.stagnant_rounds = 0;
        } else {
            self.stagnant_rounds = self.stagnant_rounds.saturating_add(1);
            if self.stagnant_rounds >= MAX_STAGNANT_ROUNDS {
                return Err(SyncStepError::Stalled);
            }
        }
        Ok(())
    }
}
