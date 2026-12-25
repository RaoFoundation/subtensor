//! Disk-backed, chain-gated Subtensor statement store.

pub mod negentropy;
pub mod rpc;
pub mod sync;
#[cfg(test)]
mod tests;

use codec::{Decode, DecodeAll, Encode};
use parity_db::{BTreeIterator, ColumnOptions, Db, Options};
use parking_lot::Mutex;
use sp_core::{Pair, ed25519, sr25519};
use std::{
    collections::{BinaryHeap, HashMap, HashSet},
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtensor_statement::{
    AccountId, CLOCK_SKEW_MS, Channel, Filter, Hash, HexBytes32, MAX_RECORD_SIZE, ModAction,
    RETENTION_MS, RefusalReason, SPACE_MOD_BUDGET, STATEMENT_OVERHEAD, Scope, SpaceId, Statement,
    StatementSignature, StatementSource, SubmitResult,
};
use tokio::sync::{mpsc, watch};

// parity-db columns (6 columns; BTree on index/totals columns for zero O(N) RAM index).
// Active bans and removals live in `COL_SLOTS` -> `COL_OBJECTS` so moderation never outlives its statement.
const COL_OBJECTS: u8 = 0; // Hash:  id(32) -> raw_bytes
const COL_BY_TIME: u8 = 1; // BTree: time_be(8) || id(32) -> []
const COL_BY_SCOPE: u8 = 2; // BTree: SCALE(scope) || time_be(8) || id(32) -> author(32)
const COL_BY_QUOTA: u8 = 3; // BTree: kind(1) || owner(32) || slotted(1) || time_be(8) || id(32) -> SCALE(QuotaMeta)
const COL_SLOTS: u8 = 4; // Hash:  slot_key -> time_be(8) || id(32)
const COL_TOTALS: u8 = 5; // BTree: b'A'||author -> u64; b'M'||space -> u64; meta keys
const NUM_COLS: u8 = 6;

const KEY_GLOBAL_BYTES: &[u8] = b"\x00global_bytes";
const KEY_DISK_HORIZON: &[u8] = b"\x00disk_horizon";
const KEY_ARCHIVE_CURSOR: &[u8] = b"\x00archive_cursor";

/// Default maximum disk storage on non-archive full nodes (16 GiB).
pub const DEFAULT_MAX_STORE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// Maximum statements returned per `statement_read` page.
pub const MAX_READ_LIMIT: usize = 1024;
/// Default page limit when omitted in `Filter::Scopes` or `Filter::Authors`.
pub const DEFAULT_READ_LIMIT: usize = 100;
/// Maximum total bytes returned per `statement_read` page (4 MiB).
pub const MAX_READ_BYTES: usize = 4 * 1024 * 1024;
/// Maximum total bytes returned per `statement_subscribe` initial replay page (512 KiB).
pub const MAX_SUBSCRIBE_READ_BYTES: usize = 512 * 1024;
/// Maximum index bytes scanned per `statement_read` call (8 MiB).
pub const MAX_SCAN_BYTES: usize = 8 * 1024 * 1024;
/// Maximum index entries scanned per `statement_read` call.
pub const MAX_SCAN_ENTRIES: usize = 16_384;
/// Maximum statements evicted or expired per parity-db batch.
const MAX_EVICT_BATCH: usize = 512;
/// Bounded queue capacity for the dedicated statement writer thread.
const MAX_WRITE_QUEUE: usize = 4_096;
/// Maximum in-flight background (gossip/sync) write jobs, reserving half the queue for local RPC.
const MAX_BG_WRITE_QUEUE: usize = MAX_WRITE_QUEUE / 2;
/// Maximum scopes in one `Filter::Scopes`.
pub const MAX_FILTER_SCOPES: usize = 512;
/// Maximum IDs in `Filter::Ids` or authors in `Filter::Scopes`/`Filter::Authors`.
pub const MAX_FILTER_IDS: usize = 128;
/// Per-subscriber bounded queue capacity for matching live statements.
pub const SUBSCRIBER_QUEUE_CAP: usize = 512;
/// Bounded refused-hash sync skip cache capacity and TTLs.
const MAX_REFUSED_CACHE: usize = 65_536;
const REFUSED_TTL_LONG_MS: u64 = 10 * 60_000;
const REFUSED_TTL_SHORT_MS: u64 = 60_000;
/// Bounded gossip egress channel capacity.
const MAX_RECENT_QUEUE: usize = 8_192;
/// Background convergence & expiry sweep interval.
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30);
/// Maximum distinct authors swept per 30 s background maintenance tick (incremental cursor).
const MAX_AUTHORS_PER_SWEEP: usize = 256;

type Change = (u8, Vec<u8>, Option<Vec<u8>>);

/// Store error type.
#[derive(Debug)]
pub enum Error {
    Db(String),
    Chain,
    InvalidFilter(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(msg) => write!(f, "database error: {msg}"),
            Self::Chain => write!(f, "chain state query failed"),
            Self::InvalidFilter(msg) => write!(f, "invalid filter: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn db_err(e: impl std::fmt::Display) -> Error {
    Error::Db(e.to_string())
}

/// Current wall-clock Unix time in milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Error returned by [`Chain`] when a runtime API query fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainError;

/// Chain state evaluated at a single pinned finalized block.
pub trait ChainSnapshot {
    /// Whether `author` is an active owner or moderator of a live `space` at this block.
    fn is_moderator(
        &self,
        space: &SpaceId,
        author: &AccountId,
    ) -> std::result::Result<bool, ChainError>;
    /// Whether `signer` may sign statements on behalf of `author` at this block.
    fn messaging_can_sign(
        &self,
        author: &AccountId,
        signer: &AccountId,
    ) -> std::result::Result<bool, ChainError>;
    /// In-window byte budget for `author` at this block.
    fn messaging_budget(&self, author: &AccountId) -> std::result::Result<u64, ChainError>;
    /// Whether `author` satisfies `PostRule` for a live `(space, channel_id)` at this block.
    fn messaging_can_post(
        &self,
        author: &AccountId,
        space: &SpaceId,
        channel_id: u16,
    ) -> std::result::Result<bool, ChainError>;
}

/// Chain state boundary anchored at finalized blocks.
pub trait Chain: Send + Sync {
    /// 32-byte genesis block hash.
    fn genesis(&self) -> [u8; 32];
    /// Captures the latest finalized block so all queries on the snapshot see one state.
    fn snapshot(&self) -> Box<dyn ChainSnapshot + '_>;
}

/// Statement store configuration.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Active network/sync/quota window in milliseconds (default 30 days).
    pub active_window_ms: u64,
    /// Local disk retention in milliseconds on non-archive nodes (clamped `>= active_window_ms`).
    pub retention_ms: u64,
    pub clock_skew_ms: u64,
    pub archive: bool,
    pub max_store_bytes: u64,
    pub space_mod_budget: u64,
    pub initially_caught_up: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            active_window_ms: RETENTION_MS,
            retention_ms: RETENTION_MS,
            clock_skew_ms: CLOCK_SKEW_MS,
            archive: false,
            max_store_bytes: DEFAULT_MAX_STORE_BYTES,
            space_mod_budget: SPACE_MOD_BUDGET,
            initially_caught_up: true,
        }
    }
}

/// Page returned by `statement_read` and initial `statement_subscribe` replay.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadPage {
    pub statements: Vec<sp_core::Bytes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<(u64, HexBytes32)>,
    pub truncated: bool,
}

/// Per-account quota and ingress token-bucket snapshot returned by `statement_status`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub used_bytes: u64,
    pub budget_bytes: u64,
    pub remaining_bytes: u64,
    pub token_bucket_bytes: u64,
}

/// Store capability, capacity, and optional per-account quota snapshot returned by `statement_status`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementStatus {
    pub archive: bool,
    pub retention_ms: u64,
    pub max_store_bytes: u64,
    pub global_bytes: u64,
    pub disk_horizon_ms: u64,
    pub caught_up: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountStatus>,
}

/// Indexed live subscription hub (`O(matching subscribers)` fan-out with shared payload buffers).
#[derive(Default)]
struct SubscriptionHub {
    inner: Mutex<HubInner>,
}

#[derive(Default)]
struct HubInner {
    next_id: u64,
    subs: HashMap<u64, SubscriberEntry>,
    by_scope: HashMap<Scope, HashSet<u64>>,
    by_public_author: HashMap<AccountId, HashSet<u64>>,
}

struct SubscriberEntry {
    tx: mpsc::Sender<Arc<[u8]>>,
    authors: Option<HashSet<AccountId>>,
    since: Option<u64>,
    scopes: Vec<Scope>,
    public_authors: Vec<AccountId>,
}

