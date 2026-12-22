//! Disk-backed, chain-gated Subtensor statement store.

pub mod rpc;
pub mod sync;
#[cfg(test)]
mod tests;

use parity_db::{BTreeIterator, ColumnOptions, Db, Options};
use parking_lot::Mutex;
use sp_core::{Pair, ed25519, sr25519};
use std::{
    collections::{BinaryHeap, HashMap, HashSet},
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtensor_statement::{
    AccountId, CLOCK_SKEW_MS, Channel, Filter, Hash, HexBytes32, MAX_RECORD_SIZE, ModAction,
    RETENTION_MS, RefusalReason, SPACE_MOD_BUDGET, STATEMENT_OVERHEAD, Scope, SpaceId, Statement,
    StatementSignature, StatementSource, StatementStore, SubmitResult, blake2_256,
};
use tokio::sync::{Notify, mpsc, watch};

// parity-db columns (6 columns; BTree on index/totals columns for zero O(N) RAM index).
// Active bans and removals are derived directly from live `COL_SLOTS` -> `COL_OBJECTS` moderation
// statements so moderation state never outlives its statement.
const COL_OBJECTS: u8 = 0; // Hash:  id(32) -> raw_bytes
const COL_BY_TIME: u8 = 1; // BTree: time_be(8) || id(32) -> []
const COL_BY_SCOPE: u8 = 2; // BTree: scope_key(35) || time_be(8) || id(32) -> author(32)
const COL_BY_QUOTA: u8 = 3; // BTree: kind(1) || owner(32) || slotted(1) || time_be(8) || id(32) -> eff_size_be(4)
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
/// Default page limit when omitted in `Filter::Scopes`.
pub const DEFAULT_READ_LIMIT: usize = 100;
/// Maximum total bytes returned per `statement_read` page (4 MiB).
pub const MAX_READ_BYTES: usize = 4 * 1024 * 1024;
/// Maximum index entries scanned per `statement_read` call.
pub const MAX_SCAN_ENTRIES: usize = 16_384;
/// Maximum scopes in one `Filter::Scopes`.
pub const MAX_FILTER_SCOPES: usize = 512;
/// Maximum IDs in `Filter::Ids` or authors in `Filter::Scopes`.
pub const MAX_FILTER_IDS: usize = 128;
/// Bounded per-subscriber live channel capacity (disconnect slow clients on overflow).
pub const SUBSCRIBER_QUEUE_CAP: usize = 1024;
/// Bounded refused-hash sync skip cache capacity and TTLs.
const MAX_REFUSED_CACHE: usize = 65_536;
const REFUSED_TTL_LONG_MS: u64 = 10 * 60_000;
const REFUSED_TTL_SHORT_MS: u64 = 60_000;
/// Bounded recent gossip queue cap.
const MAX_RECENT_QUEUE: usize = 8_192;
/// Background convergence & expiry sweep interval.
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30);

type Change = (u8, Vec<u8>, Option<Vec<u8>>);

