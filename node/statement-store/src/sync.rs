//! Millisecond Negentropy range-based set reconciliation and body fetch wire protocol.

use crate::Store;
use codec::{Decode, DecodeAll, Encode};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use subtensor_statement::Hash;

/// Maximum Negentropy frame size in bytes (64 KiB).
pub const MAX_FRAME_BYTES: u64 = 64 * 1024;
/// Maximum statements materialized for a single reconciliation request (~2.5 MiB).
pub const MAX_SYNC_RANGE_ITEMS: usize = 65_536;
/// Hard cap on range subdivisions per 6-hour slice during outbound sync.
pub const MAX_RANGE_SPLITS: usize = 256;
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

/// Inclusive composite index bound `(time_ms, hash)` matching `COL_BY_TIME` order.
pub type SyncBound = (u64, Hash);

/// Inclusive `(min, max)` bounds covering all hashes within `[min_time_ms, max_time_ms]`.
pub const fn full_time_range(min_time_ms: u64, max_time_ms: u64) -> (SyncBound, SyncBound) {
    ((min_time_ms, [0u8; 32]), (max_time_ms, [0xff; 32]))
}

/// Splits an inclusive `[min, max]` sync range into two disjoint, exhaustive halves.
///
/// Splits by timestamp midpoint when `min.0 < max.0`, and by 256-bit hash midpoint when
/// `min.0 == max.0` so dense same-millisecond bursts still subdivide cleanly.
pub fn split_sync_range(
    min: SyncBound,
    max: SyncBound,
) -> Option<((SyncBound, SyncBound), (SyncBound, SyncBound))> {
    if min >= max {
        return None;
    }
    if min.0 < max.0 {
        let mid = min.0.saturating_add(max.0.saturating_sub(min.0) / 2);
        return Some((
            (min, (mid, [0xff; 32])),
            ((mid.saturating_add(1), [0u8; 32]), max),
        ));
    }
    let (mid_id, next_id) = split_hash_range(min.1, max.1)?;
    Some(((min, (min.0, mid_id)), ((min.0, next_id), max)))
}

fn u256_from_be(bytes: Hash) -> (u128, u128) {
    let (hi_b, lo_b) = bytes.split_at(16);
    let hi = u128::from_be_bytes(hi_b.try_into().unwrap_or([0u8; 16]));
    let lo = u128::from_be_bytes(lo_b.try_into().unwrap_or([0u8; 16]));
    (hi, lo)
}

fn u256_to_be((hi, lo): (u128, u128)) -> Hash {
    let mut out = [0u8; 32];
    let (hi_out, lo_out) = out.split_at_mut(16);
    hi_out.copy_from_slice(&hi.to_be_bytes());
    lo_out.copy_from_slice(&lo.to_be_bytes());
    out
}

/// Returns `(mid, mid + 1)` partitioning `[lo, hi]` for `lo < hi` without overflow.
fn split_hash_range(lo: Hash, hi: Hash) -> Option<(Hash, Hash)> {
    if lo >= hi {
        return None;
    }
    let (a_hi, a_lo) = u256_from_be(lo);
    let (b_hi, b_lo) = u256_from_be(hi);
    let (d_lo, borrow) = b_lo.overflowing_sub(a_lo);
    let d_hi = b_hi.wrapping_sub(a_hi).wrapping_sub(u128::from(borrow));
    let h_lo = (d_lo >> 1) | (d_hi << 127);
    let h_hi = d_hi >> 1;
    let (m_lo, carry) = a_lo.overflowing_add(h_lo);
    let m_hi = a_hi.wrapping_add(h_hi).wrapping_add(u128::from(carry));
    let (n_lo, n_carry) = m_lo.overflowing_add(1);
    let n_hi = m_hi.wrapping_add(u128::from(n_carry));
    Some((u256_to_be((m_hi, m_lo)), u256_to_be((n_hi, n_lo))))
}