/// Active live statement subscription; unregisters automatically when dropped.
pub struct LiveSubscription {
    id: u64,
    rx: mpsc::Receiver<Arc<[u8]>>,
    hub: Arc<SubscriptionHub>,
}

impl LiveSubscription {
    /// Receives the next matching statement, returning `None` once closed due to lag.
    pub async fn recv(&mut self) -> Option<Arc<[u8]>> {
        self.rx.recv().await
    }

    #[cfg(test)]
    pub(crate) fn try_recv(&mut self) -> std::result::Result<Arc<[u8]>, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }
}

impl Drop for LiveSubscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.id);
    }
}

impl SubscriptionHub {
    fn register(
        self: &Arc<Self>,
        scopes: Vec<Scope>,
        public_authors: Vec<AccountId>,
        authors: Option<HashSet<AccountId>>,
        since: Option<u64>,
    ) -> LiveSubscription {
        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_CAP);
        let mut inner = self.inner.lock();
        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1);
        for &scope in &scopes {
            inner.by_scope.entry(scope).or_default().insert(id);
        }
        for &author in &public_authors {
            inner.by_public_author.entry(author).or_default().insert(id);
        }
        inner.subs.insert(
            id,
            SubscriberEntry {
                tx,
                authors,
                since,
                scopes,
                public_authors,
            },
        );
        LiveSubscription {
            id,
            rx,
            hub: self.clone(),
        }
    }

    fn remove_locked(inner: &mut HubInner, id: u64) {
        let Some(entry) = inner.subs.remove(&id) else {
            return;
        };
        for scope in entry.scopes {
            if let Some(set) = inner.by_scope.get_mut(&scope) {
                set.remove(&id);
                if set.is_empty() {
                    inner.by_scope.remove(&scope);
                }
            }
        }
        for author in entry.public_authors {
            if let Some(set) = inner.by_public_author.get_mut(&author) {
                set.remove(&id);
                if set.is_empty() {
                    inner.by_public_author.remove(&author);
                }
            }
        }
    }

    fn unsubscribe(&self, id: u64) {
        let mut inner = self.inner.lock();
        Self::remove_locked(&mut inner, id);
    }

    fn publish(&self, scope: Scope, author: AccountId, time: u64, raw: &[u8]) {
        let mut inner = self.inner.lock();
        let mut shared: Option<Arc<[u8]>> = None;
        let mut dead = Vec::new();

        let mut deliver = |ids: &HashSet<u64>, check_authors: bool| {
            for &id in ids {
                if let Some(entry) = inner.subs.get(&id)
                    && entry.since.is_none_or(|s| time >= s)
                    && (!check_authors
                        || entry
                            .authors
                            .as_ref()
                            .is_none_or(|set| set.contains(&author)))
                {
                    let buf = shared.get_or_insert_with(|| Arc::from(raw)).clone();
                    if entry.tx.try_send(buf).is_err() {
                        dead.push(id);
                    }
                }
            }
        };

        if let Some(ids) = inner.by_scope.get(&scope) {
            deliver(ids, true);
        }
        if matches!(scope, Scope::Public { .. })
            && let Some(ids) = inner.by_public_author.get(&author)
        {
            deliver(ids, false);
        }

        for id in dead {
            Self::remove_locked(&mut inner, id);
        }
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.inner.lock().subs.len()
    }
}

/// Metadata stored directly in `COL_BY_QUOTA` so maintenance and author reads never touch `COL_OBJECTS`
/// for healthy or non-matching statements.
#[derive(Clone, Debug, Encode, Decode)]
struct QuotaMeta {
    eff_size: u32,
    author: AccountId,
    signer: AccountId,
    scope: Scope,
}

#[derive(Clone, Copy)]
struct TokenBucket {
    tokens: f64,
    last_ms: u64,
}

#[derive(Default)]
struct IngressState {
    buckets: HashMap<(u8, [u8; 32]), TokenBucket>,
    refused: HashMap<Hash, u64>,
}

impl IngressState {
    fn bucket_tokens(
        &mut self,
        key: (u8, [u8; 32]),
        budget: u64,
        now: u64,
        cost: usize,
    ) -> Option<u64> {
        let cap = (budget
            .saturating_add(MAX_RECORD_SIZE as u64)
            .saturating_add(STATEMENT_OVERHEAD as u64)) as f64;
        // User accounts refill linearly over 24 h; shared per-space moderation refills over 1 h.
        let window_ms = if key.0 == b'M' {
            3_600_000.0
        } else {
            86_400_000.0
        };
        let rate_per_ms = (budget as f64) / window_ms;
        let current = match self.buckets.get(&key) {
            Some(b) => (b.tokens + (now.saturating_sub(b.last_ms) as f64) * rate_per_ms).min(cap),
            None => cap,
        };
        if cost == 0 {
            return Some(current.max(0.0) as u64);
        }
        let cost_f = cost as f64;
        if current < cost_f {
            return None;
        }
        if self.buckets.len() >= 131_072 && !self.buckets.contains_key(&key) {
            self.buckets.clear();
        }
        let next = current - cost_f;
        self.buckets.insert(
            key,
            TokenBucket {
                tokens: next,
                last_ms: now,
            },
        );
        Some(next.max(0.0) as u64)
    }

    fn record_refused(&mut self, hash: Hash, reason: RefusalReason, now: u64) {
        if self.refused.len() >= MAX_REFUSED_CACHE {
            self.refused.retain(|_, exp| *exp > now);
            if self.refused.len() >= MAX_REFUSED_CACHE {
                self.refused.clear();
            }
        }
        let ttl = match reason {
            RefusalReason::RateLimited => REFUSED_TTL_SHORT_MS,
            _ => REFUSED_TTL_LONG_MS,
        };
        self.refused.insert(hash, now.saturating_add(ttl));
    }

    fn is_refused(&self, hash: &Hash, now: u64) -> bool {
        self.refused.get(hash).is_some_and(|exp| *exp > now)
    }
}

/// Atomic mutation accumulator for `COL_OBJECTS`, indexes, slots, and byte totals.
struct Batch {
    changes: Vec<Change>,
    quota_deltas: HashMap<(u8, [u8; 32]), i64>,
    global_delta: i64,
}

impl Batch {
    fn new() -> Self {
        Self {
            changes: Vec::new(),
            quota_deltas: HashMap::new(),
            global_delta: 0,
        }
    }

    fn add_quota(&mut self, key: (u8, [u8; 32]), delta: i64) {
        let entry = self.quota_deltas.entry(key).or_insert(0);
        *entry = entry.saturating_add(delta);
    }
}

struct WriteJob {
    raw: Vec<u8>,
    source: StatementSource,
    reply: tokio::sync::oneshot::Sender<SubmitResult>,
}

/// Disk-backed statement store shared by gossip, Negentropy sync, and JSON-RPC.
pub struct Store {
    db: Db,
    config: Config,
    chain: Arc<dyn Chain>,
    writer: Mutex<()>,
    writer_tx: std::sync::OnceLock<std::sync::mpsc::SyncSender<WriteJob>>,
    bg_queued: std::sync::atomic::AtomicUsize,
    ingress: Mutex<IngressState>,
    live_hub: Arc<SubscriptionHub>,
    gossip_tx: mpsc::Sender<(Hash, Vec<u8>)>,
    gossip_rx: Mutex<Option<mpsc::Receiver<(Hash, Vec<u8>)>>>,
    caught_up_tx: watch::Sender<bool>,
    maintain_cursor: Mutex<Option<AccountId>>,
}

fn encode_time_id(time: u64, id: &Hash) -> Vec<u8> {
    let mut k = Vec::with_capacity(40);
    k.extend_from_slice(&time.to_be_bytes());
    k.extend_from_slice(id);
    k
}

fn decode_time_id(bytes: &[u8]) -> Option<(u64, Hash)> {
    let t: [u8; 8] = bytes.get(0..8)?.try_into().ok()?;
    let id: Hash = bytes.get(8..40)?.try_into().ok()?;
    Some((u64::from_be_bytes(t), id))
}

fn decode_u64_be(bytes: &[u8]) -> Option<u64> {
    bytes.try_into().ok().map(u64::from_be_bytes)
}

fn scope_index_key(scope: &Scope, time: u64, id: &Hash) -> Vec<u8> {
    let prefix = scope.encode();
    let mut k = Vec::with_capacity(prefix.len().saturating_add(40));
    k.extend_from_slice(&prefix);
    k.extend_from_slice(&time.to_be_bytes());
    k.extend_from_slice(id);
    k
}

fn quota_kind_owner(stmt: &Statement) -> (u8, [u8; 32]) {
    match stmt.body.scope {
        Scope::Moderation { space } => (b'M', space),
        Scope::Public { .. } | Scope::Private { .. } => (b'A', stmt.body.author),
    }
}