/// Store error type.
#[derive(Debug)]
pub enum Error {
    Db(String),
    InvalidFilter(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(msg) => write!(f, "database error: {msg}"),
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

/// Chain state boundary anchored at finalized blocks.
pub trait Chain: Send + Sync {
    /// 32-byte genesis block hash.
    fn genesis(&self) -> [u8; 32];
    /// Whether `(space, channel_id)` is a live public channel at the finalized block.
    fn space_channel_exists(
        &self,
        space: &SpaceId,
        channel_id: u16,
    ) -> std::result::Result<bool, ChainError>;
    /// Whether `space` is a live public space at the finalized block.
    fn space_exists(&self, space: &SpaceId) -> std::result::Result<bool, ChainError>;
    /// Whether `author` is an active owner or moderator of `space` at the finalized block.
    fn is_moderator(
        &self,
        space: &SpaceId,
        author: &AccountId,
    ) -> std::result::Result<bool, ChainError>;
    /// Whether `signer` may sign statements on behalf of `author` at the finalized block
    /// (`author == signer` or a zero-delay `ProxyType::Messaging` proxy).
    fn messaging_can_sign(
        &self,
        author: &AccountId,
        signer: &AccountId,
    ) -> std::result::Result<bool, ChainError>;
    /// In-window byte budget for `author` at the finalized block.
    fn messaging_budget(&self, author: &AccountId) -> std::result::Result<u64, ChainError>;
    /// Whether `author` satisfies `PostRule` for `(space, channel_id)` at the finalized block.
    fn messaging_can_post(
        &self,
        author: &AccountId,
        space: &SpaceId,
        channel_id: u16,
    ) -> std::result::Result<bool, ChainError>;
}

/// Statement store configuration.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub retention_ms: u64,
    pub clock_skew_ms: u64,
    pub archive: bool,
    pub max_store_bytes: u64,
    pub space_mod_budget: u64,
    /// Initial `caughtUp` state (`false` when peer sync is enabled, `true` for standalone stores).
    pub initially_caught_up: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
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

enum SubMatch {
    Scopes {
        scopes: Vec<Scope>,
        authors: Option<HashSet<AccountId>>,
    },
    PublicAuthors(Vec<AccountId>),
}

struct SubEntry {
    matcher: SubMatch,
    since: Option<u64>,
    tx: mpsc::Sender<Vec<u8>>,
}

#[derive(Default)]
struct SubscriberHub {
    next_id: u64,
    subs: HashMap<u64, SubEntry>,
    by_scope: HashMap<Scope, Vec<u64>>,
    by_author: HashMap<AccountId, Vec<u64>>,
}

impl SubscriberHub {
    fn register_scopes(
        &mut self,
        scopes: Vec<Scope>,
        authors: Option<HashSet<AccountId>>,
        since: Option<u64>,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        for &scope in &scopes {
            self.by_scope.entry(scope).or_default().push(id);
        }
        self.subs.insert(
            id,
            SubEntry {
                matcher: SubMatch::Scopes { scopes, authors },
                since,
                tx,
            },
        );
        id
    }

    fn register_public_authors(
        &mut self,
        authors: Vec<AccountId>,
        since: Option<u64>,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        for &author in &authors {
            self.by_author.entry(author).or_default().push(id);
        }
        self.subs.insert(
            id,
            SubEntry {
                matcher: SubMatch::PublicAuthors(authors),
                since,
                tx,
            },
        );
        id
    }

    fn unregister(&mut self, id: u64) {
        let Some(entry) = self.subs.remove(&id) else {
            return;
        };
        match entry.matcher {
            SubMatch::Scopes { scopes, .. } => {
                for scope in scopes {
                    if let Some(list) = self.by_scope.get_mut(&scope) {
                        list.retain(|&sub_id| sub_id != id);
                        if list.is_empty() {
                            self.by_scope.remove(&scope);
                        }
                    }
                }
            }
            SubMatch::PublicAuthors(authors) => {
                for author in authors {
                    if let Some(list) = self.by_author.get_mut(&author) {
                        list.retain(|&sub_id| sub_id != id);
                        if list.is_empty() {
                            self.by_author.remove(&author);
                        }
                    }
                }
            }
        }
    }

    fn notify(&mut self, scope: &Scope, author: &AccountId, time: u64, raw: &[u8]) {
        let mut to_drop = Vec::new();
        if let Some(ids) = self.by_scope.get(scope) {
            for &id in ids {
                let Some(sub) = self.subs.get(&id) else {
                    to_drop.push(id);
                    continue;
                };
                if let SubMatch::Scopes {
                    authors: Some(ref allowed),
                    ..
                } = sub.matcher
                    && !allowed.contains(author)
                {
                    continue;
                }
                if let Some(since) = sub.since
                    && time < since
                {
                    continue;
                }
                if sub.tx.try_send(raw.to_vec()).is_err() {
                    // Disconnect closed or overflowing subscribers across all scopes immediately.
                    to_drop.push(id);
                }
            }
        }
        if matches!(scope, Scope::Public { .. })
            && let Some(ids) = self.by_author.get(author)
        {
            for &id in ids {
                let Some(sub) = self.subs.get(&id) else {
                    to_drop.push(id);
                    continue;
                };
                if let Some(since) = sub.since
                    && time < since
                {
                    continue;
                }
                if sub.tx.try_send(raw.to_vec()).is_err() {
                    to_drop.push(id);
                }
            }
        }
        for id in to_drop {
            self.unregister(id);
        }
    }
}

/// Per-quota byte token bucket (`capacity = budget + MAX_RECORD_SIZE + STATEMENT_OVERHEAD`,
/// `refill = max(1024, budget / 86_400)` bytes/sec).
struct TokenBucket {
    tokens: f64,
    last_ms: u64,
}

#[derive(Default)]
struct IngressState {
    buckets: HashMap<(u8, [u8; 32]), TokenBucket>,
    refused: HashMap<Hash, u64>,
    recent: Vec<(Hash, Vec<u8>)>,
}

impl IngressState {
    fn bucket_params(budget: u64) -> (f64, f64) {
        let cap = (budget
            .saturating_add(MAX_RECORD_SIZE as u64)
            .saturating_add(STATEMENT_OVERHEAD as u64)) as f64;
        let refill_per_ms = ((budget / 86_400).max(1024) as f64) / 1000.0;
        (cap, refill_per_ms)
    }

    fn peek_tokens(&self, key: (u8, [u8; 32]), budget: u64, now: u64) -> u64 {
        let (cap, refill_per_ms) = Self::bucket_params(budget);
        match self.buckets.get(&key) {
            Some(b) => {
                let elapsed = now.saturating_sub(b.last_ms) as f64;
                (b.tokens + elapsed * refill_per_ms).min(cap).max(0.0) as u64
            }
            None => cap as u64,
        }
    }

    fn take_tokens(&mut self, key: (u8, [u8; 32]), budget: u64, cost: usize, now: u64) -> bool {
        let (cap, refill_per_ms) = Self::bucket_params(budget);
        if self.buckets.len() >= 131_072 && !self.buckets.contains_key(&key) {
            self.buckets.clear();
        }
        let b = self.buckets.entry(key).or_insert(TokenBucket {
            tokens: cap,
            last_ms: now,
        });
        let elapsed = now.saturating_sub(b.last_ms) as f64;
        b.tokens = (b.tokens + elapsed * refill_per_ms).min(cap);
        b.last_ms = now;
        let need = cost as f64;
        if b.tokens < need {
            return false;
        }
        b.tokens -= need;
        true
    }

    fn record_refused(&mut self, hash: Hash, reason: RefusalReason, now: u64) {
        if self.refused.len() >= MAX_REFUSED_CACHE {
            self.refused.retain(|_, until| now < *until);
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
        self.refused.get(hash).is_some_and(|&until| now < until)
    }

    fn push_recent(&mut self, hash: Hash, raw: Vec<u8>) {
        if self.recent.len() < MAX_RECENT_QUEUE {
            self.recent.push((hash, raw));
        }
    }
}

/// Disk-backed Subtensor statement store.
pub struct Store {
    db: Db,
    config: Config,
    chain: Arc<dyn Chain>,
    writer: Mutex<()>,
    ingress: Mutex<IngressState>,
    subs: Mutex<SubscriberHub>,
    gossip_notify: Arc<Notify>,
    caught_up_tx: watch::Sender<bool>,
}

// --- DB key helpers ---

fn time_key(time: u64, id: &Hash) -> Vec<u8> {
    let mut k = Vec::with_capacity(40);
    k.extend_from_slice(&time.to_be_bytes());
    k.extend_from_slice(id);
    k
}

fn scope_index_key(scope: &Scope, time: u64, id: &Hash) -> Vec<u8> {
    let mut k = Vec::with_capacity(75);
    k.extend_from_slice(&scope.db_key());
    k.extend_from_slice(&time.to_be_bytes());
    k.extend_from_slice(id);
    k
}

fn quota_kind_owner(stmt: &Statement) -> (u8, [u8; 32]) {
    match stmt.body.scope {
        Scope::Moderation { space } => (b'M', space),
        _ => (b'A', stmt.body.author),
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
    k.push(b'M');
    k.extend_from_slice(space);
    k.extend_from_slice(ch);
    k
}

fn slot_db_key(stmt: &Statement, ch: &Channel) -> Vec<u8> {
    match stmt.body.scope {
        // Moderation slots are shared per `(space, channel)` so any active moderator can unban/unpin.
        Scope::Moderation { space } => mod_slot_key(&space, ch),
        _ => {
            let mut k = Vec::with_capacity(100);
            k.push(b'P');
            k.extend_from_slice(&stmt.body.author);
            k.extend_from_slice(&stmt.body.scope.db_key());
            k.extend_from_slice(ch);
            k
        }
    }
}

fn decode_u64_be(bytes: &[u8]) -> Option<u64> {
    let arr: [u8; 8] = bytes.try_into().ok()?;
    Some(u64::from_be_bytes(arr))
}

fn decode_u32_be(bytes: &[u8]) -> Option<u32> {
    let arr: [u8; 4] = bytes.try_into().ok()?;
    Some(u32::from_be_bytes(arr))
}

fn decode_horizon(bytes: &[u8]) -> Option<(u64, Hash)> {
    let (t_b, id_b) = bytes.split_at_checked(8)?;
    let t = decode_u64_be(t_b)?;
    let id: Hash = id_b.try_into().ok()?;
    Some((t, id))
}

fn encode_horizon(time: u64, id: &Hash) -> Vec<u8> {
    let mut v = Vec::with_capacity(40);
    v.extend_from_slice(&time.to_be_bytes());
    v.extend_from_slice(id);
    v
}

fn verify_statement_sig(genesis: &[u8; 32], stmt: &Statement) -> bool {
    if stmt.signer == [0u8; 32] {
        return false;
    }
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

fn validate_scopes_filter(
    scopes: &[Scope],
    authors: &Option<Vec<HexBytes32>>,
) -> Result<(Vec<Scope>, Option<HashSet<AccountId>>)> {
    if scopes.is_empty() || scopes.len() > MAX_FILTER_SCOPES {
        return Err(Error::InvalidFilter("scopes must contain 1..=512 entries"));
    }
    let author_set = match authors {
        Some(list) => {
            if list.is_empty() || list.len() > MAX_FILTER_IDS {
                return Err(Error::InvalidFilter("authors must contain 1..=128 entries"));
            }
            Some(list.iter().map(|a| a.0).collect())
        }
        None => None,
    };
    let mut seen = HashSet::with_capacity(scopes.len());
    let mut unique = Vec::with_capacity(scopes.len());
    for &s in scopes {
        if seen.insert(s) {
            unique.push(s);
        }
    }
    Ok((unique, author_set))
}

fn validate_authors_filter(authors: &[HexBytes32]) -> Result<Vec<AccountId>> {
    if authors.is_empty() || authors.len() > MAX_FILTER_IDS {
        return Err(Error::InvalidFilter("authors must contain 1..=128 entries"));
    }
    let mut seen = HashSet::with_capacity(authors.len());
    let mut unique = Vec::with_capacity(authors.len());
    for a in authors {
        if seen.insert(a.0) {
            unique.push(a.0);
        }
    }
    Ok(unique)
}

struct AuthorCursor<'a> {
    author: AccountId,
    slotted: u8,
    iter: BTreeIterator<'a>,
}

impl AuthorCursor<'_> {
    fn next_prev(
        &mut self,
        since_ms: u64,
        before_cursor: Option<(u64, Hash)>,
        scanned: &mut usize,
    ) -> Result<Option<(u64, Hash)>> {
        while let Some((k, _)) = self.iter.prev().map_err(db_err)? {
            if k.len() != 74
                || k.first() != Some(&b'A')
                || k.get(1..33) != Some(self.author.as_slice())
                || k.get(33) != Some(&self.slotted)
            {
                return Ok(None);
            }
            *scanned = scanned.saturating_add(1);
            let (Some(t_b), Some(id_b)) = (k.get(34..42), k.get(42..74)) else {
                return Ok(None);
            };
            let (Some(t), Ok(id)) = (decode_u64_be(t_b), Hash::try_from(id_b)) else {
                return Ok(None);
            };
            if before_cursor.is_some_and(|b| (t, id) >= b) {
                continue;
            }
            if t < since_ms {
                return Ok(None);
            }
            return Ok(Some((t, id)));
        }
        Ok(None)
    }
}

struct ScopeCursor<'a> {
    scope: Scope,
    scope_key: [u8; 35],
    iter: BTreeIterator<'a>,
}

impl ScopeCursor<'_> {
    fn next_prev(
        &mut self,
        since_ms: u64,
        before_cursor: Option<(u64, Hash)>,
        scanned: &mut usize,
    ) -> Result<Option<(u64, Hash, AccountId)>> {
        while let Some((k, v)) = self.iter.prev().map_err(db_err)? {
            if k.len() != 75 || k.get(0..35) != Some(self.scope_key.as_slice()) {
                return Ok(None);
            }
            *scanned = scanned.saturating_add(1);
            let (Some(t_b), Some(id_b)) = (k.get(35..43), k.get(43..75)) else {
                return Ok(None);
            };
            let (Some(t), Ok(id)) = (decode_u64_be(t_b), Hash::try_from(id_b)) else {
                return Ok(None);
            };
            if before_cursor.is_some_and(|b| (t, id) >= b) {
                continue;
            }
            if t < since_ms {
                return Ok(None);
            }
            let Ok(author) = AccountId::try_from(v.as_slice()) else {
                continue;
            };
            return Ok(Some((t, id, author)));
        }
        Ok(None)
    }
}

impl Store {
    /// Opens or creates the disk-backed statement store at `path`.
    pub fn open(path: &Path, config: Config, chain: Arc<dyn Chain>) -> Result<Self> {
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
        Ok(Self {
            db,
            config,
            chain,
            writer: Mutex::new(()),
            ingress: Mutex::new(IngressState::default()),
            subs: Mutex::new(SubscriberHub::default()),
            gossip_notify: Arc::new(Notify::new()),
            caught_up_tx,
        })
    }