/// Error returned when materializing a bounded reconciliation snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildStorageError {
    /// Range contains more than `max_items` statements; caller should subdivide `[min, max]`.
    RangeTooLarge,
    /// Database or Negentropy error.
    Other(String),
}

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
        min: SyncBound,
        max: SyncBound,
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
    RangeTooLarge,
    Fetch { items: Vec<Option<Vec<u8>>> },
}

/// Builds a sealed `NegentropyStorageVector` directly from `COL_BY_TIME`, enforcing `max_items`
/// during iteration without an intermediate snapshot vector.
pub fn build_storage(
    store: &Store,
    min: SyncBound,
    max: SyncBound,
    max_items: usize,
) -> Result<NegentropyStorageVector, BuildStorageError> {
    let mut storage = NegentropyStorageVector::new();
    let complete = store
        .visit_time_range(min, max, max_items, |time_ms, hash| {
            storage
                .insert(time_ms, Id::from_byte_array(hash))
                .map_err(|e| format!("negentropy insert: {e}"))
        })
        .map_err(BuildStorageError::Other)?;
    if !complete {
        return Err(BuildStorageError::RangeTooLarge);
    }
    storage
        .seal()
        .map_err(|e| BuildStorageError::Other(format!("negentropy seal: {e}")))?;
    Ok(storage)
}

/// Handles one inbound `SyncRequest` against `store` with the default [`MAX_SYNC_RANGE_ITEMS`] cap.
pub fn handle_request(store: &Store, raw: &[u8]) -> Result<Vec<u8>, String> {
    handle_request_with_limit(store, raw, MAX_SYNC_RANGE_ITEMS)
}

/// Handles one inbound `SyncRequest` against `store` with an explicit per-request entry cap.
pub fn handle_request_with_limit(
    store: &Store,
    raw: &[u8],
    max_items: usize,
) -> Result<Vec<u8>, String> {
    let req =
        SyncRequest::decode_all(&mut &*raw).map_err(|e| format!("decode sync request: {e}"))?;
    let resp = match req {
        SyncRequest::Reconcile { min, max, msg } => {
            if min > max
                || max.0.saturating_sub(min.0) > SYNC_SLICE_MS
                || msg.len() as u64 > MAX_FRAME_BYTES
            {
                return Err("invalid reconcile bounds or frame size".into());
            }
            match build_storage(store, min, max, max_items) {
                Ok(snap) => {
                    let mut neg = Negentropy::borrowed(&snap, MAX_FRAME_BYTES)
                        .map_err(|e| format!("negentropy init: {e}"))?;
                    let reply = neg
                        .reconcile(&msg)
                        .map_err(|e| format!("negentropy reconcile: {e}"))?;
                    SyncResponse::Reconcile { msg: reply }
                }
                Err(BuildStorageError::RangeTooLarge) => SyncResponse::RangeTooLarge,
                Err(BuildStorageError::Other(e)) => return Err(e),
            }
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

/// Initiator session over one inclusive `[min, max]` composite range.
pub struct RangeSession {
    neg: Negentropy<'static, NegentropyStorageVector>,
    rounds: usize,
    stagnant_rounds: usize,
}

impl RangeSession {
    pub fn start(
        store: &Store,
        min: SyncBound,
        max: SyncBound,
    ) -> Result<(Self, Vec<u8>), BuildStorageError> {
        Self::start_with_limit(store, min, max, MAX_SYNC_RANGE_ITEMS)
    }

    pub fn start_with_limit(
        store: &Store,
        min: SyncBound,
        max: SyncBound,
        max_items: usize,
    ) -> Result<(Self, Vec<u8>), BuildStorageError> {
        let storage = build_storage(store, min, max, max_items)?;
        let mut neg = Negentropy::owned(storage, MAX_FRAME_BYTES)
            .map_err(|e| BuildStorageError::Other(format!("negentropy init: {e}")))?;
        let initial = neg
            .initiate()
            .map_err(|e| BuildStorageError::Other(format!("negentropy initiate: {e}")))?;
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