fn quota_index_key(kind: u8, owner: &[u8; 32], slotted: bool, time: u64, id: &Hash) -> Vec<u8> {
    let mut k = Vec::with_capacity(74);
    k.push(kind);
    k.extend_from_slice(owner);
    k.push(u8::from(slotted));
    k.extend_from_slice(&time.to_be_bytes());
    k.extend_from_slice(id);
    k
}

fn quota_total_key(kind: u8, owner: &[u8; 32]) -> Vec<u8> {
    let mut k = Vec::with_capacity(33);
    k.push(kind);
    k.extend_from_slice(owner);
    k
}

fn mod_slot_key(space: &SpaceId, ch: &Channel) -> Vec<u8> {
    let mut k = Vec::with_capacity(65);
    k.push(1);
    k.extend_from_slice(space);
    k.extend_from_slice(ch);
    k
}

fn slot_db_key(stmt: &Statement, ch: &Channel) -> Vec<u8> {
    match stmt.body.scope {
        Scope::Moderation { space } => mod_slot_key(&space, ch),
        Scope::Private { topic } => {
            let mut k = Vec::with_capacity(97);
            k.push(2);
            k.extend_from_slice(&stmt.body.author);
            k.extend_from_slice(&topic);
            k.extend_from_slice(ch);
            k
        }
        Scope::Public { .. } => Vec::new(),
    }
}

fn verify_statement_sig(genesis: &[u8; 32], stmt: &Statement) -> bool {
    let msg = Statement::signing_message(genesis, &stmt.body);
    match stmt.signature {
        StatementSignature::Sr25519(sig) => sr25519::Pair::verify(
            &sr25519::Signature::from_raw(sig),
            &msg,
            &sr25519::Public::from_raw(stmt.signer),
        ),
        StatementSignature::Ed25519(sig) => ed25519::Pair::verify(
            &ed25519::Signature::from_raw(sig),
            &msg,
            &ed25519::Public::from_raw(stmt.signer),
        ),
    }
}

fn dedup_limited<T: Eq + std::hash::Hash + Copy>(
    items: impl IntoIterator<Item = T>,
    max: usize,
    err: &'static str,
) -> Result<Vec<T>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        if seen.insert(item) {
            out.push(item);
        }
    }
    if out.is_empty() || out.len() > max {
        return Err(Error::InvalidFilter(err));
    }
    Ok(out)
}

/// Reverse BTree prefix cursor over `prefix || time_be(8) || id(32) -> val`.
struct PrefixCursor<'a> {
    prefix: Vec<u8>,
    iter: BTreeIterator<'a>,
}

impl<'a> PrefixCursor<'a> {
    fn open(db: &'a Db, col: u8, prefix: Vec<u8>, before: Option<(u64, Hash)>) -> Result<Self> {
        let mut iter = db.iter(col).map_err(db_err)?;
        let mut seek_key = Vec::with_capacity(prefix.len().saturating_add(40));
        seek_key.extend_from_slice(&prefix);
        match before {
            Some((bt, bid)) => {
                seek_key.extend_from_slice(&bt.to_be_bytes());
                seek_key.extend_from_slice(&bid);
            }
            None => {
                seek_key.extend_from_slice(&u64::MAX.to_be_bytes());
                seek_key.extend_from_slice(&[0xffu8; 32]);
            }
        }
        iter.seek(&seek_key).map_err(db_err)?;
        Ok(Self { prefix, iter })
    }

    fn next_prev(
        &mut self,
        since_ms: u64,
        before: Option<(u64, Hash)>,
        scanned: &mut usize,
        scanned_bytes: &mut usize,
    ) -> Result<Option<(u64, Hash, Vec<u8>)>> {
        let plen = self.prefix.len();
        let expected_len = plen.saturating_add(40);
        while let Some((k, v)) = self.iter.prev().map_err(db_err)? {
            if k.len() != expected_len || k.get(..plen) != Some(self.prefix.as_slice()) {
                return Ok(None);
            }
            let Some((t, id)) = k.get(plen..).and_then(decode_time_id) else {
                return Ok(None);
            };
            if t < since_ms {
                return Ok(None);
            }
            *scanned = scanned.saturating_add(1);
            *scanned_bytes = scanned_bytes.saturating_add(k.len().saturating_add(v.len()));
            if *scanned > MAX_SCAN_ENTRIES || *scanned_bytes > MAX_SCAN_BYTES {
                return Ok(None);
            }
            if let Some((bt, bid)) = before
                && (t, id) >= (bt, bid)
            {
                continue;
            }
            return Ok(Some((t, id, v)));
        }
        Ok(None)
    }
}

struct PageBounds {
    since: Option<u64>,
    before: Option<(u64, HexBytes32)>,
    limit: Option<u32>,
    max_bytes: usize,
}

impl Store {
    /// Opens or creates the disk-backed statement store at `path`.
    pub fn open(path: &Path, mut config: Config, chain: Arc<dyn Chain>) -> Result<Self> {
        config.retention_ms = config.retention_ms.max(config.active_window_ms);
        let mut opts = Options::with_columns(path, NUM_COLS);
        for &col in &[COL_BY_TIME, COL_BY_SCOPE, COL_BY_QUOTA, COL_TOTALS] {
            if let Some(c) = opts.columns.get_mut(col as usize) {
                *c = ColumnOptions {
                    btree_index: true,
                    ..Default::default()
                };
            }
        }
        let db = Db::open_or_create(&opts).map_err(db_err)?;
        let (caught_up_tx, _) = watch::channel(config.initially_caught_up);
        let (gossip_tx, gossip_rx) = mpsc::channel(MAX_RECENT_QUEUE);
        Ok(Self {
            db,
            config,
            chain,
            writer: Mutex::new(()),
            writer_tx: std::sync::OnceLock::new(),
            bg_queued: std::sync::atomic::AtomicUsize::new(0),
            ingress: Mutex::new(IngressState::default()),
            live_hub: Arc::new(SubscriptionHub::default()),
            gossip_tx,
            gossip_rx: Mutex::new(Some(gossip_rx)),
            caught_up_tx,
            maintain_cursor: Mutex::new(None),
        })
    }

    pub fn config(&self) -> Config {
        self.config
    }

    /// Takes the single bounded gossip egress receiver for `statement_gossip`.
    pub fn take_gossip_rx(&self) -> Option<mpsc::Receiver<(Hash, Vec<u8>)>> {
        self.gossip_rx.lock().take()
    }

    pub fn set_caught_up(&self, ready: bool) {
        self.caught_up_tx.send_replace(ready);
    }

    pub fn caught_up_receiver(&self) -> watch::Receiver<bool> {
        self.caught_up_tx.subscribe()
    }

    /// Timestamp lower bound (ms) enforced by local disk eviction (`0` when uncapped or archive).
    pub fn disk_horizon_ms(&self) -> u64 {
        if self.config.archive {
            return 0;
        }
        self.get_disk_horizon().map_or(0, |(t, _)| t)
    }

    pub fn encoded_statement(&self, id: &Hash) -> Result<Option<Vec<u8>>> {
        self.db.get(COL_OBJECTS, id).map_err(db_err)
    }

    pub fn has_statement_id(&self, id: &Hash) -> bool {
        self.db.get(COL_OBJECTS, id).ok().flatten().is_some()
    }

    pub fn should_skip_sync_hash(&self, id: &Hash, now: u64) -> bool {
        self.has_statement_id(id) || self.ingress.lock().is_refused(id, now)
    }

    pub fn record_refused_sync_hash(&self, id: Hash, reason: RefusalReason, now: u64) {
        self.ingress.lock().record_refused(id, reason, now);
    }

    fn load(&self, id: &Hash) -> Result<Option<(Statement, Vec<u8>)>> {
        let Some(raw) = self.db.get(COL_OBJECTS, id).map_err(db_err)? else {
            return Ok(None);
        };
        Ok(Statement::decode_canonical(&raw).ok().map(|s| (s, raw)))
    }