    pub fn config(&self) -> Config {
        self.config
    }

    pub fn gossip_notify(&self) -> Arc<Notify> {
        self.gossip_notify.clone()
    }

    pub fn set_caught_up(&self, ready: bool) {
        self.caught_up_tx.send_replace(ready);
    }

    pub fn caught_up_receiver(&self) -> watch::Receiver<bool> {
        self.caught_up_tx.subscribe()
    }

    /// Timestamp lower bound (ms) enforced by local disk eviction (`0` when not capped or archive).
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

    /// Reads `(time_ms, id)` pairs in `[min_time_ms, max_time_ms]` from `COL_BY_TIME` for Negentropy.
    pub fn snapshot_time_range(
        &self,
        min_time_ms: u64,
        max_time_ms: u64,
    ) -> Result<Vec<(u64, Hash)>> {
        let mut out = Vec::new();
        let mut iter = self.db.iter(COL_BY_TIME).map_err(db_err)?;
        iter.seek(&time_key(min_time_ms, &[0u8; 32]))
            .map_err(db_err)?;
        while let Some((k, _)) = iter.next().map_err(db_err)? {
            let Some((t_b, id_b)) = k.split_at_checked(8) else {
                break;
            };
            let Some(t) = decode_u64_be(t_b) else {
                break;
            };
            if t > max_time_ms {
                break;
            }
            if let Ok(id) = Hash::try_from(id_b) {
                out.push((t, id));
            }
        }
        Ok(out)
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
            .and_then(|v| decode_horizon(&v))
            .unwrap_or((0, [0u8; 32])))
    }

    fn quota_cutoff_ms(&self) -> Result<u64> {
        if self.config.archive {
            self.get_u64_total(KEY_ARCHIVE_CURSOR)
        } else {
            Ok(0)
        }
    }

    /// Checks whether `target` has a live `ModAction::Remove` slot statement in `space`.
    fn is_removed(&self, space: &SpaceId, target: &Hash) -> Result<bool> {
        let ch = blake2_256(&[b"samp/rm", target]);
        let sk = mod_slot_key(space, &ch);
        let Some(slot_val) = self.db.get(COL_SLOTS, &sk).map_err(db_err)? else {
            return Ok(false);
        };
        let Some((_, id)) = decode_horizon(&slot_val) else {
            return Ok(false);
        };
        let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
            return Ok(false);
        };
        let Ok(stmt) = Statement::decode_canonical(&raw) else {
            return Ok(false);
        };
        Ok(matches!(
            ModAction::decode_canonical(&stmt.body.data),
            Some(ModAction::Remove { target: t }) if t == *target
        ))
    }

    /// Checks whether `author` has a live `ModAction::Ban { active: true }` slot statement in `space`.
    fn is_banned(&self, space: &SpaceId, author: &AccountId) -> Result<bool> {
        let ch = blake2_256(&[b"samp/ban", author]);
        let sk = mod_slot_key(space, &ch);
        let Some(slot_val) = self.db.get(COL_SLOTS, &sk).map_err(db_err)? else {
            return Ok(false);
        };
        let Some((_, id)) = decode_horizon(&slot_val) else {
            return Ok(false);
        };
        let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
            return Ok(false);
        };
        let Ok(stmt) = Statement::decode_canonical(&raw) else {
            return Ok(false);
        };
        Ok(matches!(
            ModAction::decode_canonical(&stmt.body.data),
            Some(ModAction::Ban { account, active: true }) if account == *author
        ))
    }

    /// Shared chain check for public channel authorization (used identically at admission and sweep).
    fn check_public_authorized(
        &self,
        author: &AccountId,
        space: &SpaceId,
        channel_id: u16,
    ) -> std::result::Result<bool, ChainError> {
        if !self.chain.space_channel_exists(space, channel_id)? {
            return Ok(false);
        }
        self.chain.messaging_can_post(author, space, channel_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_delete_statement(
        &self,
        id: &Hash,
        stmt: &Statement,
        raw_len: usize,
        quota_cutoff_ms: u64,
        clear_slot: bool,
        changes: &mut Vec<Change>,
        quota_deltas: &mut HashMap<(u8, [u8; 32]), i64>,
        global_delta: &mut i64,
    ) -> Result<()> {
        let eff = Statement::effective_size(raw_len) as i64;
        *global_delta = global_delta.saturating_sub(eff);
        let (qkind, qowner) = quota_kind_owner(stmt);
        if !self.config.archive || stmt.body.time >= quota_cutoff_ms {
            let entry = quota_deltas.entry((qkind, qowner)).or_insert(0);
            *entry = entry.saturating_sub(eff);
        }
        changes.push((COL_OBJECTS, id.to_vec(), None));
        changes.push((COL_BY_TIME, time_key(stmt.body.time, id), None));
        changes.push((
            COL_BY_SCOPE,
            scope_index_key(&stmt.body.scope, stmt.body.time, id),
            None,
        ));
        changes.push((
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
                && decode_horizon(&cur).is_some_and(|(_, cur_id)| cur_id == *id)
            {
                changes.push((COL_SLOTS, sk, None));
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
        // 1. Canonical decode, size bounds, scope/channel pairing, and signature.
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
        let id = Statement::hash_encoded(&raw);

        // 2. Fast duplicate check.
        if self.db.get(COL_OBJECTS, &id).map_err(db_err)?.is_some() {
            return Ok(SubmitResult::Known);
        }

        // 3. Time bounds (30-day ingest window everywhere; local requires |t - now| <= 60 s).
        let window_start_ms = now.saturating_sub(self.config.retention_ms);
        let max_time_ms = now.saturating_add(self.config.clock_skew_ms);
        match source {
            StatementSource::Local => {
                if stmt.body.time < now.saturating_sub(self.config.clock_skew_ms)
                    || stmt.body.time > max_time_ms
                {
                    return Ok(SubmitResult::Refused(RefusalReason::OutOfWindow));
                }
            }
            StatementSource::Network | StatementSource::Sync => {
                if stmt.body.time < window_start_ms || stmt.body.time > max_time_ms {
                    return Ok(SubmitResult::Refused(RefusalReason::OutOfWindow));
                }
            }
        }

        // 4. Signer authorization (`author == signer` or zero-delay `ProxyType::Messaging` proxy).
        if !self
            .chain
            .messaging_can_sign(&stmt.body.author, &stmt.signer)
            .unwrap_or(false)
        {
            return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
        }

        // 5. Scope authority & moderation checks (outside writer lock for chain calls).
        let (qkind, qowner, budget) = match stmt.body.scope {
            Scope::Public { space, channel_id } => {
                if !self
                    .check_public_authorized(&stmt.body.author, &space, channel_id)
                    .unwrap_or(false)
                {
                    return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
                }
                let is_mod = self
                    .chain
                    .is_moderator(&space, &stmt.body.author)
                    .unwrap_or(false);
                if !is_mod && self.is_banned(&space, &stmt.body.author)? {
                    return Ok(SubmitResult::Refused(RefusalReason::Banned));
                }
                if self.is_removed(&space, &id)? {
                    return Ok(SubmitResult::Refused(RefusalReason::Removed));
                }
                let Ok(b) = self.chain.messaging_budget(&stmt.body.author) else {
                    return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
                };
                if b == 0 {
                    return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
                }
                (b'A', stmt.body.author, b)
            }
            Scope::Moderation { space } => {
                if !self.chain.space_exists(&space).unwrap_or(false)
                    || !self
                        .chain
                        .is_moderator(&space, &stmt.body.author)
                        .unwrap_or(false)
                {
                    return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
                }
                (b'M', space, self.config.space_mod_budget)
            }
            Scope::Private { .. } => {
                let Ok(b) = self.chain.messaging_budget(&stmt.body.author) else {
                    return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
                };
                if b == 0 {
                    return Ok(SubmitResult::Refused(RefusalReason::Unauthorized));
                }
                (b'A', stmt.body.author, b)
            }
        };

        let eff_size = Statement::effective_size(raw.len());

        // 6. Serialized DB checks & mutation under single writer lock.
        let _guard = self.writer.lock();
        if self.db.get(COL_OBJECTS, &id).map_err(db_err)?.is_some() {
            return Ok(SubmitResult::Known);
        }
        if !self.config.archive && (stmt.body.time, id) <= self.get_disk_horizon()? {
            return Ok(SubmitResult::Refused(RefusalReason::OutOfWindow));
        }
        if let Scope::Public { space, .. } = stmt.body.scope {
            let is_mod = self
                .chain
                .is_moderator(&space, &stmt.body.author)
                .unwrap_or(false);
            if !is_mod && self.is_banned(&space, &stmt.body.author)? {
                return Ok(SubmitResult::Refused(RefusalReason::Banned));
            }
            if self.is_removed(&space, &id)? {
                return Ok(SubmitResult::Refused(RefusalReason::Removed));
            }
        }

        let quota_cutoff_ms = self.quota_cutoff_ms()?;
        let mut changes: Vec<Change> = Vec::new();
        let mut quota_deltas: HashMap<(u8, [u8; 32]), i64> = HashMap::new();
        let mut global_delta: i64 = 0;

        // 6a. Slot replacement check (strictly greater `(time, hash)` wins).
        let mut superseded_id: Option<Hash> = None;
        if let Some(ch) = stmt.body.channel {
            let sk = slot_db_key(&stmt, &ch);
            if let Some(existing) = self.db.get(COL_SLOTS, &sk).map_err(db_err)?
                && let Some((old_time, old_id)) = decode_horizon(&existing)
            {
                if (old_time, old_id) >= (stmt.body.time, id) {
                    return Ok(SubmitResult::Refused(RefusalReason::Superseded));
                }
                if let Some(old_raw) = self.db.get(COL_OBJECTS, &old_id).map_err(db_err)?
                    && let Ok(old_stmt) = Statement::decode_canonical(&old_raw)
                {
                    superseded_id = Some(old_id);
                    self.queue_delete_statement(
                        &old_id,
                        &old_stmt,
                        old_raw.len(),
                        quota_cutoff_ms,
                        false,
                        &mut changes,
                        &mut quota_deltas,
                        &mut global_delta,
                    )?;
                }
            }
            changes.push((COL_SLOTS, sk, Some(encode_horizon(stmt.body.time, &id))));
        }

        // 6b. O(evicted) per-author / per-space quota check equivalent to `bytes_before < budget`.
        let cur_total = self.get_u64_total(&quota_total_key(qkind, &qowner))?;
        let superseded_delta = quota_deltas.get(&(qkind, qowner)).copied().unwrap_or(0);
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
                let start_key = quota_index_key(
                    qkind,
                    &qowner,
                    slotted_flag == 1,
                    quota_cutoff_ms,
                    &[0u8; 32],
                );
                iter.seek(&start_key).map_err(db_err)?;
                while let Some((k, v)) = iter.next().map_err(db_err)? {
                    if k.len() != 74
                        || k.first() != Some(&qkind)
                        || k.get(1..33) != Some(qowner.as_slice())
                        || k.get(33) != Some(&slotted_flag)
                    {
                        break;
                    }
                    let (Some(t_b), Some(id_b), Some(ev_size)) =
                        (k.get(34..42), k.get(42..74), decode_u32_be(&v))
                    else {
                        break;
                    };
                    let (Some(t), Ok(ev_id)) = (decode_u64_be(t_b), Hash::try_from(id_b)) else {
                        break;
                    };
                    if Some(ev_id) == superseded_id {
                        continue;
                    }
                    let held_order = (slotted_flag, t, ev_id);
                    if !new_checked && new_order < held_order {
                        new_checked = true;
                        if projected.saturating_sub(eff_size as u64) >= budget {
                            return Ok(SubmitResult::Refused(RefusalReason::BudgetExceeded));
                        }
                        stop = true;
                        break;
                    }
                    if projected.saturating_sub(u64::from(ev_size)) < budget {
                        stop = true;
                        break;
                    }
                    projected = projected.saturating_sub(u64::from(ev_size));
                    to_evict.push(ev_id);
                }
            }
            if !stop && !new_checked && projected.saturating_sub(eff_size as u64) >= budget {
                return Ok(SubmitResult::Refused(RefusalReason::BudgetExceeded));
            }
        }

        // 6c. Local ingress token bucket charged ONLY on genuinely admitted statements (so replays
        // of superseded, below-horizon, or over-budget statements cannot drain an author's bucket).
        if !self
            .ingress
            .lock()
            .take_tokens((qkind, qowner), budget, eff_size, now)
        {
            return Ok(SubmitResult::Refused(RefusalReason::RateLimited));
        }

        for ev_id in to_evict {
            if let Some(ev_raw) = self.db.get(COL_OBJECTS, &ev_id).map_err(db_err)?
                && let Ok(ev_stmt) = Statement::decode_canonical(&ev_raw)
            {
                self.queue_delete_statement(
                    &ev_id,
                    &ev_stmt,
                    ev_raw.len(),
                    quota_cutoff_ms,
                    true,
                    &mut changes,
                    &mut quota_deltas,
                    &mut global_delta,
                )?;
            }
        }

        // 6d. Insert new statement into primary & index columns.
        changes.push((COL_OBJECTS, id.to_vec(), Some(raw.clone())));
        changes.push((COL_BY_TIME, time_key(stmt.body.time, &id), Some(Vec::new())));
        changes.push((
            COL_BY_SCOPE,
            scope_index_key(&stmt.body.scope, stmt.body.time, &id),
            Some(stmt.body.author.to_vec()),
        ));
        changes.push((
            COL_BY_QUOTA,
            quota_index_key(qkind, &qowner, new_slotted, stmt.body.time, &id),
            Some((eff_size as u32).to_be_bytes().to_vec()),
        ));
        if !self.config.archive || stmt.body.time >= quota_cutoff_ms {
            let entry = quota_deltas.entry((qkind, qowner)).or_insert(0);
            *entry = entry.saturating_add(eff_size as i64);
        }
        global_delta = global_delta.saturating_add(eff_size as i64);

        // 6e. Moderation side effects: delete matching local public target on `Remove`.
        if let (Scope::Moderation { space }, Some(ModAction::Remove { target })) =
            (stmt.body.scope, mod_action)
            && let Some(t_raw) = self.db.get(COL_OBJECTS, &target).map_err(db_err)?
            && let Ok(t_stmt) = Statement::decode_canonical(&t_raw)
            && matches!(t_stmt.body.scope, Scope::Public { space: sp, .. } if sp == space)
        {
            self.queue_delete_statement(
                &target,
                &t_stmt,
                t_raw.len(),
                quota_cutoff_ms,
                true,
                &mut changes,
                &mut quota_deltas,
                &mut global_delta,
            )?;
        }

        // 6f. Persist quota & global totals atomically.
        let mut next_global = self.apply_deltas_and_commit(changes, quota_deltas, global_delta)?;

        // 7. Global disk cap (non-archive): evict oldest `(time, id)` and advance `disk_horizon`.
        if !self.config.archive && next_global > self.config.max_store_bytes {
            let _ = self.enforce_global_cap(&mut next_global);
        }

        // 8. Notify Scope-indexed subscribers & wake live gossip (skip gossip wake on sync).
        self.subs
            .lock()
            .notify(&stmt.body.scope, &stmt.body.author, stmt.body.time, &raw);
        if source != StatementSource::Sync {
            self.ingress.lock().push_recent(id, raw);
            self.gossip_notify.notify_one();
        }
        Ok(SubmitResult::New)
    }

    fn enforce_global_cap(&self, global_bytes: &mut u64) -> Result<()> {
        let mut horizon = self.get_disk_horizon()?;
        let mut changes = Vec::new();
        let mut quota_deltas: HashMap<(u8, [u8; 32]), i64> = HashMap::new();
        let mut global_delta: i64 = 0;

        let mut iter = self.db.iter(COL_BY_TIME).map_err(db_err)?;
        iter.seek_to_first().map_err(db_err)?;
        while *global_bytes > self.config.max_store_bytes {
            let Some((k, _)) = iter.next().map_err(db_err)? else {
                break;
            };
            let (Some(t_b), Some(id_b)) = (k.get(0..8), k.get(8..40)) else {
                break;
            };
            let (Some(t), Ok(id)) = (decode_u64_be(t_b), Hash::try_from(id_b)) else {
                break;
            };
            if let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)?
                && let Ok(stmt) = Statement::decode_canonical(&raw)
            {
                let eff = Statement::effective_size(raw.len()) as u64;
                self.queue_delete_statement(
                    &id,
                    &stmt,
                    raw.len(),
                    0,
                    true,
                    &mut changes,
                    &mut quota_deltas,
                    &mut global_delta,
                )?;
                *global_bytes = global_bytes.saturating_sub(eff);
                if (t, id) > horizon {
                    horizon = (t, id);
                }
            } else {
                changes.push((COL_BY_TIME, k, None));
            }
        }

        changes.push((
            COL_TOTALS,
            KEY_DISK_HORIZON.to_vec(),
            Some(encode_horizon(horizon.0, &horizon.1)),
        ));
        *global_bytes = self.apply_deltas_and_commit(changes, quota_deltas, global_delta)?;
        Ok(())
    }

    /// Store capacity, retention/archive mode, sync state, and optional per-account quota snapshot.
    pub fn status(&self, account: Option<AccountId>) -> Result<StatementStatus> {
        let global_bytes = self.get_u64_total(KEY_GLOBAL_BYTES)?;
        let disk_horizon_ms = self.disk_horizon_ms();
        let caught_up = *self.caught_up_tx.borrow();
        let account_status = match account {
            Some(acc) => {
                let used_bytes = self.get_u64_total(&quota_total_key(b'A', &acc))?;
                let budget_bytes = self.chain.messaging_budget(&acc).unwrap_or(0);
                let remaining_bytes = budget_bytes.saturating_sub(used_bytes);
                let token_bucket_bytes =
                    self.ingress
                        .lock()
                        .peek_tokens((b'A', acc), budget_bytes, now_ms());
                Some(AccountStatus {
                    used_bytes,
                    budget_bytes,
                    remaining_bytes,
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
            disk_horizon_ms,
            caught_up,
            account: account_status,
        })
    }

    /// Reads public statements by `authors` (newest-first) directly from `COL_BY_QUOTA`,
    /// never returning `Scope::Private` or `Scope::Moderation`.
    fn read_public_by_authors(
        &self,
        authors: &[AccountId],
        scope_filter: Option<&HashSet<Scope>>,
        since: Option<u64>,
        before: Option<(u64, HexBytes32)>,
        limit: Option<u32>,
    ) -> Result<ReadPage> {
        let cap = limit
            .map(|l| (l as usize).clamp(1, MAX_READ_LIMIT))
            .unwrap_or(DEFAULT_READ_LIMIT);
        let since_ms = since.unwrap_or(0);
        let before_cursor = before.map(|(t, h)| (t, h.0));

        let mut scanned = 0usize;
        let mut cursors: Vec<AuthorCursor<'_>> =
            Vec::with_capacity(authors.len().saturating_mul(2));
        let mut heap: BinaryHeap<(u64, Hash, usize)> =
            BinaryHeap::with_capacity(authors.len().saturating_mul(2));

        for &author in authors {
            for &slotted in &[false, true] {
                let mut iter = self.db.iter(COL_BY_QUOTA).map_err(db_err)?;
                let seek_key = match before_cursor {
                    Some((bt, bid)) => quota_index_key(b'A', &author, slotted, bt, &bid),
                    None => quota_index_key(b'A', &author, slotted, u64::MAX, &[0xffu8; 32]),
                };
                iter.seek(&seek_key).map_err(db_err)?;
                let idx = cursors.len();
                let mut cursor = AuthorCursor {
                    author,
                    slotted: u8::from(slotted),
                    iter,
                };
                if let Some((t, id)) = cursor.next_prev(since_ms, before_cursor, &mut scanned)? {
                    heap.push((t, id, idx));
                }
                cursors.push(cursor);
            }
        }

        let mut statements = Vec::new();
        let mut total_bytes = 0usize;
        let mut last_scanned: Option<(u64, HexBytes32)> = None;
        let mut truncated = false;

        while let Some((t, id, idx)) = heap.pop() {
            if scanned > MAX_SCAN_ENTRIES {
                truncated = true;
                break;
            }

            let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
                last_scanned = Some((t, HexBytes32(id)));
                if let Some(cursor) = cursors.get_mut(idx)
                    && let Some((nt, nid)) =
                        cursor.next_prev(since_ms, before_cursor, &mut scanned)?
                {
                    heap.push((nt, nid, idx));
                }
                continue;
            };

            let matched = match Statement::decode_canonical(&raw) {
                Ok(stmt) => match stmt.body.scope {
                    Scope::Public { space, .. } => {
                        scope_filter.is_none_or(|allowed| allowed.contains(&stmt.body.scope))
                            && !self.is_removed(&space, &id)?
                            && (self
                                .chain
                                .is_moderator(&space, &stmt.body.author)
                                .unwrap_or(false)
                                || !self.is_banned(&space, &stmt.body.author)?)
                    }
                    Scope::Private { .. } | Scope::Moderation { .. } => false,
                },
                Err(_) => false,
            };

            if !matched {
                last_scanned = Some((t, HexBytes32(id)));
                if let Some(cursor) = cursors.get_mut(idx)
                    && let Some((nt, nid)) =
                        cursor.next_prev(since_ms, before_cursor, &mut scanned)?
                {
                    heap.push((nt, nid, idx));
                }
                continue;
            }

            if statements.len() >= cap {
                truncated = true;
                break;
            }

            if !statements.is_empty() && total_bytes.saturating_add(raw.len()) > MAX_READ_BYTES {
                truncated = true;
                break;
            }

            total_bytes = total_bytes.saturating_add(raw.len());
            statements.push(sp_core::Bytes::from(raw));
            last_scanned = Some((t, HexBytes32(id)));

            if let Some(cursor) = cursors.get_mut(idx)
                && let Some((nt, nid)) = cursor.next_prev(since_ms, before_cursor, &mut scanned)?
            {
                heap.push((nt, nid, idx));
            }
        }

        Ok(ReadPage {
            statements,
            next_cursor: truncated.then_some(last_scanned).flatten(),
            truncated,
        })
    }

    /// Cursor-paginated newest-first read (bounded by `MAX_READ_LIMIT`, `MAX_READ_BYTES`, `MAX_SCAN_ENTRIES`).
    pub fn read(&self, filter: &Filter) -> Result<ReadPage> {
        self.read_at(filter, now_ms())
    }

    pub fn read_at(&self, filter: &Filter, _now: u64) -> Result<ReadPage> {
        match filter {
            Filter::Ids { ids } => {
                if ids.is_empty() || ids.len() > MAX_FILTER_IDS {
                    return Err(Error::InvalidFilter("ids must contain 1..=128 entries"));
                }
                let mut out = Vec::new();
                let mut total_bytes = 0usize;
                let mut truncated = false;
                for h in ids {
                    if let Some(raw) = self.db.get(COL_OBJECTS, &h.0).map_err(db_err)? {
                        if !out.is_empty() && total_bytes.saturating_add(raw.len()) > MAX_READ_BYTES
                        {
                            truncated = true;
                            break;
                        }
                        if let Ok(stmt) = Statement::decode_canonical(&raw)
                            && let Scope::Public { space, .. } = stmt.body.scope
                            && (self.is_removed(&space, &h.0)?
                                || (!self
                                    .chain
                                    .is_moderator(&space, &stmt.body.author)
                                    .unwrap_or(false)
                                    && self.is_banned(&space, &stmt.body.author)?))
                        {
                            continue;
                        }
                        total_bytes = total_bytes.saturating_add(raw.len());
                        out.push(sp_core::Bytes::from(raw));
                    }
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
                let unique_authors = validate_authors_filter(authors)?;
                self.read_public_by_authors(&unique_authors, None, *since, *before, *limit)
            }
            Filter::Scopes {
                scopes,
                authors,
                since,
                before,
                limit,
            } => {
                let (unique_scopes, author_set) = validate_scopes_filter(scopes, authors)?;
                if let Some(ref set) = author_set
                    && set.len() <= 16
                    && unique_scopes
                        .iter()
                        .all(|s| matches!(s, Scope::Public { .. }))
                {
                    let scope_set: HashSet<Scope> = unique_scopes.into_iter().collect();
                    let author_vec: Vec<AccountId> = set.iter().copied().collect();
                    return self.read_public_by_authors(
                        &author_vec,
                        Some(&scope_set),
                        *since,
                        *before,
                        *limit,
                    );
                }
                let cap = limit
                    .map(|l| (l as usize).clamp(1, MAX_READ_LIMIT))
                    .unwrap_or(DEFAULT_READ_LIMIT);
                let since_ms = since.unwrap_or(0);
                let before_cursor = before.map(|(t, h)| (t, h.0));

                let mut scanned = 0usize;
                let mut cursors: Vec<ScopeCursor<'_>> = Vec::with_capacity(unique_scopes.len());
                let mut heap: BinaryHeap<(u64, Hash, usize, AccountId)> =
                    BinaryHeap::with_capacity(unique_scopes.len());

                for (idx, scope) in unique_scopes.into_iter().enumerate() {
                    let sk = scope.db_key();
                    let mut iter = self.db.iter(COL_BY_SCOPE).map_err(db_err)?;
                    let seek_key = match before_cursor {
                        Some((bt, bid)) => scope_index_key(&scope, bt, &bid),
                        None => scope_index_key(&scope, u64::MAX, &[0xffu8; 32]),
                    };
                    iter.seek(&seek_key).map_err(db_err)?;
                    let mut cursor = ScopeCursor {
                        scope,
                        scope_key: sk,
                        iter,
                    };
                    if let Some((t, id, author)) =
                        cursor.next_prev(since_ms, before_cursor, &mut scanned)?
                    {
                        heap.push((t, id, idx, author));
                    }
                    cursors.push(cursor);
                }

                let mut statements = Vec::new();
                let mut total_bytes = 0usize;
                let mut last_scanned: Option<(u64, HexBytes32)> = None;
                let mut truncated = false;

                while let Some((t, id, idx, author)) = heap.pop() {
                    if scanned > MAX_SCAN_ENTRIES {
                        truncated = true;
                        break;
                    }
                    let mut matched = author_set.as_ref().is_none_or(|set| set.contains(&author));
                    if matched
                        && let Some(cursor) = cursors.get(idx)
                        && let Scope::Public { space, .. } = cursor.scope
                        && (self.is_removed(&space, &id)?
                            || (!self.chain.is_moderator(&space, &author).unwrap_or(false)
                                && self.is_banned(&space, &author)?))
                    {
                        matched = false;
                    }

                    if !matched {
                        last_scanned = Some((t, HexBytes32(id)));
                        if let Some(cursor) = cursors.get_mut(idx)
                            && let Some((nt, nid, nauthor)) =
                                cursor.next_prev(since_ms, before_cursor, &mut scanned)?
                        {
                            heap.push((nt, nid, idx, nauthor));
                        }
                        continue;
                    }

                    if statements.len() >= cap {
                        truncated = true;
                        break;
                    }

                    let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
                        last_scanned = Some((t, HexBytes32(id)));
                        if let Some(cursor) = cursors.get_mut(idx)
                            && let Some((nt, nid, nauthor)) =
                                cursor.next_prev(since_ms, before_cursor, &mut scanned)?
                        {
                            heap.push((nt, nid, idx, nauthor));
                        }
                        continue;
                    };

                    if !statements.is_empty()
                        && total_bytes.saturating_add(raw.len()) > MAX_READ_BYTES
                    {
                        truncated = true;
                        break;
                    }

                    total_bytes = total_bytes.saturating_add(raw.len());
                    statements.push(sp_core::Bytes::from(raw));
                    last_scanned = Some((t, HexBytes32(id)));

                    if let Some(cursor) = cursors.get_mut(idx)
                        && let Some((nt, nid, nauthor)) =
                            cursor.next_prev(since_ms, before_cursor, &mut scanned)?
                    {
                        heap.push((nt, nid, idx, nauthor));
                    }
                }

                Ok(ReadPage {
                    statements,
                    next_cursor: truncated.then_some(last_scanned).flatten(),
                    truncated,
                })
            }
        }
    }

    /// Registers a live subscription BEFORE reading its bounded initial replay page (prevents gaps).
    pub fn subscribe(&self, filter: &Filter) -> Result<(ReadPage, u64, mpsc::Receiver<Vec<u8>>)> {
        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_CAP);
        let sub_id = match filter {
            Filter::Scopes {
                scopes,
                authors,
                since,
                ..
            } => {
                let (unique, set) = validate_scopes_filter(scopes, authors)?;
                self.subs.lock().register_scopes(unique, set, *since, tx)
            }
            Filter::Authors { authors, since, .. } => {
                let unique = validate_authors_filter(authors)?;
                self.subs.lock().register_public_authors(unique, *since, tx)
            }
            Filter::Ids { .. } => {
                return Err(Error::InvalidFilter(
                    "statement_subscribe requires a Scopes or Authors filter",
                ));
            }
        };
        let page = match self.read(filter) {
            Ok(p) => p,
            Err(e) => {
                self.subs.lock().unregister(sub_id);
                return Err(e);
            }
        };
        Ok((page, sub_id, rx))
    }

    pub fn unsubscribe(&self, sub_id: u64) {
        self.subs.lock().unregister(sub_id);
    }

    /// Periodic convergence & expiry sweep (every 30 s, runs against current finalized state).
    pub fn maintain(&self) -> Result<()> {
        self.maintain_at(now_ms())
    }

    pub fn maintain_at(&self, now: u64) -> Result<()> {
        let window_start_ms = now.saturating_sub(self.config.retention_ms);

        // 1. Expiry (non-archive deletes expired statements; archive ages bytes out of quota).
        {
            let _guard = self.writer.lock();
            self.sweep_expiry_locked(window_start_ms)?;
        }

        // 2. Collect distinct authors from `COL_TOTALS` outside the writer lock.
        let mut authors: Vec<AccountId> = Vec::new();
        {
            let mut iter = self.db.iter(COL_TOTALS).map_err(db_err)?;
            iter.seek(b"A").map_err(db_err)?;
            while let Some((k, _)) = iter.next().map_err(db_err)? {
                if k.first() != Some(&b'A') {
                    break;
                }
                if let Some(a_b) = k.get(1..33)
                    && let Ok(a) = AccountId::try_from(a_b)
                {
                    authors.push(a);
                }
            }
        }

        // 3. Evaluate each author against finalized chain state outside the writer lock;
        // acquire the writer lock ONLY when an author actually requires deletion or trimming.
        for author in authors {
            let Ok(budget) = self.chain.messaging_budget(&author) else {
                continue;
            };
            if self.author_needs_sweep(&author, budget).unwrap_or(false) {
                let _guard = self.writer.lock();
                let _ = self.sweep_author_locked(&author, budget);
            }
        }

        // 4. Moderation convergence: check outside the writer lock, lock only when deletions exist.
        if self.moderation_needs_sweep().unwrap_or(false) {
            let _guard = self.writer.lock();
            self.sweep_moderation_locked()?;
        }

        Ok(())
    }

    fn sweep_expiry_locked(&self, window_start_ms: u64) -> Result<()> {
        let mut changes = Vec::new();
        let mut quota_deltas: HashMap<(u8, [u8; 32]), i64> = HashMap::new();
        let mut global_delta: i64 = 0;

        if !self.config.archive {
            let mut iter = self.db.iter(COL_BY_TIME).map_err(db_err)?;
            iter.seek_to_first().map_err(db_err)?;
            while let Some((k, _)) = iter.next().map_err(db_err)? {
                let (Some(t_b), Some(id_b)) = (k.get(0..8), k.get(8..40)) else {
                    break;
                };
                let (Some(t), Ok(id)) = (decode_u64_be(t_b), Hash::try_from(id_b)) else {
                    break;
                };
                if t >= window_start_ms {
                    break;
                }
                if let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)?
                    && let Ok(stmt) = Statement::decode_canonical(&raw)
                {
                    self.queue_delete_statement(
                        &id,
                        &stmt,
                        raw.len(),
                        0,
                        true,
                        &mut changes,
                        &mut quota_deltas,
                        &mut global_delta,
                    )?;
                } else {
                    changes.push((COL_BY_TIME, k, None));
                }
            }
        } else {
            // Archive node: never delete expired objects, only subtract newly aged bytes from quota.
            let cursor = self.get_u64_total(KEY_ARCHIVE_CURSOR)?;
            if window_start_ms > cursor {
                let mut iter = self.db.iter(COL_BY_TIME).map_err(db_err)?;
                iter.seek(&time_key(cursor, &[0u8; 32])).map_err(db_err)?;
                while let Some((k, _)) = iter.next().map_err(db_err)? {
                    let (Some(t_b), Some(id_b)) = (k.get(0..8), k.get(8..40)) else {
                        break;
                    };
                    let (Some(t), Ok(id)) = (decode_u64_be(t_b), Hash::try_from(id_b)) else {
                        break;
                    };
                    if t >= window_start_ms {
                        break;
                    }
                    if let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)?
                        && let Ok(stmt) = Statement::decode_canonical(&raw)
                    {
                        let (qkind, qowner) = quota_kind_owner(&stmt);
                        let eff = Statement::effective_size(raw.len()) as i64;
                        let e = quota_deltas.entry((qkind, qowner)).or_insert(0);
                        *e = e.saturating_sub(eff);
                    }
                }
                changes.push((
                    COL_TOTALS,
                    KEY_ARCHIVE_CURSOR.to_vec(),
                    Some(window_start_ms.to_be_bytes().to_vec()),
                ));
            }
        }

        let _ = self.apply_deltas_and_commit(changes, quota_deltas, global_delta)?;
        Ok(())
    }

    fn should_drop_author_stmt(
        &self,
        author: &AccountId,
        budget: u64,
        stmt: &Statement,
    ) -> Result<bool> {
        if budget == 0 || self.chain.messaging_can_sign(author, &stmt.signer) == Ok(false) {
            return Ok(true);
        }
        if let Scope::Public { space, channel_id } = stmt.body.scope {
            if let Ok(false) = self.check_public_authorized(author, &space, channel_id) {
                return Ok(true);
            }
            if let Ok(false) = self.chain.is_moderator(&space, author)
                && self.is_banned(&space, author)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn author_needs_sweep(&self, author: &AccountId, budget: u64) -> Result<bool> {
        let quota_cutoff_ms = self.quota_cutoff_ms()?;
        let mut total: u64 = 0;
        let mut smallest_tail: Option<u64> = None;

        for &slotted_flag in &[0u8, 1u8] {
            let mut iter = self.db.iter(COL_BY_QUOTA).map_err(db_err)?;
            let start = quota_index_key(b'A', author, slotted_flag == 1, quota_cutoff_ms, &[0; 32]);
            iter.seek(&start).map_err(db_err)?;
            while let Some((k, v)) = iter.next().map_err(db_err)? {
                if k.len() != 74
                    || k.first() != Some(&b'A')
                    || k.get(1..33) != Some(author.as_slice())
                    || k.get(33) != Some(&slotted_flag)
                {
                    break;
                }
                let (Some(id_b), Some(eff_u32)) = (k.get(42..74), decode_u32_be(&v)) else {
                    break;
                };
                let Ok(id) = Hash::try_from(id_b) else {
                    break;
                };
                let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
                    return Ok(true);
                };
                let Ok(stmt) = Statement::decode_canonical(&raw) else {
                    return Ok(true);
                };
                if self.should_drop_author_stmt(author, budget, &stmt)? {
                    return Ok(true);
                }
                let eff = u64::from(eff_u32);
                if smallest_tail.is_none() {
                    smallest_tail = Some(eff);
                }
                total = total.saturating_add(eff);
            }
        }
        Ok(smallest_tail.is_some_and(|tail_eff| total.saturating_sub(tail_eff) >= budget))
    }

    fn sweep_author_locked(&self, author: &AccountId, budget: u64) -> Result<()> {
        let quota_cutoff_ms = self.quota_cutoff_ms()?;
        let mut changes = Vec::new();
        let mut quota_deltas: HashMap<(u8, [u8; 32]), i64> = HashMap::new();
        let mut global_delta: i64 = 0;

        let mut remaining_in_window: Vec<(u8, u64, Hash, u64)> = Vec::new();
        let mut in_window_total: u64 = 0;

        for &slotted_flag in &[0u8, 1u8] {
            let mut iter = self.db.iter(COL_BY_QUOTA).map_err(db_err)?;
            let start = quota_index_key(b'A', author, slotted_flag == 1, quota_cutoff_ms, &[0; 32]);
            iter.seek(&start).map_err(db_err)?;
            while let Some((k, v)) = iter.next().map_err(db_err)? {
                if k.len() != 74
                    || k.first() != Some(&b'A')
                    || k.get(1..33) != Some(author.as_slice())
                    || k.get(33) != Some(&slotted_flag)
                {
                    break;
                }
                let (Some(t_b), Some(id_b), Some(eff_u32)) =
                    (k.get(34..42), k.get(42..74), decode_u32_be(&v))
                else {
                    break;
                };
                let (Some(t), Ok(id)) = (decode_u64_be(t_b), Hash::try_from(id_b)) else {
                    break;
                };
                let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
                    changes.push((COL_BY_QUOTA, k, None));
                    continue;
                };
                let Ok(stmt) = Statement::decode_canonical(&raw) else {
                    changes.push((COL_BY_QUOTA, k, None));
                    continue;
                };
                if self.should_drop_author_stmt(author, budget, &stmt)? {
                    self.queue_delete_statement(
                        &id,
                        &stmt,
                        raw.len(),
                        quota_cutoff_ms,
                        true,
                        &mut changes,
                        &mut quota_deltas,
                        &mut global_delta,
                    )?;
                } else {
                    let eff = u64::from(eff_u32);
                    in_window_total = in_window_total.saturating_add(eff);
                    remaining_in_window.push((slotted_flag, t, id, eff));
                }
            }
        }

        // Trim tail if author's budget shrank.
        for (_, _, id, eff) in remaining_in_window {
            if in_window_total.saturating_sub(eff) < budget {
                break;
            }
            if let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)?
                && let Ok(stmt) = Statement::decode_canonical(&raw)
            {
                self.queue_delete_statement(
                    &id,
                    &stmt,
                    raw.len(),
                    quota_cutoff_ms,
                    true,
                    &mut changes,
                    &mut quota_deltas,
                    &mut global_delta,
                )?;
                in_window_total = in_window_total.saturating_sub(eff);
            }
        }

        let _ = self.apply_deltas_and_commit(changes, quota_deltas, global_delta)?;
        Ok(())
    }

    fn should_drop_mod_stmt(&self, space: &SpaceId, stmt: &Statement) -> Option<bool> {
        let space_live = self.chain.space_exists(space).ok()?;
        let mod_ok = self.chain.is_moderator(space, &stmt.body.author).ok()?;
        let signer_ok = self
            .chain
            .messaging_can_sign(&stmt.body.author, &stmt.signer)
            .ok()?;
        Some(!space_live || !mod_ok || !signer_ok)
    }

    fn moderation_needs_sweep(&self) -> Result<bool> {
        let mut iter = self.db.iter(COL_BY_QUOTA).map_err(db_err)?;
        iter.seek(b"M").map_err(db_err)?;
        while let Some((k, _)) = iter.next().map_err(db_err)? {
            if k.first() != Some(&b'M') || k.len() != 74 {
                break;
            }
            let (Some(sp_b), Some(id_b)) = (k.get(1..33), k.get(42..74)) else {
                break;
            };
            let (Ok(space), Ok(id)) = (SpaceId::try_from(sp_b), Hash::try_from(id_b)) else {
                break;
            };
            let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
                return Ok(true);
            };
            let Ok(stmt) = Statement::decode_canonical(&raw) else {
                return Ok(true);
            };
            if self.should_drop_mod_stmt(&space, &stmt) == Some(true) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn sweep_moderation_locked(&self) -> Result<()> {
        let quota_cutoff_ms = self.quota_cutoff_ms()?;
        let mut changes = Vec::new();
        let mut quota_deltas: HashMap<(u8, [u8; 32]), i64> = HashMap::new();
        let mut global_delta: i64 = 0;

        let mut iter = self.db.iter(COL_BY_QUOTA).map_err(db_err)?;
        iter.seek(b"M").map_err(db_err)?;
        while let Some((k, _)) = iter.next().map_err(db_err)? {
            if k.first() != Some(&b'M') || k.len() != 74 {
                break;
            }
            let (Some(sp_b), Some(id_b)) = (k.get(1..33), k.get(42..74)) else {
                break;
            };
            let (Ok(space), Ok(id)) = (SpaceId::try_from(sp_b), Hash::try_from(id_b)) else {
                break;
            };
            let Some(raw) = self.db.get(COL_OBJECTS, &id).map_err(db_err)? else {
                changes.push((COL_BY_QUOTA, k, None));
                continue;
            };
            let Ok(stmt) = Statement::decode_canonical(&raw) else {
                changes.push((COL_BY_QUOTA, k, None));
                continue;
            };
            if self.should_drop_mod_stmt(&space, &stmt) == Some(true) {
                self.queue_delete_statement(
                    &id,
                    &stmt,
                    raw.len(),
                    quota_cutoff_ms,
                    true,
                    &mut changes,
                    &mut quota_deltas,
                    &mut global_delta,
                )?;
            }
        }

        let _ = self.apply_deltas_and_commit(changes, quota_deltas, global_delta)?;
        Ok(())
    }

    fn apply_deltas_and_commit(
        &self,
        mut changes: Vec<Change>,
        quota_deltas: HashMap<(u8, [u8; 32]), i64>,
        global_delta: i64,
    ) -> Result<u64> {
        let cur_global = self.get_u64_total(KEY_GLOBAL_BYTES)?;
        if changes.is_empty() && quota_deltas.is_empty() && global_delta == 0 {
            return Ok(cur_global);
        }
        for ((k, owner), delta) in quota_deltas {
            if delta == 0 {
                continue;
            }
            let tk = quota_total_key(k, &owner);
            let next = self.get_u64_total(&tk)?.saturating_add_signed(delta);
            if next == 0 {
                changes.push((COL_TOTALS, tk, None));
            } else {
                changes.push((COL_TOTALS, tk, Some(next.to_be_bytes().to_vec())));
            }
        }
        let next_global = cur_global.saturating_add_signed(global_delta);
        if global_delta != 0 {
            changes.push((
                COL_TOTALS,
                KEY_GLOBAL_BYTES.to_vec(),
                Some(next_global.to_be_bytes().to_vec()),
            ));
        }
        self.db.commit(changes).map_err(db_err)?;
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

impl StatementStore for Store {
    fn submit_encoded(&self, raw: Vec<u8>, source: StatementSource) -> SubmitResult {
        self.submit_bytes(raw, source)
    }

    fn has_statement(&self, hash: &Hash) -> bool {
        self.has_statement_id(hash)
    }

    fn take_recent_statements(&self) -> Vec<(Hash, Vec<u8>)> {
        std::mem::take(&mut self.ingress.lock().recent)
    }
}