    /// Submits a raw statement on a dedicated single writer thread (never occupies Tokio's blocking pool).
    pub async fn submit_bytes_async(
        self: &Arc<Self>,
        raw: Vec<u8>,
        source: StatementSource,
    ) -> SubmitResult {
        if raw.len() > MAX_RECORD_SIZE {
            return SubmitResult::Malformed;
        }
        let is_bg = source != StatementSource::Local;
        if is_bg {
            let prev = self.bg_queued.fetch_add(1, Ordering::AcqRel);
            if prev >= MAX_BG_WRITE_QUEUE {
                self.bg_queued.fetch_sub(1, Ordering::AcqRel);
                return SubmitResult::Refused(RefusalReason::RateLimited);
            }
        }
        let tx = self.writer_tx.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<WriteJob>(MAX_WRITE_QUEUE);
            let weak = Arc::downgrade(self);
            if let Err(err) = std::thread::Builder::new()
                .name("statement-writer".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let job_is_bg = job.source != StatementSource::Local;
                        let Some(store) = weak.upgrade() else {
                            break;
                        };
                        let res =
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                store.submit_bytes(job.raw, job.source)
                            })) {
                                Ok(r) => r,
                                Err(_) => {
                                    log::error!(
                                        target: "statement-store",
                                        "Panic in statement writer thread; returning InternalError"
                                    );
                                    SubmitResult::InternalError
                                }
                            };
                        if job_is_bg {
                            store.bg_queued.fetch_sub(1, Ordering::AcqRel);
                        }
                        let _ = job.reply.send(res);
                    }
                })
            {
                log::error!(
                    target: "statement-store",
                    "Failed to spawn statement-writer thread: {err}"
                );
            }
            tx
        });
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        match tx.try_send(WriteJob {
            raw,
            source,
            reply: reply_tx,
        }) {
            Ok(()) => reply_rx.await.unwrap_or(SubmitResult::InternalError),
            Err(std::sync::mpsc::TrySendError::Full(_)) => {
                if is_bg {
                    self.bg_queued.fetch_sub(1, Ordering::AcqRel);
                }
                SubmitResult::Refused(RefusalReason::RateLimited)
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                if is_bg {
                    self.bg_queued.fetch_sub(1, Ordering::AcqRel);
                }
                log::error!(
                    target: "statement-store",
                    "Statement writer thread disconnected"
                );
                SubmitResult::InternalError
            }
        }
    }

    /// Visits up to `max_items` `(time_ms, id)` entries in the inclusive composite range
    /// `[min, max]`, stopping before reading past `max_items`. Returns `Ok(true)` if the
    /// full range fit within `max_items`, or `Ok(false)` if another matching entry exists.
    pub fn visit_time_range(
        &self,
        min: (u64, Hash),
        max: (u64, Hash),
        max_items: usize,
        mut visit: impl FnMut(u64, Hash) -> std::result::Result<(), String>,
    ) -> std::result::Result<bool, String> {
        let mut iter = self
            .db
            .iter(COL_BY_TIME)
            .map_err(|e| db_err(e).to_string())?;
        iter.seek(&encode_time_id(min.0, &min.1))
            .map_err(|e| db_err(e).to_string())?;
        let mut count = 0usize;
        while let Some((k, _)) = iter.next().map_err(|e| db_err(e).to_string())? {
            let Some((t, id)) = decode_time_id(&k) else {
                break;
            };
            if (t, id) > max {
                break;
            }
            if count >= max_items {
                return Ok(false);
            }
            visit(t, id)?;
            count = count.saturating_add(1);
        }
        Ok(true)
    }

    fn get_u64_total(&self, key: &[u8]) -> Result<u64> {
        Ok(self
            .db
            .get(COL_TOTALS, key)
            .map_err(db_err)?
            .and_then(|v| decode_u64_be(&v))
            .unwrap_or(0))
    }

    fn get_disk_horizon(&self) -> Result<(u64, Hash)> {
        Ok(self
            .db
            .get(COL_TOTALS, KEY_DISK_HORIZON)
            .map_err(db_err)?
            .and_then(|v| decode_time_id(&v))
            .unwrap_or((0, [0u8; 32])))
    }

    fn quota_cutoff_ms(&self) -> Result<u64> {
        self.get_u64_total(KEY_ARCHIVE_CURSOR)
    }

    fn has_mod_action(&self, space: &SpaceId, expected: ModAction) -> Result<bool> {
        let sk = mod_slot_key(space, &expected.expected_channel());
        let Some(slot_val) = self.db.get(COL_SLOTS, &sk).map_err(db_err)? else {
            return Ok(false);
        };
        let Some((_, id)) = decode_time_id(&slot_val) else {
            return Ok(false);
        };
        let Some((stmt, _)) = self.load(&id)? else {
            return Ok(false);
        };
        Ok(ModAction::decode_canonical(&stmt.body.data) == Some(expected))
    }

    fn is_removed(&self, space: &SpaceId, target: &Hash) -> Result<bool> {
        self.has_mod_action(space, ModAction::Remove { target: *target })
    }

    fn is_banned(&self, space: &SpaceId, author: &AccountId) -> Result<bool> {
        self.has_mod_action(
            space,
            ModAction::Ban {
                account: *author,
                active: true,
            },
        )
    }

    fn queue_delete(
        &self,
        id: &Hash,
        stmt: &Statement,
        raw_len: usize,
        quota_cutoff_ms: u64,
        clear_slot: bool,
        batch: &mut Batch,
    ) -> Result<()> {
        let eff = Statement::effective_size(raw_len) as i64;
        batch.global_delta = batch.global_delta.saturating_sub(eff);
        let (qkind, qowner) = quota_kind_owner(stmt);
        if stmt.body.time >= quota_cutoff_ms {
            batch.add_quota((qkind, qowner), eff.saturating_neg());
        }
        batch.changes.push((COL_OBJECTS, id.to_vec(), None));
        batch
            .changes
            .push((COL_BY_TIME, encode_time_id(stmt.body.time, id), None));
        batch.changes.push((
            COL_BY_SCOPE,
            scope_index_key(&stmt.body.scope, stmt.body.time, id),
            None,
        ));
        batch.changes.push((
            COL_BY_QUOTA,
            quota_index_key(
                qkind,
                &qowner,
                stmt.body.channel.is_some(),
                stmt.body.time,
                id,
            ),
            None,
        ));
        if clear_slot && let Some(ch) = stmt.body.channel {
            let sk = slot_db_key(stmt, &ch);
            if let Some(cur) = self.db.get(COL_SLOTS, &sk).map_err(db_err)?
                && decode_time_id(&cur).is_some_and(|(_, cur_id)| cur_id == *id)
            {
                batch.changes.push((COL_SLOTS, sk, None));
            }
        }
        Ok(())
    }

    /// Submits canonical encoded bytes at the current wall-clock time.
    pub fn submit_bytes(&self, raw: Vec<u8>, source: StatementSource) -> SubmitResult {
        self.submit_bytes_at(raw, source, now_ms())
    }

    /// Deterministic admission entry point accepting explicit `now` (Unix ms) for testing.
    pub fn submit_bytes_at(&self, raw: Vec<u8>, source: StatementSource, now: u64) -> SubmitResult {
        match self.submit_bytes_inner(raw, source, now) {
            Ok(res) => res,
            Err(err) => {
                log::warn!(target: "statement-store", "Statement admission storage error: {err}");
                SubmitResult::InternalError
            }
        }
    }

    fn submit_bytes_inner(
        &self,
        raw: Vec<u8>,
        source: StatementSource,
        now: u64,
    ) -> Result<SubmitResult> {
        if raw.len() > MAX_RECORD_SIZE {
            return Ok(SubmitResult::Malformed);
        }
        let id = Statement::hash_encoded(&raw);

        // 1. Fast duplicate check BEFORE decoding or signature verification.
        if self.db.get(COL_OBJECTS, &id).map_err(db_err)?.is_some() {
            return Ok(SubmitResult::Known);
        }

        // 2. Canonical decode, size bounds, scope/channel pairing, and signature.
        let Ok(stmt) = Statement::decode_canonical(&raw) else {
            return Ok(SubmitResult::Malformed);
        };
        let mod_action = match stmt.body.scope {
            Scope::Moderation { .. } => {
                let Some(action) = ModAction::decode_canonical(&stmt.body.data) else {
                    return Ok(SubmitResult::Malformed);
                };
                if stmt.body.channel != Some(action.expected_channel()) {
                    return Ok(SubmitResult::Malformed);
                }
                Some(action)
            }
            _ => None,
        };
        if !verify_statement_sig(&self.chain.genesis(), &stmt) {
            return Ok(SubmitResult::Malformed);
        }

        // 3. Time bounds (30-day active ingest window everywhere; local requires |t - now| <= 60 s).
        let min_time_ms = match source {
            StatementSource::Local => now.saturating_sub(self.config.clock_skew_ms),
            StatementSource::Network | StatementSource::Sync => {
                now.saturating_sub(self.config.active_window_ms)
            }
        };
        if stmt.body.time < min_time_ms
            || stmt.body.time > now.saturating_add(self.config.clock_skew_ms)
        {
            return Ok(SubmitResult::Refused(RefusalReason::OutOfWindow));
        }

        // 4. Signer and scope authority checks pinned to one finalized block (outside writer lock).
        let chain = self.chain.snapshot();
        let can_sign = match chain.messaging_can_sign(&stmt.body.author, &stmt.signer) {
            Ok(v) => v,
            Err(_) => return Ok(SubmitResult::InternalError),
        };
        if !can_sign {
            return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
        }
        let (qkind, qowner, budget, is_mod) = match stmt.body.scope {
            Scope::Public { space, channel_id } => {
                match chain.messaging_can_post(&stmt.body.author, &space, channel_id) {
                    Ok(true) => {}
                    Ok(false) => return Ok(SubmitResult::Refused(RefusalReason::Unauthorized)),
                    Err(_) => return Ok(SubmitResult::InternalError),
                }
                let b = match chain.messaging_budget(&stmt.body.author) {
                    Ok(v) => v,
                    Err(_) => return Ok(SubmitResult::InternalError),
                };
                if b == 0 {
                    return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
                }
                let is_mod = match chain.is_moderator(&space, &stmt.body.author) {
                    Ok(v) => v,
                    Err(_) => return Ok(SubmitResult::InternalError),
                };
                (b'A', stmt.body.author, b, is_mod)
            }
            Scope::Moderation { space } => {
                match chain.is_moderator(&space, &stmt.body.author) {
                    Ok(true) => {}
                    Ok(false) => return Ok(SubmitResult::Refused(RefusalReason::Unauthorized)),
                    Err(_) => return Ok(SubmitResult::InternalError),
                }
                (b'M', space, self.config.space_mod_budget, true)
            }
            Scope::Private { .. } => {
                let b = match chain.messaging_budget(&stmt.body.author) {
                    Ok(v) => v,
                    Err(_) => return Ok(SubmitResult::InternalError),
                };
                if b == 0 {
                    return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
                }
                (b'A', stmt.body.author, b, false)
            }
        };

        let eff_size = Statement::effective_size(raw.len());

        // 5. Serialized DB checks & mutation under single writer lock.
        let guard = self.writer.lock();
        if self.db.get(COL_OBJECTS, &id).map_err(db_err)?.is_some() {
            return Ok(SubmitResult::Known);
        }
        if !self.config.archive && (stmt.body.time, id) <= self.get_disk_horizon()? {
            return Ok(SubmitResult::Refused(RefusalReason::OutOfWindow));
        }
        if let Scope::Public { space, .. } = stmt.body.scope {
            if !is_mod && self.is_banned(&space, &stmt.body.author)? {
                return Ok(SubmitResult::Refused(RefusalReason::Banned));
            }
            if self.is_removed(&space, &id)? {
                return Ok(SubmitResult::Refused(RefusalReason::Removed));
            }
        }

        let quota_cutoff_ms = self.quota_cutoff_ms()?;
        let mut batch = Batch::new();

        // 5a. Slot replacement check (strictly greater `(time, hash)` wins).
        let mut superseded_id: Option<Hash> = None;
        if let Some(ch) = stmt.body.channel {
            let sk = slot_db_key(&stmt, &ch);
            if let Some(existing) = self.db.get(COL_SLOTS, &sk).map_err(db_err)?
                && let Some((old_time, old_id)) = decode_time_id(&existing)
            {
                if (old_time, old_id) >= (stmt.body.time, id) {
                    return Ok(SubmitResult::Refused(RefusalReason::Superseded));
                }
                if let Some((old_stmt, old_raw)) = self.load(&old_id)? {
                    superseded_id = Some(old_id);
                    self.queue_delete(
                        &old_id,
                        &old_stmt,
                        old_raw.len(),
                        quota_cutoff_ms,
                        false,
                        &mut batch,
                    )?;
                }
            }
            batch
                .changes
                .push((COL_SLOTS, sk, Some(encode_time_id(stmt.body.time, &id))));
        }

        // 5b. O(evicted) per-author / per-space quota check equivalent to `bytes_before < budget`.
        let cur_total = self.get_u64_total(&quota_total_key(qkind, &qowner))?;
        let superseded_delta = batch
            .quota_deltas
            .get(&(qkind, qowner))
            .copied()
            .unwrap_or(0);
        let mut projected = cur_total
            .saturating_add_signed(superseded_delta)
            .saturating_add(eff_size as u64);

        let new_slotted = stmt.body.channel.is_some();
        let new_order = (u8::from(new_slotted), stmt.body.time, id);
        let mut new_checked = false;
        let mut to_evict: Vec<Hash> = Vec::new();

        if projected > budget {
            let mut stop = false;
            for &slotted_flag in &[0u8, 1u8] {
                if stop {
                    break;
                }
                let mut iter = self.db.iter(COL_BY_QUOTA).map_err(db_err)?;
                iter.seek(&quota_index_key(
                    qkind,
                    &qowner,
                    slotted_flag == 1,
                    quota_cutoff_ms,
                    &[0u8; 32],
                ))
                .map_err(db_err)?;
                while let Some((k, v)) = iter.next().map_err(db_err)? {
                    if k.len() != 74
                        || k.first() != Some(&qkind)
                        || k.get(1..33) != Some(qowner.as_slice())
                        || k.get(33) != Some(&slotted_flag)
                    {
                        break;
                    }
                    let (Some((t, ev_id)), Ok(meta)) = (
                        k.get(34..74).and_then(decode_time_id),
                        QuotaMeta::decode_all(&mut v.as_slice()),
                    ) else {
                        break;
                    };
                    if Some(ev_id) == superseded_id {
                        continue;
                    }
                    if !new_checked && new_order < (slotted_flag, t, ev_id) {
                        new_checked = true;
                        if projected.saturating_sub(eff_size as u64) >= budget {
                            return Ok(SubmitResult::Refused(RefusalReason::BudgetExceeded));
                        }
                        stop = true;
                        break;
                    }
                    if projected.saturating_sub(u64::from(meta.eff_size)) < budget {
                        stop = true;
                        break;
                    }
                    projected = projected.saturating_sub(u64::from(meta.eff_size));
                    to_evict.push(ev_id);
                }
            }
            if !stop && !new_checked && projected.saturating_sub(eff_size as u64) >= budget {
                return Ok(SubmitResult::Refused(RefusalReason::BudgetExceeded));
            }
        }

        // 5c. Local ingress token bucket charged only on genuinely admitted statements.
        if self
            .ingress
            .lock()
            .bucket_tokens((qkind, qowner), budget, now, eff_size)
            .is_none()
        {
            return Ok(SubmitResult::Refused(RefusalReason::RateLimited));
        }

        for ev_id in to_evict {
            if let Some((ev_stmt, ev_raw)) = self.load(&ev_id)? {
                self.queue_delete(
                    &ev_id,
                    &ev_stmt,
                    ev_raw.len(),
                    quota_cutoff_ms,
                    true,
                    &mut batch,
                )?;
            }
        }

        // 5d. Insert new statement into primary & index columns.
        let meta = QuotaMeta {
            eff_size: eff_size as u32,
            author: stmt.body.author,
            signer: stmt.signer,
            scope: stmt.body.scope,
        };
        batch
            .changes
            .push((COL_OBJECTS, id.to_vec(), Some(raw.clone())));
        batch.changes.push((
            COL_BY_TIME,
            encode_time_id(stmt.body.time, &id),
            Some(Vec::new()),
        ));
        batch.changes.push((
            COL_BY_SCOPE,
            scope_index_key(&stmt.body.scope, stmt.body.time, &id),
            Some(stmt.body.author.to_vec()),
        ));
        batch.changes.push((
            COL_BY_QUOTA,
            quota_index_key(qkind, &qowner, new_slotted, stmt.body.time, &id),
            Some(meta.encode()),
        ));
        if stmt.body.time >= quota_cutoff_ms {
            batch.add_quota((qkind, qowner), eff_size as i64);
        }
        batch.global_delta = batch.global_delta.saturating_add(eff_size as i64);

        // 5e. Delete matching local public target on `Remove`.
        if let (Scope::Moderation { space }, Some(ModAction::Remove { target })) =
            (stmt.body.scope, mod_action)
            && let Some((t_stmt, t_raw)) = self.load(&target)?
            && matches!(t_stmt.body.scope, Scope::Public { space: sp, .. } if sp == space)
        {
            self.queue_delete(
                &target,
                &t_stmt,
                t_raw.len(),
                quota_cutoff_ms,
                true,
                &mut batch,
            )?;
        }

        let mut next_global = self.commit_batch(batch)?;

        // 6. Global disk cap (non-archive): evict oldest `(time, id)` and advance `disk_horizon`.
        if !self.config.archive
            && next_global > self.config.max_store_bytes
            && let Err(err) = self.evict_oldest_while(&mut next_global, true, |_, gb| {
                gb > self.config.max_store_bytes
            })
        {
            log::warn!(target: "statement-store", "Global disk cap enforcement failed: {err}");
        }

        drop(guard);

        // 7. Fan out to matching live subscribers & enqueue for live gossip (skip gossip on sync).
        self.live_hub
            .publish(stmt.body.scope, stmt.body.author, stmt.body.time, &raw);
        if source != StatementSource::Sync {
            let _ = self.gossip_tx.try_send((id, raw));
        }
        Ok(SubmitResult::New)
    }

    /// Evicts oldest entries from `COL_BY_TIME` in bounded batches while `should_evict(time_ms, global_bytes)` holds.
    fn evict_oldest_while(
        &self,
        global_bytes: &mut u64,
        update_horizon: bool,
        should_evict: impl Fn(u64, u64) -> bool,
    ) -> Result<()> {
        let archive_cursor = self.get_u64_total(KEY_ARCHIVE_CURSOR)?;
        let mut horizon = if update_horizon {
            Some(self.get_disk_horizon()?)
        } else {
            None
        };
        loop {
            let mut batch = Batch::new();
            let mut count = 0usize;
            {
                let mut iter = self.db.iter(COL_BY_TIME).map_err(db_err)?;
                iter.seek_to_first().map_err(db_err)?;
                while count < MAX_EVICT_BATCH
                    && let Some((k, _)) = iter.next().map_err(db_err)?
                {
                    let Some((t, id)) = decode_time_id(&k) else {
                        break;
                    };
                    if !should_evict(t, *global_bytes) {
                        break;
                    }
                    if let Some((stmt, raw)) = self.load(&id)? {
                        let eff = Statement::effective_size(raw.len()) as u64;
                        self.queue_delete(&id, &stmt, raw.len(), archive_cursor, true, &mut batch)?;
                        *global_bytes = global_bytes.saturating_sub(eff);
                        if let Some(ref mut h) = horizon
                            && (t, id) > *h
                        {
                            *h = (t, id);
                        }
                    } else {
                        batch.changes.push((COL_BY_TIME, k, None));
                    }
                    count = count.saturating_add(1);
                }
            }
            if count == 0 {
                break;
            }
            if let Some((ht, hid)) = horizon {
                batch.changes.push((
                    COL_TOTALS,
                    KEY_DISK_HORIZON.to_vec(),
                    Some(encode_time_id(ht, &hid)),
                ));
            }
            *global_bytes = self.commit_batch(batch)?;
            if count < MAX_EVICT_BATCH {
                break;
            }
        }
        Ok(())
    }

    /// Store capacity, retention/archive mode, sync state, and optional per-account quota snapshot.
    pub fn status(&self, account: Option<AccountId>) -> Result<StatementStatus> {
        let global_bytes = self.get_u64_total(KEY_GLOBAL_BYTES)?;
        let account_status = match account {
            Some(acc) => {
                let used_bytes = self.get_u64_total(&quota_total_key(b'A', &acc))?;
                let budget_bytes = self
                    .chain
                    .snapshot()
                    .messaging_budget(&acc)
                    .map_err(|_| Error::Chain)?;
                let token_bucket_bytes = self
                    .ingress
                    .lock()
                    .bucket_tokens((b'A', acc), budget_bytes, now_ms(), 0)
                    .unwrap_or(0);
                Some(AccountStatus {
                    used_bytes,
                    budget_bytes,
                    remaining_bytes: budget_bytes.saturating_sub(used_bytes),
                    token_bucket_bytes,
                })
            }
            None => None,
        };
        Ok(StatementStatus {
            archive: self.config.archive,
            retention_ms: self.config.retention_ms,
            max_store_bytes: self.config.max_store_bytes,
            global_bytes,
            disk_horizon_ms: self.disk_horizon_ms(),
            caught_up: *self.caught_up_tx.borrow(),
            account: account_status,
        })
    }

    /// Unified newest-first heap-merge pager over `col` prefixes.
    fn merge_prefixes(
        &self,
        col: u8,
        prefixes: Vec<Vec<u8>>,
        bounds: PageBounds,
        mut accept: impl FnMut(usize, &Hash, &[u8]) -> Result<bool>,
    ) -> Result<ReadPage> {
        let cap = bounds
            .limit
            .map(|l| (l as usize).clamp(1, MAX_READ_LIMIT))
            .unwrap_or(DEFAULT_READ_LIMIT);
        let since_ms = bounds.since.unwrap_or(0);
        let before_cursor = bounds.before.map(|(t, h)| (t, h.0));
        let max_bytes = bounds.max_bytes;

        let mut scanned = 0usize;
        let mut scanned_bytes = 0usize;
        let mut last_scanned: Option<(u64, HexBytes32)> = None;
        let mut cursors: Vec<PrefixCursor<'_>> = Vec::with_capacity(prefixes.len());
        let mut heap: BinaryHeap<(u64, Hash, usize, Vec<u8>)> =
            BinaryHeap::with_capacity(prefixes.len());

        for (idx, prefix) in prefixes.into_iter().enumerate() {
            let mut cursor = PrefixCursor::open(&self.db, col, prefix, before_cursor)?;
            if let Some((t, id, val)) =
                cursor.next_prev(since_ms, before_cursor, &mut scanned, &mut scanned_bytes)?
            {
                heap.push((t, id, idx, val));
            }
            cursors.push(cursor);
        }

        let mut statements = Vec::new();
        let mut total_bytes = 0usize;
        let mut truncated = false;

        while let Some((t, id, idx, val)) = heap.pop() {
            if scanned > MAX_SCAN_ENTRIES || scanned_bytes > MAX_SCAN_BYTES {
                truncated = true;
                break;
            }
            let advance = |cursors: &mut [PrefixCursor<'_>],
                           heap: &mut BinaryHeap<(u64, Hash, usize, Vec<u8>)>,
                           scanned: &mut usize,
                           scanned_bytes: &mut usize|
             -> Result<()> {
                if let Some(c) = cursors.get_mut(idx)
                    && let Some((nt, nid, nval)) =
                        c.next_prev(since_ms, before_cursor, scanned, scanned_bytes)?
                {
                    heap.push((nt, nid, idx, nval));
                }
                Ok(())
            };

            if !accept(idx, &id, &val)? {
                last_scanned = Some((t, HexBytes32(id)));
                advance(&mut cursors, &mut heap, &mut scanned, &mut scanned_bytes)?;
                continue;
            }
            if statements.len() >= cap {
                truncated = true;
                break;
            }
            let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
                last_scanned = Some((t, HexBytes32(id)));
                advance(&mut cursors, &mut heap, &mut scanned, &mut scanned_bytes)?;
                continue;
            };
            if !statements.is_empty() && total_bytes.saturating_add(raw.len()) > max_bytes {
                truncated = true;
                break;
            }
            total_bytes = total_bytes.saturating_add(raw.len());
            statements.push(sp_core::Bytes::from(raw));
            last_scanned = Some((t, HexBytes32(id)));
            advance(&mut cursors, &mut heap, &mut scanned, &mut scanned_bytes)?;
        }

        if scanned > MAX_SCAN_ENTRIES || scanned_bytes > MAX_SCAN_BYTES {
            truncated = true;
        }

        Ok(ReadPage {
            statements,
            next_cursor: truncated.then_some(last_scanned).flatten(),
            truncated,
        })
    }

    fn is_public_visible(
        &self,
        chain: &dyn ChainSnapshot,
        space: &SpaceId,
        author: &AccountId,
    ) -> Result<bool> {
        Ok(chain
            .is_moderator(space, author)
            .map_err(|_| Error::Chain)?
            || !self.is_banned(space, author)?)
    }

    /// Cursor-paginated newest-first read (bounded by `MAX_READ_LIMIT`, `MAX_READ_BYTES`, `MAX_SCAN_ENTRIES`, `MAX_SCAN_BYTES`).
    pub fn read(&self, filter: &Filter) -> Result<ReadPage> {
        self.read_with_max_bytes(filter, MAX_READ_BYTES)
    }

    fn read_with_max_bytes(&self, filter: &Filter, max_bytes: usize) -> Result<ReadPage> {
        match filter {
            Filter::Ids { ids } => {
                if ids.is_empty() || ids.len() > MAX_FILTER_IDS {
                    return Err(Error::InvalidFilter("ids must contain 1..=128 entries"));
                }
                let chain = self.chain.snapshot();
                let mut out = Vec::new();
                let mut total_bytes = 0usize;
                let mut truncated = false;
                for h in ids {
                    let Some(raw) = self.db.get(COL_OBJECTS, &h.0).map_err(db_err)? else {
                        continue;
                    };
                    if !out.is_empty() && total_bytes.saturating_add(raw.len()) > max_bytes {
                        truncated = true;
                        break;
                    }
                    if let Ok(stmt) = Statement::decode_canonical(&raw)
                        && let Scope::Public { space, .. } = stmt.body.scope
                        && !self.is_public_visible(&*chain, &space, &stmt.body.author)?
                    {
                        continue;
                    }
                    total_bytes = total_bytes.saturating_add(raw.len());
                    out.push(sp_core::Bytes::from(raw));
                }
                Ok(ReadPage {
                    statements: out,
                    next_cursor: None,
                    truncated,
                })
            }
            Filter::Authors {
                authors,
                since,
                before,
                limit,
            } => {
                let unique = dedup_limited(
                    authors.iter().map(|h| h.0),
                    MAX_FILTER_IDS,
                    "authors must contain 1..=128 entries",
                )?;
                let chain = self.chain.snapshot();
                // Public statements are never slotted, so scan only `b'A' || author || 0u8`.
                let prefixes: Vec<Vec<u8>> = unique
                    .iter()
                    .map(|a| {
                        let mut p = Vec::with_capacity(34);
                        p.push(b'A');
                        p.extend_from_slice(a);
                        p.push(0);
                        p
                    })
                    .collect();
                self.merge_prefixes(
                    COL_BY_QUOTA,
                    prefixes,
                    PageBounds {
                        since: *since,
                        before: *before,
                        limit: *limit,
                        max_bytes,
                    },
                    |_, _, val| {
                        let Ok(meta) = QuotaMeta::decode_all(&mut &*val) else {
                            return Ok(false);
                        };
                        match meta.scope {
                            Scope::Public { space, .. } => {
                                self.is_public_visible(&*chain, &space, &meta.author)
                            }
                            Scope::Private { .. } | Scope::Moderation { .. } => Ok(false),
                        }
                    },
                )
            }
            Filter::Scopes {
                scopes,
                authors,
                since,
                before,
                limit,
            } => {
                let unique_scopes = dedup_limited(
                    scopes.iter().copied(),
                    MAX_FILTER_SCOPES,
                    "scopes must contain 1..=512 entries",
                )?;
                let author_set: Option<HashSet<AccountId>> = match authors {
                    Some(list) => Some(
                        dedup_limited(
                            list.iter().map(|h| h.0),
                            MAX_FILTER_IDS,
                            "authors must contain 1..=128 entries",
                        )?
                        .into_iter()
                        .collect(),
                    ),
                    None => None,
                };
                let chain = self.chain.snapshot();
                let prefixes: Vec<Vec<u8>> = unique_scopes.iter().map(Encode::encode).collect();
                self.merge_prefixes(
                    COL_BY_SCOPE,
                    prefixes,
                    PageBounds {
                        since: *since,
                        before: *before,
                        limit: *limit,
                        max_bytes,
                    },
                    |idx, _, val| {
                        let Ok(author) = AccountId::try_from(val) else {
                            return Ok(false);
                        };
                        if author_set
                            .as_ref()
                            .is_some_and(|set| !set.contains(&author))
                        {
                            return Ok(false);
                        }
                        if let Some(Scope::Public { space, .. }) = unique_scopes.get(idx) {
                            return self.is_public_visible(&*chain, space, &author);
                        }
                        Ok(true)
                    },
                )
            }
        }
    }

    /// Validates a subscribe filter and returns its indexed key count.
    pub fn validate_subscribe_filter(filter: &Filter) -> Result<usize> {
        match filter {
            Filter::Scopes {
                scopes, authors, ..
            } => {
                let unique = dedup_limited(
                    scopes.iter().copied(),
                    MAX_FILTER_SCOPES,
                    "scopes must contain 1..=512 entries",
                )?;
                if let Some(list) = authors {
                    let _ = dedup_limited(
                        list.iter().map(|h| h.0),
                        MAX_FILTER_IDS,
                        "authors must contain 1..=128 entries",
                    )?;
                }
                Ok(unique.len())
            }
            Filter::Authors { authors, .. } => Ok(dedup_limited(
                authors.iter().map(|h| h.0),
                MAX_FILTER_IDS,
                "authors must contain 1..=128 entries",
            )?
            .len()),
            Filter::Ids { .. } => Err(Error::InvalidFilter(
                "statement_subscribe requires a Scopes or Authors filter",
            )),
        }
    }

    /// Registers in the live hub BEFORE reading the bounded replay page (prevents gaps).
    pub fn subscribe(&self, filter: &Filter) -> Result<(ReadPage, LiveSubscription)> {
        let sub = match filter {
            Filter::Scopes {
                scopes,
                authors,
                since,
                ..
            } => {
                let unique = dedup_limited(
                    scopes.iter().copied(),
                    MAX_FILTER_SCOPES,
                    "scopes must contain 1..=512 entries",
                )?;
                let set = match authors {
                    Some(list) => Some(
                        dedup_limited(
                            list.iter().map(|h| h.0),
                            MAX_FILTER_IDS,
                            "authors must contain 1..=128 entries",
                        )?
                        .into_iter()
                        .collect(),
                    ),
                    None => None,
                };
                self.live_hub.register(unique, Vec::new(), set, *since)
            }
            Filter::Authors { authors, since, .. } => {
                let unique = dedup_limited(
                    authors.iter().map(|h| h.0),
                    MAX_FILTER_IDS,
                    "authors must contain 1..=128 entries",
                )?;
                self.live_hub.register(Vec::new(), unique, None, *since)
            }
            Filter::Ids { .. } => {
                return Err(Error::InvalidFilter(
                    "statement_subscribe requires a Scopes or Authors filter",
                ));
            }
        };
        let page = self.read_with_max_bytes(filter, MAX_SUBSCRIBE_READ_BYTES)?;
        Ok((page, sub))
    }

    /// Incremental background sweep (sweeps up to `MAX_AUTHORS_PER_SWEEP` authors per 30 s tick).
    pub fn maintain(&self) -> Result<()> {
        self.maintain_inner(now_ms(), Some(MAX_AUTHORS_PER_SWEEP))
    }

    /// Full deterministic maintenance sweep (used in tests).
    pub fn maintain_at(&self, now: u64) -> Result<()> {
        self.maintain_inner(now, None)
    }

    fn maintain_inner(&self, now: u64, max_authors: Option<usize>) -> Result<()> {
        let active_start_ms = now.saturating_sub(self.config.active_window_ms);
        let retain_start_ms = now.saturating_sub(self.config.retention_ms);

        // 1. Age statements past the active window out of active quotas, and on non-archive
        // nodes delete entries older than local retention (releasing writer lock between chunks).
        self.sweep_expiry(active_start_ms, retain_start_ms)?;

        // Archive nodes preserve all admitted history on disk regardless of later subnet
        // dissolution, channel removal, proxy rotation, or unstaking (explicit `Remove` still
        // deletes on admission and retains its tombstone).
        if self.config.archive {
            return Ok(());
        }

        // 2. Collect next batch of distinct authors from `COL_TOTALS` using incremental cursor.
        let authors = self.next_author_batch(max_authors)?;

        // 3. Evaluate each author strictly from `COL_BY_QUOTA` metadata (zero `COL_OBJECTS` reads
        // on healthy statements); acquire writer lock only when deletions or trimming are needed.
        for author in authors {
            let chain = self.chain.snapshot();
            let Ok(budget) = chain.messaging_budget(&author) else {
                continue;
            };
            let to_delete = self.plan_author_deletions(&*chain, &author, budget)?;
            if !to_delete.is_empty() {
                let _guard = self.writer.lock();
                self.delete_ids_locked(&to_delete)?;
            }
        }

        // 4. Moderation convergence from `COL_BY_QUOTA` metadata; lock only when deletions exist.
        let mod_deletes = self.plan_moderation_deletions()?;
        if !mod_deletes.is_empty() {
            let _guard = self.writer.lock();
            self.delete_ids_locked(&mod_deletes)?;
        }

        Ok(())
    }

    fn next_author_batch(&self, max_authors: Option<usize>) -> Result<Vec<AccountId>> {
        let start_after = if max_authors.is_some() {
            *self.maintain_cursor.lock()
        } else {
            None
        };
        let mut authors = Vec::new();
        let mut iter = self.db.iter(COL_TOTALS).map_err(db_err)?;
        let seek_key = match start_after {
            Some(a) => quota_total_key(b'A', &a),
            None => vec![b'A'],
        };
        iter.seek(&seek_key).map_err(db_err)?;
        let mut hit_cap = false;
        while let Some((k, _)) = iter.next().map_err(db_err)? {
            if k.first() != Some(&b'A') {
                break;
            }
            let Some(Ok(a)) = k.get(1..33).map(AccountId::try_from) else {
                continue;
            };
            if start_after == Some(a) {
                continue;
            }
            authors.push(a);
            if max_authors.is_some_and(|cap| authors.len() >= cap) {
                hit_cap = true;
                break;
            }
        }
        if max_authors.is_some() {
            *self.maintain_cursor.lock() = if hit_cap {
                authors.last().copied()
            } else {
                None
            };
        }
        Ok(authors)
    }

    fn sweep_expiry(&self, active_start_ms: u64, retain_start_ms: u64) -> Result<()> {
        if self.config.archive || self.config.retention_ms > self.config.active_window_ms {
            self.advance_quota_cursor(active_start_ms)?;
        }
        if !self.config.archive {
            self.delete_expired(retain_start_ms)?;
        }
        Ok(())
    }

    fn delete_expired(&self, retain_start_ms: u64) -> Result<()> {
        loop {
            let _guard = self.writer.lock();
            let archive_cursor = self.quota_cutoff_ms()?;
            let mut batch = Batch::new();
            let mut count = 0usize;
            {
                let mut iter = self.db.iter(COL_BY_TIME).map_err(db_err)?;
                iter.seek_to_first().map_err(db_err)?;
                while count < MAX_EVICT_BATCH
                    && let Some((k, _)) = iter.next().map_err(db_err)?
                {
                    let Some((t, id)) = decode_time_id(&k) else {
                        break;
                    };
                    if t >= retain_start_ms {
                        break;
                    }
                    if let Some((stmt, raw)) = self.load(&id)? {
                        self.queue_delete(&id, &stmt, raw.len(), archive_cursor, true, &mut batch)?;
                    } else {
                        batch.changes.push((COL_BY_TIME, k, None));
                    }
                    count = count.saturating_add(1);
                }
            }
            if count == 0 {
                break;
            }
            let _ = self.commit_batch(batch)?;
            if count < MAX_EVICT_BATCH {
                break;
            }
        }
        Ok(())
    }

    /// Ages statements older than `active_start_ms` out of active quotas without deleting them.
    fn advance_quota_cursor(&self, active_start_ms: u64) -> Result<()> {
        let mut seek_key = {
            let _guard = self.writer.lock();
            let cursor = self.get_u64_total(KEY_ARCHIVE_CURSOR)?;
            if active_start_ms <= cursor {
                return Ok(());
            }
            encode_time_id(cursor, &[0u8; 32])
        };
        loop {
            let _guard = self.writer.lock();
            let mut cursor = self.get_u64_total(KEY_ARCHIVE_CURSOR)?;
            if active_start_ms <= cursor {
                break;
            }
            let mut batch = Batch::new();
            let mut count = 0usize;
            let mut next_seek: Option<Vec<u8>> = None;
            {
                let mut iter = self.db.iter(COL_BY_TIME).map_err(db_err)?;
                iter.seek(&seek_key).map_err(db_err)?;
                while count < MAX_EVICT_BATCH
                    && let Some((k, _)) = iter.next().map_err(db_err)?
                {
                    let Some((t, id)) = decode_time_id(&k) else {
                        break;
                    };
                    if t >= active_start_ms {
                        break;
                    }
                    if let Some((stmt, raw)) = self.load(&id)? {
                        let eff = Statement::effective_size(raw.len()) as i64;
                        batch.add_quota(quota_kind_owner(&stmt), eff.saturating_neg());
                    }
                    cursor = t;
                    let mut after = k;
                    after.push(0);
                    next_seek = Some(after);
                    count = count.saturating_add(1);
                }
            }
            let done = count < MAX_EVICT_BATCH;
            let new_cursor = if done { active_start_ms } else { cursor };
            batch.changes.push((
                COL_TOTALS,
                KEY_ARCHIVE_CURSOR.to_vec(),
                Some(new_cursor.to_be_bytes().to_vec()),
            ));
            let _ = self.commit_batch(batch)?;
            if done {
                break;
            }
            if let Some(sk) = next_seek {
                seek_key = sk;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn plan_author_deletions(
        &self,
        chain: &dyn ChainSnapshot,
        author: &AccountId,
        budget: u64,
    ) -> Result<Vec<Hash>> {
        let quota_cutoff_ms = self.quota_cutoff_ms()?;
        let mut to_delete = Vec::new();
        let mut kept: Vec<(Hash, u64)> = Vec::new();
        let mut total: u64 = 0;

        for &slotted_flag in &[0u8, 1u8] {
            let mut iter = self.db.iter(COL_BY_QUOTA).map_err(db_err)?;
            iter.seek(&quota_index_key(
                b'A',
                author,
                slotted_flag == 1,
                quota_cutoff_ms,
                &[0; 32],
            ))
            .map_err(db_err)?;
            while let Some((k, v)) = iter.next().map_err(db_err)? {
                if k.len() != 74
                    || k.first() != Some(&b'A')
                    || k.get(1..33) != Some(author.as_slice())
                    || k.get(33) != Some(&slotted_flag)
                {
                    break;
                }
                let (Some((_, id)), Ok(meta)) = (
                    k.get(34..74).and_then(decode_time_id),
                    QuotaMeta::decode_all(&mut v.as_slice()),
                ) else {
                    break;
                };
                let mut drop_it =
                    budget == 0 || chain.messaging_can_sign(author, &meta.signer) == Ok(false);
                if !drop_it
                    && let Scope::Public { space, channel_id } = meta.scope
                    && (chain.messaging_can_post(author, &space, channel_id) == Ok(false)
                        || (chain.is_moderator(&space, author) == Ok(false)
                            && self.is_banned(&space, author)?))
                {
                    drop_it = true;
                }
                if drop_it {
                    to_delete.push(id);
                } else {
                    let eff = u64::from(meta.eff_size);
                    total = total.saturating_add(eff);
                    kept.push((id, eff));
                }
            }
        }

        for (id, eff) in kept {
            if total.saturating_sub(eff) < budget {
                break;
            }
            to_delete.push(id);
            total = total.saturating_sub(eff);
        }
        Ok(to_delete)
    }

    fn plan_moderation_deletions(&self) -> Result<Vec<Hash>> {
        let quota_cutoff_ms = self.quota_cutoff_ms()?;
        let chain = self.chain.snapshot();
        let mut to_delete = Vec::new();
        let mut iter = self.db.iter(COL_BY_QUOTA).map_err(db_err)?;
        iter.seek(b"M").map_err(db_err)?;
        while let Some((k, v)) = iter.next().map_err(db_err)? {
            if k.first() != Some(&b'M') || k.len() != 74 {
                break;
            }
            let (Some(Ok(space)), Some((t, id)), Ok(meta)) = (
                k.get(1..33).map(SpaceId::try_from),
                k.get(34..74).and_then(decode_time_id),
                QuotaMeta::decode_all(&mut v.as_slice()),
            ) else {
                break;
            };
            if t < quota_cutoff_ms {
                continue;
            }
            let mod_ok = chain.is_moderator(&space, &meta.author);
            let signer_ok = chain.messaging_can_sign(&meta.author, &meta.signer);
            if mod_ok == Ok(false) || signer_ok == Ok(false) {
                to_delete.push(id);
            }
        }
        Ok(to_delete)
    }

    fn delete_ids_locked(&self, ids: &[Hash]) -> Result<()> {
        let quota_cutoff_ms = self.quota_cutoff_ms()?;
        let mut batch = Batch::new();
        for id in ids {
            if let Some((stmt, raw)) = self.load(id)? {
                self.queue_delete(id, &stmt, raw.len(), quota_cutoff_ms, true, &mut batch)?;
            }
        }
        let _ = self.commit_batch(batch)?;
        Ok(())
    }

    fn commit_batch(&self, mut batch: Batch) -> Result<u64> {
        let cur_global = self.get_u64_total(KEY_GLOBAL_BYTES)?;
        if batch.changes.is_empty() && batch.quota_deltas.is_empty() && batch.global_delta == 0 {
            return Ok(cur_global);
        }
        for ((k, owner), delta) in batch.quota_deltas {
            if delta == 0 {
                continue;
            }
            let tk = quota_total_key(k, &owner);
            let next = self.get_u64_total(&tk)?.saturating_add_signed(delta);
            batch.changes.push((
                COL_TOTALS,
                tk,
                (next != 0).then(|| next.to_be_bytes().to_vec()),
            ));
        }
        let next_global = cur_global.saturating_add_signed(batch.global_delta);
        if batch.global_delta != 0 {
            batch.changes.push((
                COL_TOTALS,
                KEY_GLOBAL_BYTES.to_vec(),
                Some(next_global.to_be_bytes().to_vec()),
            ));
        }
        self.db.commit(batch.changes).map_err(db_err)?;
        Ok(next_global)
    }

    /// Background maintenance task spawned by the node service.
    pub async fn run_maintenance<F>(self: Arc<Self>, is_major_syncing: F)
    where
        F: Fn() -> bool + Send + 'static,
    {
        let mut tick = tokio::time::interval(MAINTENANCE_INTERVAL);
        loop {
            tick.tick().await;
            if is_major_syncing() {
                continue;
            }
            let store = self.clone();
            if let Ok(Err(err)) = tokio::task::spawn_blocking(move || store.maintain()).await {
                log::warn!(target: "statement-store", "Maintenance sweep failed: {err}");
            }
        }
    }
}
