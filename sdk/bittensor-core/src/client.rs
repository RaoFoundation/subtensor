//! Native chain access for the Rust SDK.
//!
//! The codec/runtime modules deliberately remain transport agnostic. `Client`
//! is the small blocking JSON-RPC layer that turns their metadata-driven SCALE
//! primitives into pinned reads, signed submissions, receipts, and block
//! streams. It uses rustls-backed `reqwest` with a shared internal executor for
//! cancellable I/O, while preserving the synchronous public API for Rust tests,
//! command-line programs, and foreign-language bindings alike.

#![allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

use codec::{Decode, Encode, MaxEncodedLen};
use reqwest::blocking::Client as HttpClient;
use serde_json::{json, Value as JsonValue};

use crate::codec::extrinsic::{era_birth, SignerPayload, TxParams};
use crate::codec::value::Value;
use crate::digest::{generate_extrinsic_proof, metadata_digest, ChainInfo};
use crate::error::CoreError;
use crate::keys::{
    is_hashed_crypto, is_pq_crypto, is_rotating_crypto, public_key_from_ss58, Keypair,
};
use crate::mlkem;
use crate::runtime::type_string::TypeSpec;
use crate::runtime::{Runtime, RuntimeApiMethodInfo, StorageInfo};

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const ENDPOINT_IDENTITY_TTL: Duration = Duration::from_secs(60);
#[cfg(test)]
#[path = "client_endpoint_tests.rs"]
mod endpoint_identity_tests;
#[cfg(test)]
#[path = "client_rpc_control_tests.rs"]
mod rpc_control_tests;
pub const DEFAULT_RECEIPT_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_ERA_PERIOD: u64 = 64;
/// The shield pallet accepts only short-lived inner transactions.
pub const MEV_SHIELD_ERA_PERIOD: u64 = 8;
const STORAGE_PAGE_SIZE: u64 = 1_000;
const RAO_PER_TAO: u128 = 1_000_000_000;
const NONCE_RETRY_LIMIT: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxWait {
    Submitted,
    Included,
    Finalized,
}

#[derive(Debug, Clone, Copy)]
pub struct TxSubmitOptions<'a> {
    pub nonce: Option<u64>,
    pub period: Option<u64>,
    pub wait: TxWait,
    pub timeout: Duration,
    pub cancelled: Option<&'a AtomicBool>,
}

impl Default for TxSubmitOptions<'_> {
    fn default() -> Self {
        Self {
            nonce: None,
            period: Some(DEFAULT_ERA_PERIOD),
            wait: TxWait::Included,
            timeout: DEFAULT_RECEIPT_TIMEOUT,
            cancelled: None,
        }
    }
}

/// A decoded block header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockHeader {
    pub hash: String,
    pub parent_hash: String,
    pub number: u64,
}

/// One subnet's small, commonly used read model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubnetInfo {
    pub netuid: u16,
    pub tempo: u16,
    pub burn_rao: u128,
    pub neuron_count: u16,
}

/// One V3 subnet hyperparameter entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubnetHyperparameter {
    pub name: String,
    pub value: SubnetHyperparameterValue,
}

/// Typed value variants returned by `SubnetInfoRuntimeApi.get_subnet_hyperparams_v3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubnetHyperparameterValue {
    Bool(bool),
    U16(u16),
    U32(u32),
    U64(u64),
    U128(u128),
    TaoBalance(u128),
    I32F32Bits(i64),
    U64F64Bits(u128),
}

/// Swap simulation returned by the runtime API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapQuote {
    pub tao_amount: u128,
    pub alpha_amount: u128,
    pub tao_fee: u128,
    pub alpha_fee: u128,
    pub tao_slippage: u128,
    pub alpha_slippage: u128,
}

/// A normalized dispatch failure. `semantic_code` is stable across wording
/// changes and is suitable for branching in callers and e2e assertions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchError {
    pub pallet: Option<String>,
    pub name: String,
    pub docs: Vec<String>,
    pub semantic_code: String,
}

impl std::fmt::Display for DispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.pallet {
            Some(pallet) => write!(f, "{pallet}.{}", self.name),
            None => write!(f, "{}", self.name),
        }
    }
}

/// Inclusion/finalization result for a submitted extrinsic.
#[derive(Debug, Clone)]
pub struct TxOutcome {
    pub success: bool,
    pub extrinsic_hash: String,
    pub block_hash: Option<String>,
    pub block_number: Option<u64>,
    pub extrinsic_index: Option<u32>,
    pub fee_rao: Option<u128>,
    pub events: Vec<Value>,
    pub error: Option<DispatchError>,
    pub message: String,
    pub data: BTreeMap<String, Value>,
}

/// How a Rust-owned signing plan should treat RFC-0078 metadata hashes.
#[derive(Debug, Clone)]
pub enum MetadataHashMode {
    Auto,
    Disabled,
    Explicit([u8; 32]),
}

/// Public signer identity supplied by a caller that will produce the
/// signature outside Rust. Rust still owns nonce/era/payload construction and
/// validates the returned signature before assembling bytes.
#[derive(Debug, Clone)]
pub struct ExternalSigner {
    pub ss58_address: String,
    pub public_key: [u8; 32],
    pub crypto_type: u8,
    pub requires_metadata_proof: bool,
}

/// Options that affect the exact signed payload. Defaults match the native
/// transaction executor so local and external signers share the same plan.
#[derive(Debug, Clone)]
pub struct ExternalSigningOptions {
    pub nonce: Option<u64>,
    pub period: Option<u64>,
    pub tip: u128,
    pub tip_asset_id: Option<u128>,
    pub metadata_hash: MetadataHashMode,
}

impl Default for ExternalSigningOptions {
    fn default() -> Self {
        Self {
            nonce: None,
            period: Some(DEFAULT_ERA_PERIOD),
            tip: 0,
            tip_asset_id: None,
            metadata_hash: MetadataHashMode::Auto,
        }
    }
}

/// Fully specified transaction signing plan for external signers. A submission
/// attempt consumes the plan and every clone, including on definite failure.
/// Create a fresh plan after rejection; reconcile uncertain delivery by hash.
#[derive(Clone)]
pub struct ExternalSigningPlan {
    lifecycle: Arc<ExternalPlanLifecycle>,
    pub call_data: Vec<u8>,
    pub signer_address: String,
    pub public_key: [u8; 32],
    pub crypto_type: u8,
    pub runtime: Arc<Runtime>,
    pub runtime_spec_version: u32,
    pub runtime_transaction_version: u32,
    pub reserved_nonce: bool,
    pub params: TxParams,
    pub payload: Vec<u8>,
    pub included_in_extrinsic: Vec<u8>,
    pub included_in_signed_data: Vec<u8>,
    pub signer_payload: SignerPayload,
    pub metadata_proof: Option<Vec<u8>>,
    pub chain_info: Option<ChainInfo>,
    pub fee_rao: Option<u128>,
    pub warnings: Vec<String>,
}

struct ExternalPlanLifecycle {
    gate: Mutex<()>,
    used: AtomicBool,
    owner: Arc<()>,
    reservation: Option<(String, u64)>,
}

impl ExternalPlanLifecycle {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, ()>, CoreError> {
        self.gate
            .lock()
            .map_err(|_| CoreError::Rpc("external signing plan lock is poisoned".into()))
    }
}

impl TxOutcome {
    fn pool_rejection(hash: String, message: String) -> Self {
        Self {
            success: false,
            extrinsic_hash: hash,
            block_hash: None,
            block_number: None,
            extrinsic_index: None,
            fee_rao: None,
            events: Vec::new(),
            error: None,
            message,
            data: BTreeMap::from([("submission_rejected".into(), Value::Bool(true))]),
        }
    }

    fn uncertain(hash: String, message: String) -> Self {
        let mut outcome = Self::pool_rejection(hash, message);
        outcome.data.clear();
        outcome
            .data
            .insert("submission_uncertain".into(), Value::Bool(true));
        outcome
    }
}

// Reorg-safe receipt tracking states. An inclusion is only final when the exact
// inclusion block is still canonical after finality reaches its height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InclusionFinalization {
    Finalized,
    Reorged,
}

fn classify_inclusion_finalization(
    inclusion_hash: &str,
    canonical_hash: Option<&str>,
    included_at: u64,
    finalized_at: u64,
) -> Option<InclusionFinalization> {
    match canonical_hash {
        Some(canonical) if canonical.eq_ignore_ascii_case(inclusion_hash) => {
            (finalized_at >= included_at).then_some(InclusionFinalization::Finalized)
        }
        _ => Some(InclusionFinalization::Reorged),
    }
}

/// The native Bittensor chain client.
pub struct Client {
    endpoints: Vec<String>,
    active_endpoint: RwLock<usize>,
    validated_endpoints: Mutex<HashMap<usize, Instant>>,
    http: HttpClient,
    next_id: AtomicU64,
    runtime: RwLock<Arc<Runtime>>,
    nonce_reservations: Mutex<NonceReservations>,
    genesis_hash: [u8; 32],
    ss58_format: u16,
}

/// An account's reservation epoch captured before submitting a transaction.
/// Retiring this observation cannot invalidate reservations from a later epoch.
#[derive(Clone)]
pub struct NonceObservation(String, u64, Arc<()>);

/// One immutable authority/nonce selection for an ordinary signature or both
/// signatures of a Shield submission. Authority is never reloaded between the
/// encrypted inner proof and its carrier proof.
struct SigningContext {
    runtime: Arc<Runtime>,
    params: TxParams,
    registered: Option<RegisteredSigningAuthority>,
}

struct RegisteredSigningAuthority {
    key: Keypair,
    generation: u64,
}

impl Client {
    /// Connect to a Substrate JSON-RPC endpoint. Websocket URLs are accepted for
    /// compatibility and are mapped to HTTP on the same host/port.
    pub fn connect(endpoint: impl Into<String>) -> Result<Self, CoreError> {
        Self::connect_many([endpoint.into()])
    }

    /// Connect to the first healthy endpoint, retaining the full ordered list
    /// for later failover. Websocket URLs are accepted for compatibility and
    /// are mapped to HTTP on the same host/port.
    pub fn connect_many<I, S>(endpoints: I) -> Result<Self, CoreError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let endpoints = normalized_endpoints(endpoints)?;
        let http = HttpClient::builder()
            // Each RPC applies its own budget; a zero timeout must also be
            // able to disable reqwest's default 30-second client timeout.
            .timeout(None)
            .build()
            .map_err(|error| CoreError::Rpc(format!("cannot build HTTP client: {error}")))?;
        let mut last_error = None;
        let mut bootstrap_result = None;
        for (index, endpoint) in endpoints.iter().enumerate() {
            let bootstrap = RpcBootstrap {
                endpoint: endpoint.clone(),
                http: http.clone(),
                next_id: AtomicU64::new(1),
            };
            let result = (|| {
                let ss58_format = bootstrap.ss58_format()?;
                let version = bootstrap.runtime_version()?;
                let metadata = bootstrap.metadata()?;
                let genesis_hash = parse_h256(&bootstrap.block_hash(Some(0))?)?;
                Ok((index, ss58_format, version, metadata, genesis_hash))
            })();
            match result {
                Ok(result) => {
                    bootstrap_result = Some(result);
                    break;
                }
                Err(error) => last_error = Some(error),
            }
        }
        let Some((active_index, ss58_format, version, metadata, genesis_hash)) = bootstrap_result
        else {
            return Err(
                last_error.unwrap_or_else(|| CoreError::Rpc("no endpoints supplied".into()))
            );
        };
        let runtime = Runtime::parse(
            &metadata,
            version.spec_version,
            version.transaction_version,
            ss58_format,
        )?;
        Ok(Self {
            endpoints,
            active_endpoint: RwLock::new(active_index),
            validated_endpoints: Mutex::new(HashMap::from([(active_index, Instant::now())])),
            http,
            next_id: AtomicU64::new(100),
            runtime: RwLock::new(Arc::new(runtime)),
            nonce_reservations: Mutex::new(NonceReservations::default()),
            genesis_hash,
            ss58_format,
        })
    }

    pub fn endpoint(&self) -> String {
        self.active_endpoint()
    }

    /// Stable names of the typed read helpers supplied by the native SDK.
    /// Generic [`Client::query`], [`Client::query_map`], and
    /// [`Client::runtime_call`] remain available for the full live metadata
    /// surface.
    pub fn read_catalog(&self) -> &'static [&'static str] {
        &[
            "balance",
            "existential_deposit",
            "subnets",
            "metagraph",
            "neurons",
            "subnet_hyperparameters",
            "stake",
            "quote_stake",
            "block_number",
            "block_time",
            "lease",
            "leases",
            "mev_shield_next_key",
            "proxies",
            "multisig",
            "identity",
            "subnet_identity",
            "children",
            "root_claim_type",
            "auto_stake",
        ]
    }

    pub fn ss58_format(&self) -> u16 {
        self.ss58_format
    }

    pub fn genesis_hash(&self) -> [u8; 32] {
        self.genesis_hash
    }

    pub fn runtime(&self) -> Result<Arc<Runtime>, CoreError> {
        self.runtime
            .read()
            .map_err(|_| CoreError::Rpc("runtime metadata lock is poisoned".into()))
            .map(|runtime| Arc::clone(&runtime))
    }

    fn active_endpoint(&self) -> String {
        let index = self.active_endpoint.read().map(|guard| *guard).unwrap_or(0);
        self.endpoints
            .get(index)
            .cloned()
            .or_else(|| self.endpoints.first().cloned())
            .unwrap_or_default()
    }

    fn set_active_endpoint(&self, index: usize) -> Result<(), CoreError> {
        let mut guard = self
            .active_endpoint
            .write()
            .map_err(|_| CoreError::Rpc("endpoint lock is poisoned".into()))?;
        *guard = index;
        Ok(())
    }

    fn endpoint_order(&self) -> Vec<(usize, String)> {
        let active = self.active_endpoint.read().map(|guard| *guard).unwrap_or(0);
        (0..self.endpoints.len())
            .map(|offset| {
                let index = (active + offset) % self.endpoints.len();
                (index, self.endpoints[index].clone())
            })
            .collect()
    }

    pub fn current_runtime(&self) -> Result<Arc<Runtime>, CoreError> {
        self.ensure_runtime_current()?;
        self.runtime()
    }

    // Explicit block reads must use that block's runtime, without replacing
    // the live cache with historical metadata.
    fn runtime_for_block(&self, block_hash: Option<&str>) -> Result<Arc<Runtime>, CoreError> {
        let Some(hash) = block_hash else {
            return self.current_runtime();
        };
        let version =
            parse_runtime_version(self.rpc_value("state_getRuntimeVersion", json!([hash]))?)?;
        let current = self.runtime()?;
        if current.spec_version == version.spec_version
            && current.transaction_version == version.transaction_version
        {
            return Ok(current);
        }
        let metadata = fetch_metadata(|method, params| {
            let mut params = params.as_array().cloned().unwrap_or_default();
            params.push(json!(hash));
            self.rpc_value(method, json!(params))
        })?;
        Ok(Arc::new(Runtime::parse(
            &metadata,
            version.spec_version,
            version.transaction_version,
            self.ss58_format,
        )?))
    }

    /// Refresh metadata after a runtime upgrade. Returns true when the cached
    /// runtime changed.
    pub fn refresh_runtime(&self) -> Result<bool, CoreError> {
        let version = self.runtime_version()?;
        let mut guard = self
            .runtime
            .write()
            .map_err(|_| CoreError::Rpc("runtime metadata lock is poisoned".into()))?;
        if guard.spec_version == version.spec_version
            && guard.transaction_version == version.transaction_version
        {
            return Ok(false);
        }
        let metadata = self.metadata()?;
        let next = Runtime::parse(
            &metadata,
            version.spec_version,
            version.transaction_version,
            self.ss58_format,
        )?;
        *guard = Arc::new(next);
        Ok(true)
    }

    fn ensure_runtime_current(&self) -> Result<bool, CoreError> {
        let version = self.runtime_version()?;
        let current = self.runtime()?;
        if current.spec_version == version.spec_version
            && current.transaction_version == version.transaction_version
        {
            return Ok(false);
        }
        self.refresh_runtime()
    }

    /// Escape hatch for node RPCs not yet wrapped by the SDK.
    pub fn rpc_value(&self, method: &str, params: JsonValue) -> Result<JsonValue, CoreError> {
        self.rpc_value_with_options(method, params, None, None)
    }

    /// Apply one deadline across endpoint validation and failover. `None` keeps
    /// the default per-request timeout; zero disables the timeout. Cancellation
    /// drops in-flight network I/O and prevents any further endpoint attempts.
    pub fn rpc_value_with_options(
        &self,
        method: &str,
        params: JsonValue,
        timeout: Option<Duration>,
        cancelled: Option<&AtomicBool>,
    ) -> Result<JsonValue, CoreError> {
        let control = RpcRequestControl::new(timeout, cancelled)?;
        let mut last_error = None;
        for (index, endpoint) in self.endpoint_order() {
            control.check()?;
            // A fallback must establish the same chain identity before it sees
            // any application request, especially a signed transaction.
            if let Err(error) = self.validate_endpoint_genesis(index, &endpoint, &control) {
                control.check()?;
                last_error = Some(error);
                continue;
            }
            let result = rpc_request_controlled(
                &self.http,
                &endpoint,
                self.next_id.fetch_add(1, Ordering::Relaxed),
                method,
                params.clone(),
                &control,
            );
            control.check()?;
            match result {
                Ok(value) => {
                    self.set_active_endpoint(index)?;
                    return Ok(value);
                }
                Err(error)
                    if is_transport_rpc_error(&error) && !method.starts_with("author_submit") =>
                {
                    self.validated_endpoints
                        .lock()
                        .map_err(|_| CoreError::Rpc("endpoint validation lock is poisoned".into()))?
                        .remove(&index);
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        let error = last_error.unwrap_or_else(|| CoreError::Rpc("all endpoints failed".into()));
        if method.starts_with("author_submit") {
            return Err(CoreError::Rpc(format!("submission not sent: {error}")));
        }
        Err(error)
    }

    fn validate_endpoint_genesis(
        &self,
        index: usize,
        endpoint: &str,
        control: &RpcRequestControl<'_>,
    ) -> Result<(), CoreError> {
        control.check()?;
        if self
            .validated_endpoints
            .lock()
            .map_err(|_| CoreError::Rpc("endpoint validation lock is poisoned".into()))?
            .get(&index)
            .is_some_and(|validated| validated.elapsed() < ENDPOINT_IDENTITY_TTL)
        {
            return Ok(());
        }
        let value = rpc_request_controlled(
            &self.http,
            endpoint,
            self.next_id.fetch_add(1, Ordering::Relaxed),
            "chain_getBlockHash",
            json!([0]),
            control,
        )?;
        control.check()?;
        let genesis = parse_h256(json_string(&value, "endpoint genesis hash")?)?;
        if genesis != self.genesis_hash {
            return Err(CoreError::Rpc(format!(
                "endpoint {endpoint} belongs to another chain"
            )));
        }
        self.validated_endpoints
            .lock()
            .map_err(|_| CoreError::Rpc("endpoint validation lock is poisoned".into()))?
            .insert(index, Instant::now());
        Ok(())
    }

    fn runtime_version(&self) -> Result<RuntimeVersion, CoreError> {
        parse_runtime_version(self.rpc_value("state_getRuntimeVersion", json!([]))?)
    }

    fn metadata(&self) -> Result<Vec<u8>, CoreError> {
        fetch_metadata(|method, params| self.rpc_value(method, params))
    }

    pub fn block_hash(&self, block: Option<u64>) -> Result<String, CoreError> {
        let params = block.map_or_else(|| json!([]), |number| json!([number]));
        let value = self.rpc_value("chain_getBlockHash", params)?;
        Ok(json_string(&value, "chain_getBlockHash result")?.to_string())
    }

    fn canonical_block_hash(&self, block: u64) -> Result<Option<String>, CoreError> {
        let value = self.rpc_value("chain_getBlockHash", json!([block]))?;
        match value {
            JsonValue::Null => Ok(None),
            JsonValue::String(hash) => Ok(Some(hash)),
            other => Err(CoreError::Rpc(format!(
                "chain_getBlockHash returned {other}, expected a hash or null"
            ))),
        }
    }

    pub fn finalized_head(&self) -> Result<String, CoreError> {
        let value = self.rpc_value("chain_getFinalizedHead", json!([]))?;
        Ok(json_string(&value, "chain_getFinalizedHead result")?.to_string())
    }

    pub fn header(&self, block_hash: Option<&str>) -> Result<BlockHeader, CoreError> {
        let params = block_hash.map_or_else(|| json!([]), |hash| json!([hash]));
        let value = self.rpc_value("chain_getHeader", params)?;
        let (number, parent_hash) = parse_header_fields(&value)?;
        let hash = match block_hash {
            Some(hash) => hash.to_string(),
            None => self.block_hash(Some(number))?,
        };
        Ok(BlockHeader {
            hash,
            parent_hash,
            number,
        })
    }

    /// Best-head poll for [`BlockStream`]: fetch the canonical hash (a second
    /// RPC call) only when the head has advanced past `last`.
    fn best_header_past(&self, last: Option<u64>) -> Result<Option<BlockHeader>, CoreError> {
        let value = self.rpc_value("chain_getHeader", json!([]))?;
        let (number, parent_hash) = parse_header_fields(&value)?;
        if last.is_some_and(|last| number <= last) {
            return Ok(None);
        }
        let hash = self.block_hash(Some(number))?;
        Ok(Some(BlockHeader {
            hash,
            parent_hash,
            number,
        }))
    }

    pub fn block_number(&self) -> Result<u64, CoreError> {
        self.header(None).map(|header| header.number)
    }

    pub fn block_time(&self) -> Result<Duration, CoreError> {
        let millis = as_u128(&self.constant("Aura", "SlotDuration")?)
            .ok_or_else(|| CoreError::Codec("Aura.SlotDuration is not an integer".into()))?;
        let millis = u64::try_from(millis)
            .map_err(|_| CoreError::Codec("Aura.SlotDuration does not fit u64".into()))?;
        Ok(Duration::from_millis(millis.max(1)))
    }

    /// Polling block stream. HTTP and websocket endpoints therefore expose the
    /// same API; callers do not need an async runtime merely to follow heads.
    ///
    /// The poll interval adapts to the chain's slot duration (a quarter of a
    /// slot, clamped to 50ms..3s): an idle mainnet follower costs the node
    /// about one cheap RPC call every 3 seconds, while fast-blocks local
    /// chains are still polled every ~62ms.
    pub fn blocks(&self, finalized: bool) -> BlockStream<'_> {
        let poll_interval = (self.block_time().unwrap_or_else(|_| Duration::from_secs(1)) / 4)
            .clamp(Duration::from_millis(50), Duration::from_secs(3));
        BlockStream {
            client: self,
            finalized,
            last_number: None,
            last_finalized_hash: None,
            poll_interval,
        }
    }

    pub fn at(&self, block: Option<u64>) -> Result<Snapshot<'_>, CoreError> {
        let hash = self.block_hash(block)?;
        let number = self.header(Some(&hash))?.number;
        Ok(Snapshot {
            client: self,
            block_hash: hash,
            block_number: number,
        })
    }

    pub fn compose_call(
        &self,
        pallet: &str,
        function: &str,
        params: &Value,
    ) -> Result<Vec<u8>, CoreError> {
        self.current_runtime()?
            .compose_call(pallet, function, params)
    }

    pub fn decode_call(&self, data: &[u8]) -> Result<Value, CoreError> {
        self.current_runtime()?
            .decode_spec(&TypeSpec::Call, data, true)
    }

    pub fn decode_scale(&self, type_name: &str, data: &[u8]) -> Result<Value, CoreError> {
        let runtime = self.current_runtime()?;
        if type_name == "Call" {
            return runtime.decode_spec(&TypeSpec::Call, data, true);
        }
        let type_id = runtime
            .type_id_of(type_name)
            .ok_or_else(|| CoreError::NotInRuntime(format!("type {type_name}")))?;
        runtime.decode_spec(&TypeSpec::Id(type_id), data, true)
    }

    pub fn constant(&self, pallet: &str, name: &str) -> Result<Value, CoreError> {
        let runtime = self.current_runtime()?;
        let info = runtime
            .constant(pallet, name)
            .cloned()
            .ok_or_else(|| CoreError::NotInRuntime(format!("constant {pallet}.{name}")))?;
        runtime.decode_spec(&TypeSpec::Id(info.ty), &info.value, true)
    }

    pub fn query(
        &self,
        pallet: &str,
        storage: &str,
        params: &[Value],
        block_hash: Option<&str>,
    ) -> Result<Value, CoreError> {
        let runtime = self.runtime_for_block(block_hash)?;
        self.query_with_runtime(&runtime, pallet, storage, params, block_hash)
    }

    fn query_with_runtime(
        &self,
        runtime: &Runtime,
        pallet: &str,
        storage: &str,
        params: &[Value],
        block_hash: Option<&str>,
    ) -> Result<Value, CoreError> {
        let info = storage_info(runtime, pallet, storage)?;
        let key = runtime.storage_key(&info, params)?;
        let raw = self.storage_raw(&key, block_hash)?;
        decode_storage(runtime, &info, raw.as_deref())
    }

    pub fn query_batch(
        &self,
        pallet: &str,
        storage: &str,
        param_sets: &[Vec<Value>],
        block_hash: Option<&str>,
    ) -> Result<Vec<Value>, CoreError> {
        if param_sets.is_empty() {
            return Ok(Vec::new());
        }
        let runtime = self.runtime_for_block(block_hash)?;
        let info = storage_info(&runtime, pallet, storage)?;
        let mut keys = Vec::with_capacity(param_sets.len());
        for params in param_sets {
            keys.push(runtime.storage_key(&info, params)?);
        }
        let values = self.storage_batch_raw(&keys, block_hash)?;
        values
            .iter()
            .map(|raw| decode_storage(&runtime, &info, raw.as_deref()))
            .collect()
    }

    pub fn query_map(
        &self,
        pallet: &str,
        storage: &str,
        fixed_params: &[Value],
        block_hash: Option<&str>,
    ) -> Result<Vec<(Value, Value)>, CoreError> {
        let runtime = self.runtime_for_block(block_hash)?;
        let info = storage_info(&runtime, pallet, storage)?;
        if fixed_params.len() > info.key_types.len() {
            return Err(CoreError::Codec(format!(
                "{pallet}.{storage} has {} key parts, got {} fixed params",
                info.key_types.len(),
                fixed_params.len()
            )));
        }
        let prefix = runtime.storage_key(&info, fixed_params)?;
        let keys = self.storage_keys_paged(&prefix, block_hash)?;
        let raws = self.storage_batch_raw(&keys, block_hash)?;
        let mut rows = Vec::with_capacity(keys.len());
        for (key, raw) in keys.iter().zip(raws.iter()) {
            let decoded_key = runtime.decode_storage_key_params(&info, key, fixed_params.len())?;
            let key_value = match decoded_key.as_slice() {
                [] => Value::Tuple(Vec::new()),
                [one] => one.clone(),
                many => Value::Tuple(many.to_vec()),
            };
            rows.push((key_value, decode_storage(&runtime, &info, raw.as_deref())?));
        }
        Ok(rows)
    }

    pub fn runtime_call(
        &self,
        api: &str,
        method: &str,
        params: &[Value],
        block_hash: Option<&str>,
    ) -> Result<Value, CoreError> {
        let runtime = self.runtime_for_block(block_hash)?;
        let method_info = runtime_api_method(&runtime, api, method)?.clone();
        if method_info.inputs.len() != params.len() {
            return Err(CoreError::Codec(format!(
                "{api}.{method} expects {} params, got {}",
                method_info.inputs.len(),
                params.len()
            )));
        }
        let mut encoded = Vec::new();
        for (input, value) in method_info.inputs.iter().zip(params.iter()) {
            runtime.encode_id(input.ty, value, &mut encoded)?;
        }
        let mut rpc_params = vec![
            JsonValue::String(format!("{api}_{method}")),
            JsonValue::String(hex_prefixed(&encoded)),
        ];
        if let Some(hash) = block_hash {
            rpc_params.push(JsonValue::String(hash.to_string()));
        }
        let result = self.rpc_value("state_call", JsonValue::Array(rpc_params))?;
        let bytes = decode_hex(json_string(&result, "state_call result")?)?;
        runtime.decode_spec(&TypeSpec::Id(method_info.output), &bytes, true)
    }

    pub fn account_next_index(&self, address: &str) -> Result<u64, CoreError> {
        self.account_next_index_remote(address)
    }

    fn account_next_index_remote(&self, address: &str) -> Result<u64, CoreError> {
        let value = self.rpc_value("system_accountNextIndex", json!([address]))?;
        json_u64(&value)
    }

    fn reserve_nonce(&self, address: &str) -> Result<u64, CoreError> {
        self.reserve_nonces(address, 1)
    }

    /// Atomically reserve consecutive nonces, including detached plans and the
    /// carrier/inner pair of a shielded submission. Reservations survive an
    /// uncertain submission outcome; reconcile the chain and pending pool before
    /// recovering an unused range with a fresh client.
    pub fn reserve_nonces(&self, address: &str, count: u64) -> Result<u64, CoreError> {
        if count == 0 {
            return Err(CoreError::Policy(
                "nonce reservation count must be positive".into(),
            ));
        }
        let account = nonce_account_key(address)?;
        let mut reservations = self
            .nonce_reservations
            .lock()
            .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
        // Inclusion cleanup must not race a nonce sampled before that inclusion.
        let chain_next = self.account_next_index_remote(address)?;
        reservations.reserve(account, chain_next, count)
    }

    // Capture the reservation epoch before transmission. A delayed duplicate
    // receipt must not clear a new reservation after an account was reaped.
    fn nonce_observation(&self, extrinsic: &[u8]) -> Option<NonceObservation> {
        let decoded = self
            .runtime()
            .ok()?
            .decode_extrinsic(extrinsic, true)
            .ok()?;
        let address = field(&decoded, "address")?;
        let address = field(address, "Id").unwrap_or(address);
        let account = if let Some(raw) = field(address, "Raw").and_then(value_bytes) {
            hex_prefixed(raw.get(..32)?)
        } else if let Some(bytes) = value_bytes(address).filter(|bytes| bytes.len() == 32) {
            hex_prefixed(&bytes)
        } else {
            nonce_account_key(as_str(address)?).ok()?
        };
        let nonce = u64::try_from(as_u128(field(&decoded, "nonce")?)?).ok()?;
        let token = self
            .nonce_reservations
            .lock()
            .ok()?
            .tokens
            .get(&account)?
            .clone();
        Some(NonceObservation(account, nonce, token))
    }

    /// Capture the reservation epoch before a client transports an extrinsic.
    /// This also covers encrypted inner extrinsics whose receipts are followed
    /// outside the native transport.
    pub fn observe_nonce(
        &self,
        address: &str,
        nonce: u64,
    ) -> Result<Option<NonceObservation>, CoreError> {
        let account = nonce_account_key(address)?;
        let reservations = self
            .nonce_reservations
            .lock()
            .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
        Ok(reservations
            .tokens
            .get(&account)
            .cloned()
            .map(|token| NonceObservation(account, nonce, token)))
    }

    /// Retire an observed nonce only after verifying its extrinsic's inclusion.
    /// Dispatch failures also consume the nonce. Missing or uncertain receipts
    /// must not call this method; later reservations are retained automatically.
    pub fn nonce_included(&self, observation: &NonceObservation) -> Result<(), CoreError> {
        let mut reservations = self
            .nonce_reservations
            .lock()
            .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
        reservations.included(&observation.0, observation.1, &observation.2);
        Ok(())
    }

    fn retire_included_nonce(&self, observation: Option<NonceObservation>, outcome: &TxOutcome) {
        if outcome.block_hash.is_some() {
            if let Some(observation) = observation {
                let _ = self.nonce_included(&observation);
            }
        }
    }

    /// Reset this account's local reservation floor to the current pending-pool
    /// nonce. Use only after reconciling every detached or shielded transaction;
    /// an uncertain timeout or abort alone does not make its nonce reusable.
    pub fn invalidate_nonce(&self, address: &str) -> Result<(), CoreError> {
        let account = nonce_account_key(address)?;
        let chain_next = self.account_next_index_remote(address)?;
        let mut reservations = self
            .nonce_reservations
            .lock()
            .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
        reservations.invalidate_external_plans(&account, 0, u64::MAX);
        reservations.released.remove(&account);
        reservations.tokens.insert(account.clone(), Arc::new(()));
        reservations.floors.insert(account, chain_next);
        Ok(())
    }

    fn release_nonce(&self, address: &str, nonce: u64) -> Result<(), CoreError> {
        self.release_nonces(address, nonce, 1)
    }

    /// Release an unused reservation only after a definite pre-submission
    /// failure or pool rejection. Never use this for uncertain delivery.
    pub fn release_nonces(&self, address: &str, nonce: u64, count: u64) -> Result<(), CoreError> {
        let account = nonce_account_key(address)?;
        let mut reservations = self
            .nonce_reservations
            .lock()
            .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
        reservations.release(account, nonce, count);
        Ok(())
    }

    /// Chain constants used for RFC-0078 metadata hashes and Ledger proofs.
    pub fn chain_info(&self) -> Result<ChainInfo, CoreError> {
        let runtime = self.current_runtime()?;
        self.chain_info_for_runtime(&runtime)
    }

    fn chain_info_for_runtime(&self, runtime: &Runtime) -> Result<ChainInfo, CoreError> {
        let spec_name = self
            .runtime_version()
            .map(|version| version.spec_name)
            .unwrap_or_else(|_| "node-subtensor".into());
        let properties = match self.rpc_value("system_properties", json!([])) {
            Ok(properties) => properties,
            Err(CoreError::Rpc(_)) => JsonValue::Object(Default::default()),
            Err(error) => return Err(error),
        };
        let base58_prefix = property_u64(
            &properties,
            &["ss58Format", "ss58Prefix"],
            u64::from(runtime.ss58_format),
        )?;
        let decimals = property_u64(&properties, &["tokenDecimals", "decimals"], 9)?;
        Ok(ChainInfo {
            spec_version: runtime.spec_version,
            spec_name,
            base58_prefix: u16::try_from(base58_prefix).map_err(|_| {
                CoreError::Rpc(format!("ss58 prefix {base58_prefix} does not fit u16"))
            })?,
            decimals: u8::try_from(decimals).map_err(|_| {
                CoreError::Rpc(format!("token decimals {decimals} does not fit u8"))
            })?,
            token_symbol: property_string(&properties, &["tokenSymbol", "symbol"], "TAO"),
        })
    }

    fn tx_params_for_external(
        &self,
        runtime: &Runtime,
        signer: &ExternalSigner,
        options: ExternalSigningOptions,
    ) -> Result<(TxParams, Option<ChainInfo>), CoreError> {
        let nonce = match options.nonce {
            Some(nonce) => nonce,
            None => self.reserve_nonce(&signer.ss58_address)?,
        };
        let current = self.block_number()?;
        let (era, era_block_hash) = match options.period {
            Some(period) if period > 0 => {
                let (era, birth) = stored_mortal_era(period, current);
                let hash = parse_h256(&self.block_hash(Some(birth))?)?;
                (era, hash)
            }
            _ => (Value::str("00"), self.genesis_hash),
        };
        let (metadata_hash, chain_info) = self.metadata_hash_for_runtime(
            runtime,
            options.metadata_hash,
            signer.requires_metadata_proof,
        )?;
        Ok((
            TxParams {
                era,
                nonce,
                tip: options.tip,
                tip_asset_id: options.tip_asset_id,
                genesis_hash: self.genesis_hash,
                era_block_hash,
                metadata_hash,
            },
            chain_info,
        ))
    }

    fn metadata_hash_for_runtime(
        &self,
        runtime: &Runtime,
        mode: MetadataHashMode,
        requires_metadata_proof: bool,
    ) -> Result<(Option<[u8; 32]>, Option<ChainInfo>), CoreError> {
        let default_metadata_hash = requires_metadata_proof
            || runtime
                .extrinsic
                .signed_extensions
                .iter()
                .any(|ext| ext.identifier == "CheckMetadataHash");
        let mut chain_info = None;
        let metadata_hash = match mode {
            MetadataHashMode::Explicit(hash) => Some(hash),
            MetadataHashMode::Disabled if requires_metadata_proof => {
                return Err(CoreError::Policy(
                    "metadataHash cannot be disabled for a signer that requires metadata proof"
                        .into(),
                ));
            }
            MetadataHashMode::Disabled => None,
            MetadataHashMode::Auto if default_metadata_hash => {
                let info = self.chain_info_for_runtime(runtime)?;
                let digest = metadata_digest(&runtime.metadata_bytes, &info)?;
                chain_info = Some(info);
                Some(digest)
            }
            MetadataHashMode::Auto => None,
        };
        if requires_metadata_proof && chain_info.is_none() {
            chain_info = Some(self.chain_info_for_runtime(runtime)?);
        }
        Ok((metadata_hash, chain_info))
    }

    /// Create the exact payload an external signer must sign.
    pub fn external_signing_plan(
        &self,
        call_data: &[u8],
        signer: ExternalSigner,
        options: ExternalSigningOptions,
    ) -> Result<ExternalSigningPlan, CoreError> {
        let (nonce, lifecycle) = match options.nonce {
            Some(nonce) => (
                nonce,
                Arc::new(ExternalPlanLifecycle {
                    gate: Mutex::new(()),
                    used: AtomicBool::new(false),
                    owner: Arc::clone(
                        &self
                            .nonce_reservations
                            .lock()
                            .map_err(|_| {
                                CoreError::Rpc("nonce reservation lock is poisoned".into())
                            })?
                            .owner,
                    ),
                    reservation: None,
                }),
            ),
            None => {
                let account = nonce_account_key(&signer.ss58_address)?;
                let mut reservations = self
                    .nonce_reservations
                    .lock()
                    .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
                let chain_next = self.account_next_index_remote(&signer.ss58_address)?;
                reservations.reserve_external(account, chain_next)?
            }
        };
        let result = self.external_signing_plan_at(
            call_data,
            signer,
            ExternalSigningOptions {
                nonce: Some(nonce),
                ..options
            },
            Arc::clone(&lifecycle),
        );
        match result {
            Ok(plan) => Ok(plan),
            Err(error) => {
                self.release_external_reservation(&lifecycle)?;
                Err(error)
            }
        }
    }

    fn external_signing_plan_at(
        &self,
        call_data: &[u8],
        signer: ExternalSigner,
        options: ExternalSigningOptions,
        lifecycle: Arc<ExternalPlanLifecycle>,
    ) -> Result<ExternalSigningPlan, CoreError> {
        if !matches!(
            signer.crypto_type,
            crate::keys::CRYPTO_ED25519 | crate::keys::CRYPTO_SR25519 | crate::keys::CRYPTO_ECDSA
        ) {
            return Err(CoreError::Crypto(
                "unsupported external signer crypto type".into(),
            ));
        }
        let address_key = public_key_from_ss58(&signer.ss58_address)?;
        if address_key != signer.public_key {
            return Err(CoreError::Crypto(
                "signer public key does not match signer address".into(),
            ));
        }
        let runtime = self.current_runtime()?;
        let reserved_nonce = lifecycle.reservation.is_some();
        let (params, chain_info) = self.tx_params_for_external(&runtime, &signer, options)?;
        let (included_in_extrinsic, included_in_signed_data) =
            runtime.signature_payload_parts(&params)?;
        let metadata_proof = if signer.requires_metadata_proof {
            let info = chain_info.as_ref().ok_or_else(|| {
                CoreError::Codec("chain info is required for metadata proof".into())
            })?;
            Some(generate_extrinsic_proof(
                call_data,
                &included_in_extrinsic,
                &included_in_signed_data,
                &runtime.metadata_bytes,
                info,
            )?)
        } else {
            None
        };
        let payload = runtime.signature_payload(call_data, &params)?;
        let signer_payload = runtime.signer_payload(&signer.ss58_address, call_data, &params)?;
        let mut warnings = Vec::new();
        let fee_rao = match self.estimate_fee_for_plan(
            &runtime,
            call_data,
            signer.public_key,
            signer.crypto_type,
            &params,
        ) {
            Ok(fee) => Some(fee),
            Err(error) => {
                warnings.push(format!("could not estimate fee: {error}"));
                None
            }
        };
        Ok(ExternalSigningPlan {
            lifecycle,
            call_data: call_data.to_vec(),
            signer_address: signer.ss58_address,
            public_key: signer.public_key,
            crypto_type: signer.crypto_type,
            runtime: Arc::clone(&runtime),
            runtime_spec_version: runtime.spec_version,
            runtime_transaction_version: runtime.transaction_version,
            reserved_nonce,
            params,
            payload,
            included_in_extrinsic,
            included_in_signed_data,
            signer_payload,
            metadata_proof,
            chain_info,
            fee_rao,
            warnings,
        })
    }

    /// Quote with a dummy signature. This read-only operation remains available
    /// after a plan is consumed and never reactivates its nonce reservation.
    pub fn estimate_fee_external_plan(
        &self,
        plan: &ExternalSigningPlan,
    ) -> Result<u128, CoreError> {
        self.estimate_fee_for_plan(
            &plan.runtime,
            &plan.call_data,
            plan.public_key,
            plan.crypto_type,
            &plan.params,
        )
    }

    fn estimate_fee_for_plan(
        &self,
        runtime: &Runtime,
        call_data: &[u8],
        public_key: [u8; 32],
        crypto_type: u8,
        params: &TxParams,
    ) -> Result<u128, CoreError> {
        let signature = vec![
            0u8;
            if crypto_type == crate::keys::CRYPTO_ECDSA {
                65
            } else {
                64
            }
        ];
        let (extrinsic, _) = runtime.encode_signed_extrinsic(
            call_data,
            public_key,
            &signature,
            crypto_type,
            params,
        )?;
        self.payment_query_fee(&extrinsic)
    }

    pub fn assemble_external_extrinsic(
        &self,
        plan: &ExternalSigningPlan,
        signature: &[u8],
        crypto_type: Option<u8>,
    ) -> Result<(Vec<u8>, String), CoreError> {
        let _lifecycle = plan.lifecycle.lock()?;
        // Keep invalidation from racing assembly. A released plan must not
        // produce bytes authorizing a nonce now owned by a different plan.
        let reservations = self
            .nonce_reservations
            .lock()
            .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
        reservations.check_external_plan(plan)?;
        self.encode_external_extrinsic(plan, signature, crypto_type)
    }

    fn encode_external_extrinsic(
        &self,
        plan: &ExternalSigningPlan,
        signature: &[u8],
        crypto_type: Option<u8>,
    ) -> Result<(Vec<u8>, String), CoreError> {
        let signature_crypto_type = crypto_type.unwrap_or(plan.crypto_type);
        if signature_crypto_type != plan.crypto_type {
            return Err(CoreError::Crypto(
                "signature crypto type does not match the Rust signing plan".into(),
            ));
        }
        if !crate::keys::verify_strict(
            &plan.payload,
            signature,
            &plan.signer_address,
            plan.crypto_type,
        )? {
            return Err(CoreError::Crypto(
                "external signature does not verify against the Rust signing plan".into(),
            ));
        }
        let (extrinsic, hash) = plan.runtime.encode_signed_extrinsic(
            &plan.call_data,
            plan.public_key,
            signature,
            signature_crypto_type,
            &plan.params,
        )?;
        Ok((extrinsic, hex_prefixed(&hash)))
    }

    pub fn submit_external(
        &self,
        plan: &ExternalSigningPlan,
        signature: &[u8],
        crypto_type: Option<u8>,
        wait: TxWait,
        timeout: Duration,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_external_with_cancel(plan, signature, crypto_type, wait, timeout, None)
    }

    pub fn submit_external_with_cancel(
        &self,
        plan: &ExternalSigningPlan,
        signature: &[u8],
        crypto_type: Option<u8>,
        wait: TxWait,
        timeout: Duration,
        cancelled: Option<&AtomicBool>,
    ) -> Result<TxOutcome, CoreError> {
        {
            let _lifecycle = plan.lifecycle.lock()?;
            let reservations = self
                .nonce_reservations
                .lock()
                .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
            reservations.check_external_plan(plan)?;
            // Clones share this flag, including explicit-nonce plans, so only
            // one caller can submit or release this plan's reservation.
            if plan.lifecycle.used.swap(true, Ordering::AcqRel) {
                return Err(CoreError::Policy(
                    "external signing plan is no longer usable".into(),
                ));
            }
        }
        if let Err(error) = check_cancelled_before_submission(cancelled) {
            self.release_external_plan(plan)?;
            return Err(error);
        }
        let (extrinsic, hash) = match self.encode_external_extrinsic(plan, signature, crypto_type) {
            Ok(signed) => signed,
            Err(error) => {
                self.release_external_plan(plan)?;
                return Err(error);
            }
        };
        let outcome = match self
            .submit_encoded_with_wait_cancelled(&extrinsic, hash, wait, timeout, cancelled)
        {
            Ok(outcome) => outcome,
            Err(error) if is_cancelled_before_submission_error(&error) => {
                self.release_external_plan(plan)?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        if plan.lifecycle.reservation.is_some() && is_definite_rejection(&outcome) {
            self.release_external_plan(plan)?;
        }
        Ok(outcome)
    }

    pub(crate) fn release_external_plan(
        &self,
        plan: &ExternalSigningPlan,
    ) -> Result<(), CoreError> {
        self.release_external_reservation(&plan.lifecycle)
    }

    /// Permanently abandon an unused detached plan and release only its nonce.
    /// The caller must know that no signed transaction derived from this plan
    /// was broadcast outside this client. Submission attempts, even uncertain
    /// ones, consume the plan and cannot be cancelled through this method.
    pub fn cancel_external_signing_plan(
        &self,
        plan: &ExternalSigningPlan,
    ) -> Result<(), CoreError> {
        let _lifecycle = plan.lifecycle.lock()?;
        let mut reservations = self
            .nonce_reservations
            .lock()
            .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
        if !Arc::ptr_eq(&reservations.owner, &plan.lifecycle.owner) {
            return Err(CoreError::Policy(
                "external signing plan belongs to another client".into(),
            ));
        }
        reservations.check_external_plan(plan)?;
        if plan
            .lifecycle
            .used
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(CoreError::Policy(
                "external signing plan is no longer usable".into(),
            ));
        }
        if let Some((account, nonce)) = &plan.lifecycle.reservation {
            reservations.release(account.clone(), *nonce, 1);
        }
        Ok(())
    }

    fn release_external_reservation(
        &self,
        lifecycle: &Arc<ExternalPlanLifecycle>,
    ) -> Result<(), CoreError> {
        let mut reservations = self
            .nonce_reservations
            .lock()
            .map_err(|_| CoreError::Rpc("nonce reservation lock is poisoned".into()))?;
        // The nonce may already have been invalidated and reassigned. An old
        // plan must never release its successor's reservation.
        if reservations.owns_external_reservation(lifecycle) {
            if let Some((account, nonce)) = &lifecycle.reservation {
                reservations.release(account.clone(), *nonce, 1);
            }
        }
        Ok(())
    }

    /// Sign without submitting. Returns `(encoded extrinsic, 0x hash)`.
    /// Registered accounts require the current confirmed nonce and no pending
    /// transaction. ML-DSA authority is selected from finalized state.
    pub fn sign_extrinsic(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        nonce: u64,
        period: Option<u64>,
    ) -> Result<(Vec<u8>, String), CoreError> {
        self.sign_extrinsic_with_metadata_hash(
            call_data,
            signer,
            nonce,
            period,
            MetadataHashMode::Auto,
        )
    }

    /// Sign with an explicit metadata-hash mode. `Disabled` supports development
    /// runtimes that declare `CheckMetadataHash` without embedding its digest.
    /// The ordinary signing API continues to bind metadata automatically.
    pub fn sign_extrinsic_with_metadata_hash(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        nonce: u64,
        period: Option<u64>,
        metadata_hash: MetadataHashMode,
    ) -> Result<(Vec<u8>, String), CoreError> {
        let context = self.prepare_signing(signer, Some(nonce), period, false, metadata_hash)?;
        self.sign_prepared(call_data, signer, &context, 0)
    }

    fn prepare_signing(
        &self,
        signer: &Keypair,
        requested_nonce: Option<u64>,
        period: Option<u64>,
        _shielded: bool,
        metadata_hash: MetadataHashMode,
    ) -> Result<SigningContext, CoreError> {
        let runtime = self.current_runtime()?;
        let mut registered = None;
        let stateless = crate::keys::is_fixed_pq_crypto(signer.crypto_type());
        let nonce = if stateless {
            if !runtime.supports_mldsa_profile(signer.mldsa_profile()?) {
                return Err(CoreError::Policy(
                    "runtime does not support registration-free post-quantum accounts".into(),
                ));
            }
            let state_hash = self.finalized_head()?;
            if self.query_with_runtime(
                &runtime,
                "AdminUtils",
                "HashedAccountsEnabled",
                &[],
                Some(&state_hash),
            )? != Value::Bool(true)
            {
                return Err(CoreError::Policy(
                    "post-quantum authorization is not active".into(),
                ));
            }
            match requested_nonce {
                Some(nonce) => nonce,
                None => self.account_next_index(&signer.ss58_address())?,
            }
        } else if is_rotating_crypto(signer.crypto_type()) {
            let mldsa = is_pq_crypto(signer.crypto_type());
            if mldsa && !runtime.supports_mldsa_profile(signer.mldsa_descriptor()?[1]) {
                return Err(CoreError::Policy(
                    "runtime does not support post-quantum accounts".into(),
                ));
            }
            let state_hash = self.finalized_head()?;
            let query = |pallet, storage, params: &[Value]| {
                self.query_with_runtime(&runtime, pallet, storage, params, Some(&state_hash))
            };
            let address = [Value::str(signer.ss58_address())];
            if query("AdminUtils", "HashedAccountsEnabled", &[])? != Value::Bool(true) {
                let v1_exception = !mldsa
                    && (matches!(query("PqKeys", "EcFrozen", &[]), Ok(Value::Bool(true)))
                        || match storage_info(&runtime, "PqKeys", "MigratedAccounts") {
                            Ok(info) => self
                                .storage_raw(
                                    &runtime.storage_key(&info, &address)?,
                                    Some(&state_hash),
                                )?
                                .is_some(),
                            Err(_) => false,
                        });
                if !v1_exception {
                    return Err(CoreError::Policy(
                        "hashed account authorization is not active".into(),
                    ));
                }
            }
            let record = query(
                "HashedAccounts",
                if mldsa { "MlDsaAccounts" } else { "Accounts" },
                &address,
            )?;
            if mldsa {
                let descriptor = field(&record, "descriptor")
                    .ok_or_else(|| CoreError::Codec("post-quantum descriptor missing".into()))?;
                let expected = signer.mldsa_descriptor()?;
                if field(descriptor, "version").and_then(as_u128) != Some(u128::from(expected[0]))
                    || field(descriptor, "algorithm").and_then(as_u128)
                        != Some(u128::from(expected[1]))
                    || field(descriptor, "initial_commitment")
                        .and_then(value_bytes)
                        .as_deref()
                        != Some(&expected[2..])
                {
                    return Err(CoreError::Policy(
                        "post-quantum descriptor does not match this wallet".into(),
                    ));
                }
            }
            let generation = field(&record, "generation")
                .and_then(as_u128)
                .and_then(|value| u64::try_from(value).ok())
                .ok_or_else(|| {
                    CoreError::Policy("hashed account must be registered before use".into())
                })?;
            let active = signer.at_generation(generation)?;
            let commitment = field(&record, "commitment")
                .and_then(value_bytes)
                .ok_or_else(|| CoreError::Codec("hashed account commitment missing".into()))?;
            if commitment != active.authorization_current_commitment()? {
                return Err(CoreError::Policy(
                    "hashed account commitment does not match this mnemonic".into(),
                ));
            }
            // Nonce and authority must come from the same state. A pool nonce
            // cannot be combined with an older finalized signing generation.
            let account = query("System", "Account", &address)?;
            let confirmed_nonce = field(&account, "nonce")
                .and_then(as_u128)
                .and_then(|value| u64::try_from(value).ok())
                .ok_or_else(|| CoreError::Codec("System.Account.nonce is missing".into()))?;
            self.ensure_registered_nonce(signer, confirmed_nonce)?;
            if requested_nonce.is_some_and(|nonce| nonce != confirmed_nonce) {
                return Err(CoreError::Policy(
                    "hashed accounts must use the current on-chain nonce; refresh and sign again"
                        .into(),
                ));
            }
            registered = Some(RegisteredSigningAuthority {
                key: active,
                generation,
            });
            confirmed_nonce
        } else {
            match requested_nonce {
                Some(nonce) => nonce,
                None => self.account_next_index(&signer.ss58_address())?,
            }
        };
        // Authority comes from finalized state, but the era is anchored on the
        // best head: a lagging finalized birth block can already be ancient.
        let params = self.transaction_params_with_metadata_hash(nonce, period, metadata_hash)?;
        Ok(SigningContext {
            runtime,
            params,
            registered,
        })
    }

    fn ensure_registered_nonce(
        &self,
        signer: &Keypair,
        confirmed_nonce: u64,
    ) -> Result<(), CoreError> {
        if self.account_next_index(&signer.ss58_address())? != confirmed_nonce {
            return Err(CoreError::Policy(
                "hashed account has a pending transaction; wait for finalization before signing again"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Only the encrypted inner transaction may use offset one: its carrier
    /// consumes the selected generation and nonce before the inner executes.
    fn sign_prepared(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        context: &SigningContext,
        generation_offset: u64,
    ) -> Result<(Vec<u8>, String), CoreError> {
        if generation_offset > 1 {
            return Err(CoreError::Policy("invalid Shield generation offset".into()));
        }
        let params = TxParams {
            era: context.params.era.clone(),
            nonce: context
                .params
                .nonce
                .checked_add(generation_offset)
                .ok_or_else(|| CoreError::Policy("account nonce exhausted".into()))?,
            tip: context.params.tip,
            tip_asset_id: context.params.tip_asset_id,
            genesis_hash: context.params.genesis_hash,
            era_block_hash: context.params.era_block_hash,
            metadata_hash: context.params.metadata_hash,
        };
        if crate::keys::is_fixed_pq_crypto(signer.crypto_type())
            && params.nonce >= u64::from(u32::MAX)
        {
            return Err(CoreError::Policy("account nonce exhausted".into()));
        }
        let runtime = &context.runtime;
        let signature = if let Some(authority) = &context.registered {
            // Also check immediately before each proof. A concurrent pending or
            // newly finalized transaction invalidates the whole prepared pair;
            // never refresh only the carrier to a newer generation.
            self.ensure_registered_nonce(signer, context.params.nonce)?;
            let generation = authority
                .generation
                .checked_add(generation_offset)
                .ok_or_else(|| CoreError::Policy("hashed signing generation exhausted".into()))?;
            let selected = authority.key.at_generation(generation)?;
            let (extra, additional) = runtime.signature_payload_parts(&params)?;
            let mut payload = call_data.to_vec();
            payload.extend_from_slice(&extra);
            payload.extend_from_slice(&additional);
            selected.sign_authorization(&payload)?
        } else if crate::keys::is_fixed_pq_crypto(signer.crypto_type()) {
            // All account/chain/call/nonce fields are authenticated in the full
            // transcript, including Shield's inner nonce offset. The fixed key
            // has no on-chain generation to reload between the two signatures.
            let (extra, additional) = runtime.signature_payload_parts(&params)?;
            let mut payload = call_data.to_vec();
            payload.extend_from_slice(&extra);
            payload.extend_from_slice(&additional);
            signer.sign_authorization(&payload)?
        } else {
            let payload = runtime.signature_payload(call_data, &params)?;
            signer.sign(&payload)?
        };
        let (extrinsic, hash) = runtime.encode_signed_extrinsic(
            call_data,
            signer.public_key_bytes(),
            &signature,
            signer.crypto_type(),
            &params,
        )?;
        Ok((extrinsic, hex_prefixed(&hash)))
    }

    fn transaction_params(&self, nonce: u64, period: Option<u64>) -> Result<TxParams, CoreError> {
        self.transaction_params_with_metadata_hash(nonce, period, MetadataHashMode::Auto)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn transaction_params_at(
        &self,
        nonce: u64,
        period: Option<u64>,
        current: u64,
    ) -> Result<TxParams, CoreError> {
        self.transaction_params_at_with_metadata_hash(
            nonce,
            period,
            current,
            MetadataHashMode::Auto,
        )
    }

    fn transaction_params_with_metadata_hash(
        &self,
        nonce: u64,
        period: Option<u64>,
        metadata_hash: MetadataHashMode,
    ) -> Result<TxParams, CoreError> {
        let current = self.block_number()?;
        self.transaction_params_at_with_metadata_hash(nonce, period, current, metadata_hash)
    }

    fn transaction_params_at_with_metadata_hash(
        &self,
        nonce: u64,
        period: Option<u64>,
        current: u64,
        metadata_hash: MetadataHashMode,
    ) -> Result<TxParams, CoreError> {
        let (era, era_block_hash) = match period {
            Some(period) if period > 0 => {
                let (era, birth) = stored_mortal_era(period, current);
                let hash = parse_h256(&self.block_hash(Some(birth))?)?;
                (era, hash)
            }
            _ => (Value::str("00"), self.genesis_hash),
        };
        let runtime = self.current_runtime()?;
        let (metadata_hash, _) = self.metadata_hash_for_runtime(&runtime, metadata_hash, false)?;
        Ok(TxParams {
            era,
            nonce,
            tip: 0,
            tip_asset_id: None,
            genesis_hash: self.genesis_hash,
            era_block_hash,
            metadata_hash,
        })
    }

    /// Quotes only decode the envelope: never disclose an active signing key
    /// or produce a reusable authorization for an operation the user may cancel.
    fn payment_info(&self, call_data: &[u8], signer: &Keypair) -> Result<JsonValue, CoreError> {
        let nonce = self.account_next_index(&signer.ss58_address())?;
        self.payment_info_at_nonce(call_data, signer, nonce)
    }

    fn payment_info_at_nonce(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        nonce: u64,
    ) -> Result<JsonValue, CoreError> {
        let extrinsic =
            self.payment_extrinsic_at_nonce(call_data, signer, nonce, DEFAULT_ERA_PERIOD)?;
        self.rpc_value("payment_queryInfo", json!([hex_prefixed(&extrinsic)]))
    }

    fn payment_extrinsic_at_nonce(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        nonce: u64,
        period: u64,
    ) -> Result<Vec<u8>, CoreError> {
        let runtime = self.current_runtime()?;
        let params = self.transaction_params(nonce, Some(period))?;
        Self::payment_extrinsic(&runtime, call_data, signer, &params)
    }

    fn payment_extrinsic(
        runtime: &Runtime,
        call_data: &[u8],
        signer: &Keypair,
        params: &TxParams,
    ) -> Result<Vec<u8>, CoreError> {
        let proof_len = if is_hashed_crypto(signer.crypto_type()) {
            subtensor_hashed::Proof::max_encoded_len()
        } else if signer.crypto_type() == crate::keys::CRYPTO_ECDSA {
            65
        } else {
            64
        };
        let proof = if crate::keys::is_falcon_crypto(signer.crypto_type()) {
            let profile = crate::keys::pq_profile(signer.crypto_type())
                .ok_or_else(|| CoreError::Codec("invalid Falcon crypto type".into()))?;
            subtensor_hashed::falcon::SignerAddress {
                account: signer.public_key_bytes(),
                version: subtensor_hashed::falcon::VERSION,
                algorithm: profile,
                generation: 0,
                public_key: vec![
                    0;
                    subtensor_hashed::falcon::public_key_len(profile).ok_or_else(
                        || CoreError::Codec("invalid Falcon profile".into())
                    )?
                ],
                next_commitment: [1; 64],
                signature: vec![
                    0;
                    subtensor_hashed::falcon::signature_len(profile).ok_or_else(
                        || CoreError::Codec("invalid Falcon profile".into())
                    )?
                ],
            }
            .encode()
        } else if is_pq_crypto(signer.crypto_type()) {
            subtensor_hashed::mldsa::SignerAddress {
                account: signer.public_key_bytes(),
                version: subtensor_hashed::mldsa::VERSION,
                algorithm: if signer.crypto_type() == crate::keys::CRYPTO_MLDSA65 {
                    subtensor_hashed::mldsa::ALGORITHM
                } else {
                    subtensor_hashed::mldsa::FIXED_ALGORITHM
                },
                generation: 0,
                public_key: [0; subtensor_hashed::mldsa::PUBLIC_KEY_LEN],
                next_commitment: [1; 64],
                signature: [0; subtensor_hashed::mldsa::SIGNATURE_LEN],
            }
            .encode()
        } else {
            vec![0; proof_len]
        };
        let (extrinsic, _) = runtime.encode_signed_extrinsic(
            call_data,
            signer.public_key_bytes(),
            &proof,
            signer.crypto_type(),
            params,
        )?;
        Ok(extrinsic)
    }

    pub fn estimate_fee(&self, call_data: &[u8], signer: &Keypair) -> Result<u128, CoreError> {
        Self::fee_from_payment_info(self.payment_info(call_data, signer)?)
    }

    /// Quote both envelopes with dummy authorization at the selected consecutive nonces.
    pub(crate) fn estimate_shielded_fee(
        &self,
        call_data: &[u8],
        signer: &Keypair,
    ) -> Result<u128, CoreError> {
        let nonce = self.account_next_index(&signer.ss58_address())?;
        let inner_nonce = nonce
            .checked_add(1)
            .ok_or_else(|| CoreError::Policy("shielded nonce overflow".into()))?;
        let inner =
            self.payment_extrinsic_at_nonce(call_data, signer, inner_nonce, MEV_SHIELD_ERA_PERIOD)?;
        let size = crate::mlkem::shielded_ciphertext_size(inner.len())?;
        let carrier = self.compose_call(
            "MevShield",
            "submit_encrypted",
            &Value::record(vec![("ciphertext".into(), Value::Bytes(vec![0; size]))]),
        )?;
        let outer =
            self.payment_extrinsic_at_nonce(&carrier, signer, nonce, MEV_SHIELD_ERA_PERIOD)?;
        let inner = self.payment_query_fee(&inner)?;
        let outer = self.payment_query_fee(&outer)?;
        inner
            .checked_add(outer)
            .ok_or_else(|| CoreError::Policy("Shield total fee exceeds u128".into()))
    }

    fn shielded_fee_at_context(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        context: &SigningContext,
    ) -> Result<u128, CoreError> {
        let mut inner_params = context.params.clone();
        inner_params.nonce = inner_params
            .nonce
            .checked_add(1)
            .ok_or_else(|| CoreError::Policy("shielded nonce overflow".into()))?;
        let inner = Self::payment_extrinsic(&context.runtime, call_data, signer, &inner_params)?;
        let size = mlkem::shielded_ciphertext_size(inner.len())?;
        let carrier = context.runtime.compose_call(
            "MevShield",
            "submit_encrypted",
            &Value::record(vec![("ciphertext".into(), Value::Bytes(vec![0; size]))]),
        )?;
        let outer = Self::payment_extrinsic(&context.runtime, &carrier, signer, &context.params)?;
        self.payment_query_fee(&inner)?
            .checked_add(self.payment_query_fee(&outer)?)
            .ok_or_else(|| CoreError::Policy("Shield total fee exceeds u128".into()))
    }

    fn payment_query_fee(&self, extrinsic: &[u8]) -> Result<u128, CoreError> {
        Self::fee_from_payment_info(
            self.rpc_value("payment_queryInfo", json!([hex_prefixed(extrinsic)]))?,
        )
    }

    fn fee_from_payment_info(value: JsonValue) -> Result<u128, CoreError> {
        let object = value
            .as_object()
            .ok_or_else(|| CoreError::Rpc("payment_queryInfo returned a non-object".into()))?;
        let fee = object
            .get("partialFee")
            .or_else(|| object.get("partial_fee"))
            .ok_or_else(|| CoreError::Rpc("payment_queryInfo omitted partialFee".into()))?;
        json_u128(fee)
    }

    pub fn estimate_weight(&self, call_data: &[u8], signer: &Keypair) -> Result<Value, CoreError> {
        let value = self.payment_info(call_data, signer)?;
        let weight = value
            .as_object()
            .and_then(|object| object.get("weight"))
            .ok_or_else(|| CoreError::Rpc("payment_queryInfo omitted weight".into()))?;
        json_to_value(weight)
    }

    pub fn submit(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        nonce: Option<u64>,
        period: Option<u64>,
        wait_for_finalization: bool,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_with_wait(
            call_data,
            signer,
            nonce,
            period,
            if wait_for_finalization {
                TxWait::Finalized
            } else {
                TxWait::Included
            },
            DEFAULT_RECEIPT_TIMEOUT,
        )
    }

    pub fn submit_with_wait(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        nonce: Option<u64>,
        period: Option<u64>,
        wait: TxWait,
        timeout: Duration,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_with_cancel(
            call_data,
            signer,
            TxSubmitOptions {
                nonce,
                period,
                wait,
                timeout,
                cancelled: None,
            },
        )
    }

    pub fn submit_with_cancel(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        options: TxSubmitOptions<'_>,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_with_metadata_hash(call_data, signer, options, MetadataHashMode::Auto)
    }

    /// Submit a native keypair transaction with an explicit metadata-hash mode.
    /// `Auto` is the default; opt out only for a runtime without an embedded hash.
    ///
    /// ```no_run
    /// use bittensor_core::{Client, CoreError, keys::Keypair};
    /// use bittensor_core::client::{MetadataHashMode, TxSubmitOptions};
    /// # fn submit_on_development_chain(client: &Client, call: &[u8], key: &Keypair) -> Result<(), CoreError> {
    /// client.submit_with_metadata_hash(
    ///     call,
    ///     key,
    ///     TxSubmitOptions::default(),
    ///     MetadataHashMode::Disabled,
    /// )?;
    /// # Ok(()) }
    /// ```
    pub fn submit_with_metadata_hash(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        options: TxSubmitOptions<'_>,
        metadata_hash: MetadataHashMode,
    ) -> Result<TxOutcome, CoreError> {
        if is_rotating_crypto(signer.crypto_type()) {
            check_cancelled(options.cancelled)?;
            let context =
                self.prepare_signing(signer, options.nonce, options.period, false, metadata_hash)?;
            let (extrinsic, hash) = self.sign_prepared(call_data, signer, &context, 0)?;
            return self.submit_encoded_with_wait_cancelled(
                &extrinsic,
                hash,
                options.wait,
                options.timeout,
                options.cancelled,
            );
        }
        let address = signer.ss58_address();
        let explicit_nonce = options.nonce.is_some();
        let mut last = None;
        for _ in 0..NONCE_RETRY_LIMIT {
            check_cancelled(options.cancelled)?;
            let nonce = match options.nonce {
                Some(nonce) => nonce,
                None => self.reserve_nonce(&address)?,
            };
            let (extrinsic, hash) = match self.sign_extrinsic_with_metadata_hash(
                call_data,
                signer,
                nonce,
                options.period,
                metadata_hash.clone(),
            ) {
                Ok(signed) => signed,
                Err(error) => {
                    if !explicit_nonce {
                        self.release_nonce(&address, nonce)?;
                    }
                    return Err(error);
                }
            };
            let outcome = match self.submit_encoded_with_wait_cancelled(
                &extrinsic,
                hash,
                options.wait,
                options.timeout,
                options.cancelled,
            ) {
                Ok(outcome) => outcome,
                Err(error) if !explicit_nonce && is_cancelled_before_submission_error(&error) => {
                    self.release_nonce(&address, nonce)?;
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            if is_nonce_pool_rejection(&outcome) && !explicit_nonce {
                self.release_nonce(&address, nonce)?;
                last = Some(outcome);
                continue;
            }
            if !explicit_nonce && is_definite_rejection(&outcome) {
                self.release_nonce(&address, nonce)?;
            }
            return Ok(outcome);
        }
        Ok(last.unwrap_or_else(|| {
            TxOutcome::pool_rejection(
                String::new(),
                "transaction rejected after nonce retries".into(),
            )
        }))
    }

    pub fn submit_encoded(
        &self,
        extrinsic: &[u8],
        expected_hash: String,
        wait_for_finalization: bool,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_encoded_with_wait(
            extrinsic,
            expected_hash,
            if wait_for_finalization {
                TxWait::Finalized
            } else {
                TxWait::Included
            },
            DEFAULT_RECEIPT_TIMEOUT,
        )
    }

    pub fn submit_encoded_with_wait(
        &self,
        extrinsic: &[u8],
        expected_hash: String,
        wait: TxWait,
        timeout: Duration,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_encoded_with_wait_cancelled(extrinsic, expected_hash, wait, timeout, None)
    }

    pub fn submit_encoded_with_wait_cancelled(
        &self,
        extrinsic: &[u8],
        expected_hash: String,
        wait: TxWait,
        timeout: Duration,
        cancelled: Option<&AtomicBool>,
    ) -> Result<TxOutcome, CoreError> {
        check_cancelled_before_submission(cancelled)?;
        let start_block = if wait == TxWait::Submitted {
            0
        } else {
            match self.block_number() {
                Ok(number) => number,
                Err(error) => {
                    return Ok(TxOutcome::pool_rejection(
                        expected_hash,
                        format!("pre-submission preparation failed: {error}"),
                    ))
                }
            }
        };
        let observation = self.nonce_observation(extrinsic);
        let xt_hex = hex_prefixed(extrinsic);
        check_cancelled_before_submission(cancelled)?;
        let uncertain = match self.rpc_value("author_submitExtrinsic", json!([xt_hex])) {
            Ok(value)
                if value
                    .as_str()
                    .is_some_and(|hash| hash.eq_ignore_ascii_case(&expected_hash)) =>
            {
                None
            }
            Ok(_) => Some("node returned a different submitted extrinsic hash".to_string()),
            Err(error) if is_definite_submit_error(&error) => {
                return Ok(TxOutcome::pool_rejection(expected_hash, error.to_string()));
            }
            Err(error) => Some(error.to_string()),
        };
        if wait == TxWait::Submitted {
            return Ok(match uncertain {
                Some(message) => TxOutcome::uncertain(expected_hash, format!("submission uncertain: {message}; reconcile by extrinsic hash before retrying")),
                None => TxOutcome {
                    success: true, extrinsic_hash: expected_hash, block_hash: None,
                    block_number: None, extrinsic_index: None, fee_rao: None,
                    events: Vec::new(), error: None, message: "Submitted".into(), data: BTreeMap::new(),
                },
            });
        }
        // Read-only reconciliation: a lost response never authorizes a resend.
        match self.wait_for_inclusion(
            extrinsic,
            expected_hash.clone(),
            start_block,
            wait == TxWait::Finalized,
            timeout,
            cancelled,
        ) {
            Ok(outcome) => {
                self.retire_included_nonce(observation, &outcome);
                Ok(outcome)
            }
            Err(error) => Ok(TxOutcome::uncertain(
                expected_hash,
                format!(
                    "submission uncertain: {error}; reconcile by extrinsic hash before retrying"
                ),
            )),
        }
    }

    /// Full MEV-shield pipeline: sign the inner call at nonce+1, seal it with
    /// the current ML-KEM-768 key, then submit the carrier at nonce. The result
    /// describes the decrypted call and sums both fees; `data` retains the
    /// carrier hash and each reported fee separately.
    pub fn submit_shielded(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        wait_for_finalization: bool,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_shielded_checked(call_data, signer, wait_for_finalization, None)
    }

    pub(crate) fn submit_shielded_checked(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        wait_for_finalization: bool,
        fee_check: Option<&dyn Fn(u128) -> Result<(), CoreError>>,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_shielded_checked_with_metadata_hash(
            call_data,
            signer,
            wait_for_finalization,
            fee_check,
            MetadataHashMode::Auto,
        )
    }

    /// Apply the same metadata-hash mode to both the Shield inner and carrier.
    /// Use `Disabled` for development runtimes without an embedded digest.
    pub fn submit_shielded_with_metadata_hash(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        wait_for_finalization: bool,
        metadata_hash: MetadataHashMode,
    ) -> Result<TxOutcome, CoreError> {
        self.submit_shielded_checked_with_metadata_hash(
            call_data,
            signer,
            wait_for_finalization,
            None,
            metadata_hash,
        )
    }

    fn submit_shielded_checked_with_metadata_hash(
        &self,
        call_data: &[u8],
        signer: &Keypair,
        wait_for_finalization: bool,
        fee_check: Option<&dyn Fn(u128) -> Result<(), CoreError>>,
        metadata_hash: MetadataHashMode,
    ) -> Result<TxOutcome, CoreError> {
        // Validate the endpoint and refresh runtime metadata before reserving
        // nonces so no application RPC precedes endpoint validation.
        let _ = self.current_runtime()?;
        let nonce = if is_rotating_crypto(signer.crypto_type()) {
            None
        } else {
            Some(self.reserve_nonces(&signer.ss58_address(), 2)?)
        };
        let prepared = (|| -> Result<_, CoreError> {
            let context = self.prepare_signing(
                signer,
                nonce,
                Some(MEV_SHIELD_ERA_PERIOD),
                true,
                metadata_hash,
            )?;
            // Detached reservations may move the inner nonce into a wider SCALE
            // encoding and the carrier into the runtime's larger weight tier.
            // Check the exact reserved context before exposing either signature.
            if let Some(check) = fee_check {
                check(self.shielded_fee_at_context(call_data, signer, &context)?)?;
            }
            let (inner, inner_hash) = self.sign_prepared(call_data, signer, &context, 1)?;
            // Fetch NextKey immediately before sealing so preparation and
            // fee-query RPCs cannot straddle a block rotation.
            let next_key =
                self.query_with_runtime(&context.runtime, "MevShield", "NextKey", &[], None)?;
            let public_key = value_bytes(&next_key)
                .ok_or_else(|| CoreError::Rpc("MevShield.NextKey is unavailable".into()))?;
            let envelope = prepare_shielded_envelope(
                context.params.nonce,
                |_, _| Ok((inner.clone(), inner_hash)),
                |bytes| mlkem::seal(&public_key, bytes, true),
            )?;
            debug_assert_eq!(envelope.outer_nonce, context.params.nonce);
            debug_assert_eq!(envelope.period, MEV_SHIELD_ERA_PERIOD);
            let outer = context.runtime.compose_call(
                "MevShield",
                "submit_encrypted",
                &Value::record(vec![(
                    "ciphertext".into(),
                    Value::Bytes(envelope.ciphertext),
                )]),
            )?;
            let (extrinsic, hash) = self.sign_prepared(&outer, signer, &context, 0)?;
            Ok((extrinsic, hash, inner, envelope.inner_hash))
        })();
        let (extrinsic, hash, inner, inner_hash) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if let Some(nonce) = nonce {
                    self.release_nonces(&signer.ss58_address(), nonce, 2)?;
                }
                return Err(error);
            }
        };
        let carrier = self.submit_encoded(&extrinsic, hash, wait_for_finalization)?;
        if is_definite_rejection(&carrier) {
            if let Some(nonce) = nonce {
                self.release_nonces(&signer.ss58_address(), nonce, 2)?;
            }
        }
        self.resolve_shielded_inner(
            &inner,
            inner_hash,
            carrier,
            wait_for_finalization,
            DEFAULT_RECEIPT_TIMEOUT,
        )
    }

    fn resolve_shielded_inner(
        &self,
        inner: &[u8],
        inner_hash: String,
        carrier: TxOutcome,
        wait_for_finalization: bool,
        timeout: Duration,
    ) -> Result<TxOutcome, CoreError> {
        if !carrier.success {
            return Ok(carrier);
        }
        let start_block = carrier
            .block_number
            .ok_or_else(|| CoreError::Rpc("successful Shield carrier omitted its block".into()))?;
        // The carrier only accepts ciphertext. The proposer decrypts and pushes
        // the inner extrinsic into the carrier's own block at authoring time,
        // never into a later block; inspect that block directly instead of
        // polling future blocks for the full receipt timeout when the carrier
        // landed without its inner call.
        let observation = self.nonce_observation(inner);
        let xt_hex = hex_prefixed(inner).to_ascii_lowercase();
        let block_hash = match carrier.block_hash.as_deref() {
            Some(hash) => hash.to_string(),
            None => self.block_hash(Some(start_block))?,
        };
        let mut result = if let Some(index) = self.find_extrinsic(&block_hash, &xt_hex)? {
            if wait_for_finalization {
                let deadline = Instant::now() + timeout;
                let poll = self
                    .block_time()
                    .unwrap_or_else(|_| Duration::from_millis(250))
                    .min(Duration::from_secs(1));
                match self.wait_until_finalized(&block_hash, start_block, deadline, poll, None)? {
                    InclusionFinalization::Finalized => {
                        self.decode_outcome(inner_hash.clone(), block_hash, start_block, index)?
                    }
                    InclusionFinalization::Reorged => self.wait_for_inclusion(
                        inner,
                        inner_hash.clone(),
                        start_block,
                        true,
                        timeout,
                        None,
                    )?,
                }
            } else {
                self.decode_outcome(inner_hash.clone(), block_hash, start_block, index)?
            }
        } else {
            TxOutcome::uncertain(
                inner_hash.clone(),
                format!(
                    "shielded inner extrinsic was not observed in carrier block {start_block} ({block_hash}); reconcile by extrinsic hash before retrying"
                ),
            )
        };
        self.retire_included_nonce(observation, &result);
        result.data.insert("shielded".into(), Value::Bool(true));
        result
            .data
            .insert("inner_extrinsic_hash".into(), Value::str(inner_hash));
        result.data.insert(
            "carrier_extrinsic_hash".into(),
            Value::str(carrier.extrinsic_hash),
        );
        if let Some(fee) = result.fee_rao {
            result.data.insert("inner_fee_rao".into(), Value::Uint(fee));
        }
        if let Some(fee) = carrier.fee_rao {
            result
                .data
                .insert("carrier_fee_rao".into(), Value::Uint(fee));
            result.fee_rao = Some(
                fee.checked_add(result.fee_rao.unwrap_or_default())
                    .ok_or_else(|| CoreError::Codec("Shield total fee exceeds u128".into()))?,
            );
        }
        Ok(result)
    }

    pub fn balance_rao(&self, address: &str) -> Result<u128, CoreError> {
        let account = self.query("System", "Account", &[Value::str(address)], None)?;
        field(&account, "data")
            .and_then(|data| field(data, "free"))
            .and_then(as_u128)
            .ok_or_else(|| CoreError::Codec("System.Account.data.free is missing".into()))
    }

    pub fn existential_deposit_rao(&self) -> Result<u128, CoreError> {
        as_u128(&self.constant("Balances", "ExistentialDeposit")?)
            .ok_or_else(|| CoreError::Codec("ExistentialDeposit is not an integer".into()))
    }

    pub fn subnets(&self, block_hash: Option<&str>) -> Result<Vec<SubnetInfo>, CoreError> {
        let added = self.query_map("SubtensorModule", "NetworksAdded", &[], block_hash)?;
        let tempos = value_map_u16(self.query_map("SubtensorModule", "Tempo", &[], block_hash)?);
        let burns = value_map_u128(self.query_map("SubtensorModule", "Burn", &[], block_hash)?);
        let counts =
            value_map_u16(self.query_map("SubtensorModule", "SubnetworkN", &[], block_hash)?);
        let mut out = Vec::new();
        for (key, value) in added {
            if !matches!(value, Value::Bool(true)) {
                continue;
            }
            let Some(netuid) = as_u128(&key).and_then(|n| u16::try_from(n).ok()) else {
                continue;
            };
            out.push(SubnetInfo {
                netuid,
                tempo: tempos.get(&netuid).copied().unwrap_or(0),
                burn_rao: burns.get(&netuid).copied().unwrap_or(0),
                neuron_count: counts.get(&netuid).copied().unwrap_or(0),
            });
        }
        out.sort_by_key(|subnet| subnet.netuid);
        Ok(out)
    }

    pub fn metagraph(&self, netuid: u16, block_hash: Option<&str>) -> Result<Value, CoreError> {
        self.runtime_call(
            "SubnetInfoRuntimeApi",
            "get_metagraph",
            &[Value::Uint(u128::from(netuid))],
            block_hash,
        )
    }

    /// Typed fast-path for the runtime's lite-neuron collection.
    pub fn neurons(&self, netuid: u16, block_hash: Option<&str>) -> Result<Vec<Value>, CoreError> {
        match self.runtime_call(
            "NeuronInfoRuntimeApi",
            "get_neurons_lite",
            &[Value::Uint(u128::from(netuid))],
            block_hash,
        )? {
            Value::List(neurons) => Ok(neurons),
            other => Err(CoreError::Codec(format!(
                "NeuronInfoRuntimeApi.get_neurons_lite returned {other:?}, expected a list"
            ))),
        }
    }

    pub fn subnet_hyperparameters(
        &self,
        netuid: u16,
        block_hash: Option<&str>,
    ) -> Result<Value, CoreError> {
        let entries = self.runtime_call(
            "SubnetInfoRuntimeApi",
            "get_subnet_hyperparams_v3",
            &[Value::Uint(u128::from(netuid))],
            block_hash,
        )?;
        flatten_subnet_hyperparams_v3(entries)
    }

    /// Typed V3 entries, preserving each runtime value variant and fixed-point bits.
    pub fn subnet_hyperparameters_typed(
        &self,
        netuid: u16,
        block_hash: Option<&str>,
    ) -> Result<Option<Vec<SubnetHyperparameter>>, CoreError> {
        let value = self.runtime_call(
            "SubnetInfoRuntimeApi",
            "get_subnet_hyperparams_v3",
            &[Value::Uint(u128::from(netuid))],
            block_hash,
        )?;
        subnet_hyperparameters_v3(&value)
    }

    pub fn stake_rao(
        &self,
        coldkey: &str,
        hotkey: &str,
        netuid: u16,
        block_hash: Option<&str>,
    ) -> Result<u128, CoreError> {
        let info = self.runtime_call(
            "StakeInfoRuntimeApi",
            "get_stake_info_for_hotkey_coldkey_netuid",
            &[
                Value::str(hotkey),
                Value::str(coldkey),
                Value::Uint(u128::from(netuid)),
            ],
            block_hash,
        )?;
        if matches!(info, Value::Null) {
            return Ok(0);
        }
        field(&info, "stake")
            .and_then(as_u128)
            .ok_or_else(|| CoreError::Codec("stake runtime API omitted stake".into()))
    }

    pub fn quote_stake(
        &self,
        netuid: u16,
        amount_rao: u128,
        block_hash: Option<&str>,
    ) -> Result<SwapQuote, CoreError> {
        let quote = self.runtime_call(
            "SwapRuntimeApi",
            "sim_swap_tao_for_alpha",
            &[Value::Uint(u128::from(netuid)), Value::Uint(amount_rao)],
            block_hash,
        )?;
        Ok(SwapQuote {
            tao_amount: required_u128(&quote, "tao_amount")?,
            alpha_amount: required_u128(&quote, "alpha_amount")?,
            tao_fee: required_u128(&quote, "tao_fee")?,
            alpha_fee: required_u128(&quote, "alpha_fee")?,
            tao_slippage: required_u128(&quote, "tao_slippage")?,
            alpha_slippage: required_u128(&quote, "alpha_slippage")?,
        })
    }

    pub fn tao(value: u128) -> Result<u128, CoreError> {
        value
            .checked_mul(RAO_PER_TAO)
            .ok_or_else(|| CoreError::Codec("TAO amount overflows u128".into()))
    }

    fn storage_raw(
        &self,
        key: &[u8],
        block_hash: Option<&str>,
    ) -> Result<Option<String>, CoreError> {
        let mut params = vec![JsonValue::String(hex_prefixed(key))];
        if let Some(hash) = block_hash {
            params.push(JsonValue::String(hash.to_string()));
        }
        let value = self.rpc_value("state_getStorage", JsonValue::Array(params))?;
        match value {
            JsonValue::Null => Ok(None),
            JsonValue::String(raw) => Ok(Some(raw)),
            _ => Err(CoreError::Rpc(
                "state_getStorage returned neither hex nor null".into(),
            )),
        }
    }

    fn storage_keys_paged(
        &self,
        prefix: &[u8],
        block_hash: Option<&str>,
    ) -> Result<Vec<Vec<u8>>, CoreError> {
        let prefix_hex = hex_prefixed(prefix);
        let mut all = Vec::new();
        let mut start: Option<String> = None;
        loop {
            let mut params = vec![
                JsonValue::String(prefix_hex.clone()),
                JsonValue::from(STORAGE_PAGE_SIZE),
                start
                    .as_ref()
                    .map_or(JsonValue::Null, |key| JsonValue::String(key.clone())),
            ];
            if let Some(hash) = block_hash {
                params.push(JsonValue::String(hash.to_string()));
            }
            let value = self.rpc_value("state_getKeysPaged", JsonValue::Array(params))?;
            let page = value
                .as_array()
                .ok_or_else(|| CoreError::Rpc("state_getKeysPaged returned a non-array".into()))?;
            if page.is_empty() {
                break;
            }
            let mut last = None;
            for item in page {
                let key = json_string(item, "storage key")?.to_string();
                all.push(decode_hex(&key)?);
                last = Some(key);
            }
            if page.len() < usize::try_from(STORAGE_PAGE_SIZE).unwrap_or(usize::MAX) {
                break;
            }
            if last == start {
                return Err(CoreError::Rpc(
                    "state_getKeysPaged repeated its cursor".into(),
                ));
            }
            start = last;
        }
        Ok(all)
    }

    fn storage_batch_raw(
        &self,
        keys: &[Vec<u8>],
        block_hash: Option<&str>,
    ) -> Result<Vec<Option<String>>, CoreError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut seen = HashSet::with_capacity(keys.len());
        let mut key_hex = Vec::with_capacity(keys.len());
        for key in keys {
            let hex = hex_prefixed(key).to_ascii_lowercase();
            if seen.insert(hex.clone()) {
                key_hex.push(hex);
            }
        }
        let chunk_size = usize::try_from(STORAGE_PAGE_SIZE).unwrap_or(1_000);
        let pinned_head = match block_hash {
            Some(_) => None,
            None if key_hex.len() > chunk_size => Some(self.block_hash(None)?),
            None => None,
        };
        let effective_hash = block_hash.or(pinned_head.as_deref());
        let mut by_key: HashMap<String, Option<String>> = HashMap::new();
        for chunk in key_hex.chunks(chunk_size) {
            let mut params = vec![json!(chunk)];
            if let Some(hash) = effective_hash {
                params.push(JsonValue::String(hash.to_string()));
            }
            let value = self.rpc_value("state_queryStorageAt", JsonValue::Array(params))?;
            let sets = value.as_array().ok_or_else(|| {
                CoreError::Rpc("state_queryStorageAt returned a non-array".into())
            })?;
            let changes = sets
                .first()
                .and_then(JsonValue::as_object)
                .and_then(|set| set.get("changes"))
                .and_then(JsonValue::as_array)
                .ok_or_else(|| CoreError::Rpc("state_queryStorageAt omitted changes".into()))?;
            for change in changes {
                let pair = change
                    .as_array()
                    .ok_or_else(|| CoreError::Rpc("storage change is not a pair".into()))?;
                let key = pair
                    .first()
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| CoreError::Rpc("storage change has no key".into()))?;
                let raw = pair
                    .get(1)
                    .and_then(JsonValue::as_str)
                    .map(ToString::to_string);
                by_key.insert(key.to_ascii_lowercase(), raw);
            }
        }
        Ok(keys
            .iter()
            .map(|key| {
                by_key
                    .get(&hex_prefixed(key).to_ascii_lowercase())
                    .and_then(Clone::clone)
            })
            .collect())
    }

    fn wait_for_inclusion(
        &self,
        extrinsic: &[u8],
        hash: String,
        start_block: u64,
        wait_for_finalization: bool,
        timeout: Duration,
        cancelled: Option<&AtomicBool>,
    ) -> Result<TxOutcome, CoreError> {
        let deadline = Instant::now() + timeout;
        let xt_hex = hex_prefixed(extrinsic).to_ascii_lowercase();
        let mut next_block = start_block;
        let poll = self
            .block_time()
            .unwrap_or_else(|_| Duration::from_millis(250))
            .min(Duration::from_secs(1));
        'track_inclusion: while Instant::now() < deadline {
            check_cancelled(cancelled)?;
            let head = self.block_number()?;
            while next_block <= head {
                check_cancelled(cancelled)?;
                let included_at = next_block;
                let block_hash = self.block_hash(Some(included_at))?;
                if let Some(index) = self.find_extrinsic(&block_hash, &xt_hex)? {
                    if wait_for_finalization {
                        match self.wait_until_finalized(
                            &block_hash,
                            included_at,
                            deadline,
                            poll,
                            cancelled,
                        )? {
                            InclusionFinalization::Finalized => {}
                            InclusionFinalization::Reorged => {
                                // The old inclusion block is no longer canonical.
                                // Rescan from its height so a re-inclusion at the
                                // same or a later height can still produce a receipt.
                                next_block = included_at;
                                continue 'track_inclusion;
                            }
                        }
                    }
                    return self.decode_outcome(hash, block_hash, included_at, index);
                }
                next_block = next_block.saturating_add(1);
            }
            sleep_or_cancel(poll, cancelled)?;
        }
        Ok(TxOutcome::uncertain(
            hash,
            format!("extrinsic was not observed within {}s; reconcile by extrinsic hash before retrying", timeout.as_secs()),
        ))
    }

    fn find_extrinsic(&self, block_hash: &str, wanted: &str) -> Result<Option<u32>, CoreError> {
        let block = self.rpc_value("chain_getBlock", json!([block_hash]))?;
        let extrinsics = block
            .as_object()
            .and_then(|object| object.get("block"))
            .and_then(JsonValue::as_object)
            .and_then(|inner| inner.get("extrinsics"))
            .and_then(JsonValue::as_array)
            .ok_or_else(|| CoreError::Rpc("chain_getBlock omitted extrinsics".into()))?;
        for (index, extrinsic) in extrinsics.iter().enumerate() {
            if extrinsic
                .as_str()
                .is_some_and(|raw| raw.eq_ignore_ascii_case(wanted))
            {
                return u32::try_from(index)
                    .map(Some)
                    .map_err(|_| CoreError::Rpc("extrinsic index exceeds u32".into()));
            }
        }
        Ok(None)
    }

    fn wait_until_finalized(
        &self,
        inclusion_hash: &str,
        included_at: u64,
        deadline: Instant,
        poll: Duration,
        cancelled: Option<&AtomicBool>,
    ) -> Result<InclusionFinalization, CoreError> {
        while Instant::now() < deadline {
            check_cancelled(cancelled)?;
            // Fetch finality first, then the canonical hash at the inclusion
            // height. Once finality has reached that height, the best chain must
            // contain the same finalized ancestor at that height.
            let finalized = self.finalized_head()?;
            let finalized_at = self.header(Some(&finalized))?.number;
            let canonical_hash = self.canonical_block_hash(included_at)?;
            if let Some(status) = classify_inclusion_finalization(
                inclusion_hash,
                canonical_hash.as_deref(),
                included_at,
                finalized_at,
            ) {
                return Ok(status);
            }
            sleep_or_cancel(poll, cancelled)?;
        }
        Err(CoreError::Rpc(format!(
            "block {included_at} ({inclusion_hash}) was included but not finalized before the receipt timeout"
        )))
    }

    fn decode_outcome(
        &self,
        extrinsic_hash: String,
        block_hash: String,
        block_number: u64,
        extrinsic_index: u32,
    ) -> Result<TxOutcome, CoreError> {
        // Events were written by the runtime that began executing this block.
        // An upgrade changes post-state metadata, but not those event layouts or
        // dispatch-error indices. Keep the storage read at the inclusion block.
        let execution_hash = if block_number == 0 {
            block_hash.clone()
        } else {
            let header = self.header(Some(&block_hash))?;
            if header.parent_hash.is_empty() {
                return Err(CoreError::Rpc(
                    "receipt inclusion block has no execution parent".into(),
                ));
            }
            header.parent_hash
        };
        let runtime = self.runtime_for_block(Some(&execution_hash))?;
        let records =
            self.query_with_runtime(&runtime, "System", "Events", &[], Some(&block_hash))?;
        let mut events = Vec::new();
        if let Value::List(items) = records {
            for item in items {
                if field(&item, "extrinsic_idx")
                    .and_then(as_u128)
                    .is_some_and(|index| index == u128::from(extrinsic_index))
                {
                    events.push(item);
                }
            }
        }
        let mut success = events
            .iter()
            .any(|event| event_is(event, "System", "ExtrinsicSuccess"));
        let mut error = events
            .iter()
            .find(|event| event_is(event, "System", "ExtrinsicFailed"))
            .and_then(event_attributes)
            .and_then(|attributes| field(attributes, "dispatch_error").or(Some(attributes)))
            .map(|value| dispatch_error(&runtime, value))
            .transpose()?;

        if error.is_none() {
            for event in &events {
                let module = field(event, "module_id")
                    .or_else(|| field(event, "event").and_then(|row| field(row, "module_id")))
                    .and_then(as_str)
                    .unwrap_or("");
                let name = field(event, "event_id")
                    .or_else(|| field(event, "event").and_then(|row| field(row, "event_id")))
                    .and_then(as_str)
                    .unwrap_or("");
                let Some(result_field) =
                    crate::policy::transaction::nested_result_field(module, name)
                else {
                    continue;
                };
                let Some(attributes) = event_attributes(event) else {
                    continue;
                };
                let result = field(attributes, result_field).unwrap_or(attributes);
                let inner = if result_field == "error" {
                    Some(result)
                } else {
                    variant(result, "Err")
                };
                if let Some(inner) = inner {
                    error = Some(dispatch_error(&runtime, inner)?);
                    break;
                }
            }
        }
        if error.is_some() {
            success = false;
        }

        let fee_rao = events
            .iter()
            .find(|event| event_is(event, "TransactionPayment", "TransactionFeePaid"))
            .and_then(event_attributes)
            .and_then(|attributes| field(attributes, "actual_fee"))
            .and_then(as_u128);
        let message = match &error {
            Some(error) => error.to_string(),
            None if success => "extrinsic succeeded".into(),
            None => "extrinsic did not emit System.ExtrinsicSuccess".into(),
        };
        Ok(TxOutcome {
            success,
            extrinsic_hash,
            block_hash: Some(block_hash),
            block_number: Some(block_number),
            extrinsic_index: Some(extrinsic_index),
            fee_rao,
            events,
            error,
            message,
            data: BTreeMap::new(),
        })
    }
}

/// A read-only view pinned to one block hash.
pub struct Snapshot<'a> {
    client: &'a Client,
    pub block_hash: String,
    pub block_number: u64,
}

impl Snapshot<'_> {
    pub fn query(&self, pallet: &str, storage: &str, params: &[Value]) -> Result<Value, CoreError> {
        self.client
            .query(pallet, storage, params, Some(&self.block_hash))
    }

    pub fn query_map(
        &self,
        pallet: &str,
        storage: &str,
        fixed_params: &[Value],
    ) -> Result<Vec<(Value, Value)>, CoreError> {
        self.client
            .query_map(pallet, storage, fixed_params, Some(&self.block_hash))
    }

    pub fn runtime_call(
        &self,
        api: &str,
        method: &str,
        params: &[Value],
    ) -> Result<Value, CoreError> {
        self.client
            .runtime_call(api, method, params, Some(&self.block_hash))
    }

    pub fn balance_rao(&self, address: &str) -> Result<u128, CoreError> {
        let account = self.query("System", "Account", &[Value::str(address)])?;
        field(&account, "data")
            .and_then(|data| field(data, "free"))
            .and_then(as_u128)
            .ok_or_else(|| CoreError::Codec("System.Account.data.free is missing".into()))
    }
}

/// Iterator returned by [`Client::blocks`].
pub struct BlockStream<'a> {
    client: &'a Client,
    finalized: bool,
    last_number: Option<u64>,
    last_finalized_hash: Option<String>,
    poll_interval: Duration,
}

impl BlockStream<'_> {
    /// One poll cycle. Idle polls cost a single RPC call: the best-head path
    /// skips the hash lookup until the number advances, and the finalized path
    /// skips the header fetch while `chain_getFinalizedHead` is unchanged.
    fn poll(&mut self) -> Result<Option<BlockHeader>, CoreError> {
        let header = if self.finalized {
            let hash = self.client.finalized_head()?;
            if self.last_finalized_hash.as_deref() == Some(hash.as_str()) {
                return Ok(None);
            }
            self.last_finalized_hash = Some(hash.clone());
            let header = self.client.header(Some(&hash))?;
            (self.last_number.is_none_or(|last| header.number > last)).then_some(header)
        } else {
            self.client.best_header_past(self.last_number)?
        };
        if let Some(header) = &header {
            self.last_number = Some(header.number);
        }
        Ok(header)
    }
}

impl Iterator for BlockStream<'_> {
    type Item = Result<BlockHeader, CoreError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match self.poll() {
                Ok(Some(header)) => return Some(Ok(header)),
                Ok(None) => thread::sleep(self.poll_interval),
                Err(error) => return Some(Err(error)),
            }
        }
    }
}

struct RpcBootstrap {
    endpoint: String,
    http: HttpClient,
    next_id: AtomicU64,
}

impl RpcBootstrap {
    fn rpc(&self, method: &str, params: JsonValue) -> Result<JsonValue, CoreError> {
        rpc_request(
            &self.http,
            &self.endpoint,
            self.next_id.fetch_add(1, Ordering::Relaxed),
            method,
            params,
        )
    }

    fn runtime_version(&self) -> Result<RuntimeVersion, CoreError> {
        parse_runtime_version(self.rpc("state_getRuntimeVersion", json!([]))?)
    }

    fn metadata(&self) -> Result<Vec<u8>, CoreError> {
        fetch_metadata(|method, params| self.rpc(method, params))
    }

    fn block_hash(&self, block: Option<u64>) -> Result<String, CoreError> {
        let params = block.map_or_else(|| json!([]), |number| json!([number]));
        let value = self.rpc("chain_getBlockHash", params)?;
        Ok(json_string(&value, "chain_getBlockHash result")?.to_string())
    }

    fn ss58_format(&self) -> Result<u16, CoreError> {
        let properties = self.rpc("system_properties", json!([]))?;
        let value = properties
            .as_object()
            .and_then(|object| object.get("ss58Format"))
            .map(json_u64)
            .transpose()?
            .unwrap_or(42);
        u16::try_from(value)
            .map_err(|_| CoreError::Rpc(format!("ss58Format {value} does not fit u16")))
    }
}

#[derive(Debug, Clone)]
struct RuntimeVersion {
    spec_version: u32,
    transaction_version: u32,
    spec_name: String,
}

fn parse_runtime_version(value: JsonValue) -> Result<RuntimeVersion, CoreError> {
    let object = value
        .as_object()
        .ok_or_else(|| CoreError::Rpc("state_getRuntimeVersion returned a non-object".into()))?;
    let spec = object
        .get("specVersion")
        .ok_or_else(|| CoreError::Rpc("runtime version has no specVersion".into()))?;
    let transaction = object
        .get("transactionVersion")
        .ok_or_else(|| CoreError::Rpc("runtime version has no transactionVersion".into()))?;
    Ok(RuntimeVersion {
        spec_version: u32::try_from(json_u64(spec)?)
            .map_err(|_| CoreError::Rpc("specVersion does not fit u32".into()))?,
        transaction_version: u32::try_from(json_u64(transaction)?)
            .map_err(|_| CoreError::Rpc("transactionVersion does not fit u32".into()))?,
        spec_name: object
            .get("specName")
            .and_then(JsonValue::as_str)
            .unwrap_or("node-subtensor")
            .to_owned(),
    })
}

/// Fetch metadata V15 when the runtime exposes the metadata runtime API.
///
/// `state_getMetadata` returns V14 on current Substrate nodes, which omits the
/// runtime-API descriptions required by `Client::runtime_call`. Older nodes may
/// not expose `Metadata_metadata_at_version`, so retain V14 as a compatibility
/// fallback for storage reads and call composition.
fn fetch_metadata<F>(mut rpc: F) -> Result<Vec<u8>, CoreError>
where
    F: FnMut(&str, JsonValue) -> Result<JsonValue, CoreError>,
{
    let requested_version = hex_prefixed(&15u32.to_le_bytes());
    match rpc(
        "state_call",
        json!(["Metadata_metadata_at_version", requested_version]),
    ) {
        Ok(value) => {
            let encoded = decode_hex(json_string(&value, "Metadata_metadata_at_version result")?)?;
            let mut input = encoded.as_slice();
            let metadata = Option::<Vec<u8>>::decode(&mut input).map_err(|error| {
                CoreError::Codec(format!(
                    "cannot decode Metadata_metadata_at_version result: {error}"
                ))
            })?;
            if !input.is_empty() {
                return Err(CoreError::Codec(format!(
                    "{} trailing bytes in Metadata_metadata_at_version result",
                    input.len()
                )));
            }
            if let Some(metadata) = metadata {
                return Ok(metadata);
            }
        }
        Err(CoreError::Rpc(_)) => {}
        Err(error) => return Err(error),
    }

    let value = rpc("state_getMetadata", json!([]))?;
    decode_hex(json_string(&value, "state_getMetadata result")?)
}

struct RpcRequestControl<'a> {
    deadline: Option<Instant>,
    per_request_timeout: Option<Duration>,
    cancelled: Option<&'a AtomicBool>,
}

impl<'a> RpcRequestControl<'a> {
    fn new(
        timeout: Option<Duration>,
        cancelled: Option<&'a AtomicBool>,
    ) -> Result<Self, CoreError> {
        let deadline = timeout
            .filter(|duration| !duration.is_zero())
            .map(|duration| {
                Instant::now()
                    .checked_add(duration)
                    .ok_or_else(|| CoreError::Rpc("RPC timeout is out of range".into()))
            })
            .transpose()?;
        Ok(Self {
            deadline,
            per_request_timeout: timeout.is_none().then_some(DEFAULT_RPC_TIMEOUT),
            cancelled,
        })
    }

    fn check(&self) -> Result<(), CoreError> {
        check_cancelled(self.cancelled)?;
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(CoreError::Rpc("RPC request timed out".into()));
        }
        Ok(())
    }

    fn remaining(&self) -> Result<Option<Duration>, CoreError> {
        self.check()?;
        match self.deadline {
            Some(deadline) => deadline
                .checked_duration_since(Instant::now())
                .filter(|duration| !duration.is_zero())
                .map(Some)
                .ok_or_else(|| CoreError::Rpc("RPC request timed out".into())),
            None => Ok(self.per_request_timeout),
        }
    }
}

fn rpc_request(
    client: &HttpClient,
    endpoint: &str,
    id: u64,
    method: &str,
    params: JsonValue,
) -> Result<JsonValue, CoreError> {
    rpc_request_controlled(
        client,
        endpoint,
        id,
        method,
        params,
        &RpcRequestControl::new(None, None)?,
    )
}

fn rpc_request_controlled(
    client: &HttpClient,
    endpoint: &str,
    id: u64,
    method: &str,
    params: JsonValue,
    control: &RpcRequestControl<'_>,
) -> Result<JsonValue, CoreError> {
    let body = if control.cancelled.is_some() {
        cancellable_rpc_body(endpoint, id, method, params, control)?
    } else {
        blocking_rpc_body(client, endpoint, id, method, params, control)?
    };
    control.check()?;
    if let Some(error) = body.as_object().and_then(|object| object.get("error")) {
        return Err(CoreError::Rpc(format!("{method}: {error}")));
    }
    body.as_object()
        .and_then(|object| object.get("result"))
        .cloned()
        .ok_or_else(|| CoreError::Rpc(format!("{method} response omitted result")))
}

fn blocking_rpc_body(
    client: &HttpClient,
    endpoint: &str,
    id: u64,
    method: &str,
    params: JsonValue,
    control: &RpcRequestControl<'_>,
) -> Result<JsonValue, CoreError> {
    let mut request = client.post(endpoint).json(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }));
    if let Some(timeout) = control.remaining()? {
        request = request.timeout(timeout);
    }
    control.check()?;
    let response = request
        .send()
        .map_err(|error| CoreError::Rpc(format!("{method} request failed: {error}")))?
        .error_for_status()
        .map_err(|error| CoreError::Rpc(format!("{method} HTTP error: {error}")))?;
    response
        .json()
        .map_err(|error| CoreError::Rpc(format!("{method} returned invalid JSON: {error}")))
}

struct CancellableRpcTransport {
    runtime: tokio::runtime::Runtime,
    http: reqwest::Client,
}

fn cancellable_rpc_body(
    endpoint: &str,
    id: u64,
    method: &str,
    params: JsonValue,
    control: &RpcRequestControl<'_>,
) -> Result<JsonValue, CoreError> {
    static TRANSPORT: OnceLock<Result<CancellableRpcTransport, String>> = OnceLock::new();
    let transport = TRANSPORT
        .get_or_init(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("bittensor-rpc")
                .enable_all()
                .build()
                .map_err(|error| format!("cannot build RPC executor: {error}"))?;
            let http = reqwest::Client::builder()
                .build()
                .map_err(|error| format!("cannot build cancellable HTTP client: {error}"))?;
            Ok(CancellableRpcTransport { runtime, http })
        })
        .as_ref()
        .map_err(|error| CoreError::Rpc(error.clone()))?;
    let mut request = transport.http.post(endpoint).json(&json!({
        "jsonrpc": "2.0", "id": id, "method": method, "params": params,
    }));
    if let Some(timeout) = control.remaining()? {
        request = request.timeout(timeout);
    }
    control.check()?;
    let method = method.to_owned();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let task = transport.runtime.spawn(async move {
        let result = async {
            request
                .send()
                .await
                .map_err(|error| CoreError::Rpc(format!("{method} request failed: {error}")))?
                .error_for_status()
                .map_err(|error| CoreError::Rpc(format!("{method} HTTP error: {error}")))?
                .json()
                .await
                .map_err(|error| CoreError::Rpc(format!("{method} returned invalid JSON: {error}")))
        }
        .await;
        let _ = sender.send(result);
    });
    // Do not nest Runtime::block_on inside a caller's executor. The pooled
    // executor owns the I/O task, and aborting its handle drops the entire
    // request/body future even when the caller disabled request timeouts.
    loop {
        if let Err(error) = control.check() {
            task.abort();
            return Err(error);
        }
        match receiver.recv_timeout(Duration::from_millis(5)) {
            Ok(result) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(CoreError::Rpc(
                    "RPC executor stopped before completing the request".into(),
                ));
            }
        }
    }
}

fn http_endpoint(endpoint: &str) -> String {
    if let Some(rest) = endpoint.strip_prefix("ws://") {
        return format!("http://{rest}");
    }
    if let Some(rest) = endpoint.strip_prefix("wss://") {
        return format!("https://{rest}");
    }
    endpoint.to_string()
}

fn normalized_endpoints<I, S>(endpoints: I) -> Result<Vec<String>, CoreError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut out = Vec::new();
    for endpoint in endpoints {
        let endpoint = endpoint.into();
        let endpoint = http_endpoint(endpoint.trim());
        if endpoint.is_empty() {
            continue;
        }
        if !out.iter().any(|candidate| candidate == &endpoint) {
            out.push(endpoint);
        }
    }
    if out.is_empty() {
        return Err(CoreError::Rpc("no endpoints supplied".into()));
    }
    Ok(out)
}

fn is_transport_rpc_error(error: &CoreError) -> bool {
    let CoreError::Rpc(message) = error else {
        return false;
    };
    message.contains(" request failed:")
        || message.contains(" HTTP error:")
        || message.contains(" returned invalid JSON:")
        || message.contains(" response omitted result")
}

fn is_definite_submit_error(error: &CoreError) -> bool {
    let CoreError::Rpc(message) = error else {
        return false;
    };
    if message.starts_with("submission not sent: ") {
        return true;
    }
    let Some(raw) = message.strip_prefix("author_submitExtrinsic: ") else {
        return false;
    };
    let Ok(error) = serde_json::from_str::<JsonValue>(raw) else {
        return false;
    };
    // AlreadyImported (1013), internal errors and transport failures cannot
    // establish rejection. Only explicit validation/admission errors can.
    matches!(
        error.get("code").and_then(JsonValue::as_i64),
        Some(1010 | 1011 | 1012 | 1014 | -32600 | -32601 | -32602)
    )
}

fn is_definite_rejection(outcome: &TxOutcome) -> bool {
    outcome.data.get("submission_rejected") == Some(&Value::Bool(true))
        && outcome.block_hash.is_none()
}

fn is_nonce_pool_rejection(outcome: &TxOutcome) -> bool {
    is_definite_rejection(outcome)
        && !outcome.success
        && outcome.block_hash.is_none()
        && is_nonce_pool_error_message(&outcome.message)
}

fn is_nonce_pool_error_message(message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();
    normalized.contains("stale")
        || normalized.contains("future")
        || normalized.contains("priority is too low")
        || normalized.contains("priority too low")
        || normalized.contains("invalid transaction")
            && normalized.contains("payment")
            && normalized.contains("nonce")
}

fn check_cancelled(cancelled: Option<&AtomicBool>) -> Result<(), CoreError> {
    if cancelled.is_some_and(|cancelled| cancelled.load(Ordering::Relaxed)) {
        Err(CoreError::Rpc("operation cancelled".into()))
    } else {
        Ok(())
    }
}

fn check_cancelled_before_submission(cancelled: Option<&AtomicBool>) -> Result<(), CoreError> {
    if cancelled.is_some_and(|cancelled| cancelled.load(Ordering::Relaxed)) {
        Err(CoreError::Rpc(
            "operation cancelled before submission".into(),
        ))
    } else {
        Ok(())
    }
}

fn is_cancelled_before_submission_error(error: &CoreError) -> bool {
    matches!(error, CoreError::Rpc(message) if message == "operation cancelled before submission")
}

fn sleep_or_cancel(duration: Duration, cancelled: Option<&AtomicBool>) -> Result<(), CoreError> {
    let deadline = Instant::now() + duration;
    loop {
        check_cancelled(cancelled)?;
        let now = Instant::now();
        if now >= deadline {
            return Ok(());
        }
        thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

fn parse_header_fields(value: &JsonValue) -> Result<(u64, String), CoreError> {
    let object = value
        .as_object()
        .ok_or_else(|| CoreError::Rpc("chain_getHeader returned a non-object".into()))?;
    let number = json_u64(
        object
            .get("number")
            .ok_or_else(|| CoreError::Rpc("header has no number".into()))?,
    )?;
    let parent_hash = object
        .get("parentHash")
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_string();
    Ok((number, parent_hash))
}

fn storage_info(runtime: &Runtime, pallet: &str, storage: &str) -> Result<StorageInfo, CoreError> {
    runtime
        .storage_entry(pallet, storage)
        .cloned()
        .ok_or_else(|| CoreError::NotInRuntime(format!("storage {pallet}.{storage}")))
}

fn runtime_api_method<'a>(
    runtime: &'a Runtime,
    api: &str,
    method: &str,
) -> Result<&'a RuntimeApiMethodInfo, CoreError> {
    runtime
        .apis
        .iter()
        .find(|candidate| candidate.name == api)
        .and_then(|candidate| {
            candidate
                .methods
                .iter()
                .find(|candidate| candidate.name == method)
        })
        .ok_or_else(|| CoreError::NotInRuntime(format!("runtime API {api}.{method}")))
}

fn decode_storage(
    runtime: &Runtime,
    info: &StorageInfo,
    raw: Option<&str>,
) -> Result<Value, CoreError> {
    let bytes = match raw {
        Some(raw) => decode_hex(raw)?,
        None if info.modifier == "Optional" => return Ok(Value::Null),
        None => info.default_bytes.clone(),
    };
    runtime.decode_spec(&TypeSpec::Id(info.value_type), &bytes, true)
}

fn dispatch_error(runtime: &Runtime, value: &Value) -> Result<DispatchError, CoreError> {
    if let Some(module) = variant(value, "Module") {
        let index = field(module, "index")
            .and_then(as_u128)
            .or_else(|| tuple_item(module, 0).and_then(as_u128))
            .and_then(|value| u8::try_from(value).ok())
            .ok_or_else(|| CoreError::Codec("module error omitted pallet index".into()))?;
        let error_index = field(module, "error")
            .or_else(|| tuple_item(module, 1))
            .and_then(first_byte)
            .ok_or_else(|| CoreError::Codec("module error omitted error bytes".into()))?;
        let pallet = runtime.pallet_at(index).map(|pallet| pallet.name.clone());
        let (name, docs) = runtime
            .module_error(index, error_index)
            .unwrap_or_else(|_| (format!("Error{error_index}"), Vec::new()));
        return Ok(DispatchError {
            pallet,
            semantic_code: semantic_error_code(&name),
            name,
            docs,
        });
    }
    let name = variant_name(value).unwrap_or_else(|| "DispatchError".into());
    Ok(DispatchError {
        pallet: None,
        semantic_code: semantic_error_code(&name),
        name,
        docs: Vec::new(),
    })
}

fn semantic_error_code(name: &str) -> String {
    let canonical = match name {
        "SubNetworkDoesNotExist"
        | "SubnetDoesNotExist"
        | "SubnetNotExists"
        | "SubNetDoesNotExist" => "subnet_not_exists",
        "NotProxy" => "not_proxy",
        "NoPermission" | "NotAllowed" | "Unproxyable" => "not_allowed",
        "HotKeyNotRegisteredInNetwork" | "HotkeyNotRegisteredInSubNet" | "NotRegistered" => {
            "not_registered"
        }
        "TxRateLimitExceeded" | "SettingWeightsTooFast" => "rate_limited",
        _ => return snake_case(name),
    };
    canonical.into()
}

fn snake_case(name: &str) -> String {
    let mut out = String::new();
    for (index, ch) in name.chars().enumerate() {
        if ch.is_uppercase() {
            if index > 0 {
                out.push('_');
            }
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn event_is(record: &Value, module: &str, name: &str) -> bool {
    field(record, "module_id")
        .or_else(|| field(record, "event").and_then(|event| field(event, "module_id")))
        .and_then(as_str)
        == Some(module)
        && field(record, "event_id")
            .or_else(|| field(record, "event").and_then(|event| field(event, "event_id")))
            .and_then(as_str)
            == Some(name)
}

fn event_attributes(record: &Value) -> Option<&Value> {
    field(record, "attributes")
        .or_else(|| field(record, "event").and_then(|event| field(event, "attributes")))
}

/// Flatten `get_subnet_hyperparams_v3`'s `[{name, value}, ...]` list into a
/// `{name: raw}` map, matching the Python `subnet_hyperparameters` read.
fn flatten_subnet_hyperparams_v3(raw: Value) -> Result<Value, CoreError> {
    if matches!(raw, Value::Null) {
        return Ok(Value::Null);
    }
    let Value::List(entries) = raw else {
        return Err(CoreError::Codec(
            "SubnetInfoRuntimeApi.get_subnet_hyperparams_v3 returned a non-list".into(),
        ));
    };
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = field(&entry, "name")
            .and_then(as_str)
            .ok_or_else(|| {
                CoreError::Codec(
                    "SubnetInfoRuntimeApi.get_subnet_hyperparams_v3 entry omitted name".into(),
                )
            })?
            .to_owned();
        let tagged = field(&entry, "value").ok_or_else(|| {
            CoreError::Codec(
                "SubnetInfoRuntimeApi.get_subnet_hyperparams_v3 entry omitted value".into(),
            )
        })?;
        out.push((Value::Str(name), flatten_hyperparam_value(tagged.clone())));
    }
    Ok(Value::Dict(out))
}

/// Peel one v3 `{TypeTag: payload}` value down to the raw payload.
///
/// `U64F64` keeps the raw `bits` (what `sudo set` writes for
/// `burn_increase_mult`). `I32F32` is only used for
/// `alpha_sigmoid_steepness`, whose setter takes the integer part
/// (`bits / 2^32`), not the raw bits.
fn flatten_hyperparam_value(tagged: Value) -> Value {
    const I32F32_ONE: i128 = 1 << 32;
    let Value::Dict(entries) = &tagged else {
        return tagged;
    };
    let [(tag, payload)] = entries.as_slice() else {
        return tagged;
    };
    let Some(tag) = as_str(tag) else {
        return tagged;
    };
    if let Value::Dict(inner) = payload {
        if let [(Value::Str(key), bits)] = inner.as_slice() {
            if key == "bits" {
                if tag == "I32F32" {
                    let bits = match bits {
                        Value::Int(v) => *v,
                        Value::Uint(v) => match i128::try_from(*v) {
                            Ok(v) => v,
                            Err(_) => return tagged,
                        },
                        _ => return tagged,
                    };
                    return Value::Int(bits.div_euclid(I32F32_ONE));
                }
                return bits.clone();
            }
        }
    }
    payload.clone()
}

pub fn field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    let Value::Dict(entries) = value else {
        return None;
    };
    entries.iter().find_map(|(key, value)| match key {
        Value::Str(key) if key == name => Some(value),
        _ => None,
    })
}

pub fn variant<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    field(value, name)
}

pub fn variant_name(value: &Value) -> Option<String> {
    match value {
        Value::Str(name) => Some(name.clone()),
        Value::Dict(entries) if entries.len() == 1 => entries.first().and_then(|(key, _)| {
            if let Value::Str(name) = key {
                Some(name.clone())
            } else {
                None
            }
        }),
        _ => None,
    }
}

pub fn as_str(value: &Value) -> Option<&str> {
    match value {
        Value::Str(value) => Some(value),
        _ => None,
    }
}

pub fn as_u128(value: &Value) -> Option<u128> {
    match value {
        Value::Int(value) => u128::try_from(*value).ok(),
        Value::Uint(value) => Some(*value),
        _ => None,
    }
}

pub fn as_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        _ => None,
    }
}

fn as_i128(value: &Value) -> Option<i128> {
    match value {
        Value::Int(value) => Some(*value),
        Value::Uint(value) => i128::try_from(*value).ok(),
        _ => None,
    }
}

fn subnet_hyperparameters_v3(
    value: &Value,
) -> Result<Option<Vec<SubnetHyperparameter>>, CoreError> {
    match value {
        Value::Null => Ok(None),
        Value::List(entries) => entries
            .iter()
            .map(subnet_hyperparameter_entry)
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        other => Err(CoreError::Codec(format!(
            "SubnetInfoRuntimeApi.get_subnet_hyperparams_v3 returned {other:?}, expected Option<Vec<HyperparamEntry>>"
        ))),
    }
}

fn subnet_hyperparameter_entry(value: &Value) -> Result<SubnetHyperparameter, CoreError> {
    let name = field(value, "name")
        .and_then(value_bytes)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| CoreError::Codec("hyperparameter entry omitted UTF-8 name".into()))?;
    let value = field(value, "value")
        .ok_or_else(|| CoreError::Codec(format!("hyperparameter {name} omitted value")))
        .and_then(subnet_hyperparameter_value)?;
    Ok(SubnetHyperparameter { name, value })
}

fn subnet_hyperparameter_value(value: &Value) -> Result<SubnetHyperparameterValue, CoreError> {
    let Value::Dict(entries) = value else {
        return Err(CoreError::Codec(format!(
            "hyperparameter value {value:?} is not a V3 enum variant"
        )));
    };
    let [(Value::Str(variant), payload)] = entries.as_slice() else {
        return Err(CoreError::Codec(format!(
            "hyperparameter value {value:?} is not a single V3 enum variant"
        )));
    };
    match variant.as_str() {
        "Bool" => as_bool(payload)
            .map(SubnetHyperparameterValue::Bool)
            .ok_or_else(|| CoreError::Codec("Bool hyperparameter is not a bool".into())),
        "U16" => as_u128(payload)
            .and_then(|value| u16::try_from(value).ok())
            .map(SubnetHyperparameterValue::U16)
            .ok_or_else(|| CoreError::Codec("U16 hyperparameter is outside u16".into())),
        "U32" => as_u128(payload)
            .and_then(|value| u32::try_from(value).ok())
            .map(SubnetHyperparameterValue::U32)
            .ok_or_else(|| CoreError::Codec("U32 hyperparameter is outside u32".into())),
        "U64" => as_u128(payload)
            .and_then(|value| u64::try_from(value).ok())
            .map(SubnetHyperparameterValue::U64)
            .ok_or_else(|| CoreError::Codec("U64 hyperparameter is outside u64".into())),
        "U128" => as_u128(payload)
            .map(SubnetHyperparameterValue::U128)
            .ok_or_else(|| {
                CoreError::Codec("U128 hyperparameter is not an unsigned integer".into())
            }),
        "TaoBalance" => as_u128(payload)
            .map(SubnetHyperparameterValue::TaoBalance)
            .ok_or_else(|| {
                CoreError::Codec("TaoBalance hyperparameter is not an unsigned integer".into())
            }),
        "I32F32" => field(payload, "bits")
            .and_then(as_i128)
            .and_then(|value| i64::try_from(value).ok())
            .map(SubnetHyperparameterValue::I32F32Bits)
            .ok_or_else(|| CoreError::Codec("I32F32 hyperparameter omitted i64 bits".into())),
        "U64F64" => field(payload, "bits")
            .and_then(as_u128)
            .map(SubnetHyperparameterValue::U64F64Bits)
            .ok_or_else(|| CoreError::Codec("U64F64 hyperparameter omitted u128 bits".into())),
        other => Err(CoreError::Codec(format!(
            "unknown hyperparameter V3 value variant {other}"
        ))),
    }
}

pub fn value_bytes(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::Bytes(bytes) => Some(bytes.clone()),
        Value::Str(value) => {
            if value.starts_with("0x") {
                decode_hex(value).ok()
            } else {
                Some(value.as_bytes().to_vec())
            }
        }
        Value::List(items) | Value::Tuple(items) => {
            let direct = items
                .iter()
                .map(as_u128)
                .map(|value| value.and_then(|value| u8::try_from(value).ok()))
                .collect::<Option<Vec<_>>>();
            direct.or_else(|| match items.as_slice() {
                [inner] => value_bytes(inner),
                _ => None,
            })
        }
        Value::Dict(entries) => match entries.as_slice() {
            [(_, inner)] => value_bytes(inner),
            _ => None,
        },
        _ => None,
    }
}

fn tuple_item(value: &Value, index: usize) -> Option<&Value> {
    match value {
        Value::Tuple(items) | Value::List(items) => items.get(index),
        _ => None,
    }
}

fn first_byte(value: &Value) -> Option<u8> {
    value_bytes(value).and_then(|bytes| bytes.first().copied())
}

fn required_u128(value: &Value, name: &str) -> Result<u128, CoreError> {
    field(value, name)
        .and_then(as_u128)
        .ok_or_else(|| CoreError::Codec(format!("runtime result omitted integer field {name}")))
}

fn value_map_u16(rows: Vec<(Value, Value)>) -> BTreeMap<u16, u16> {
    rows.into_iter()
        .filter_map(|(key, value)| {
            let key = as_u128(&key).and_then(|value| u16::try_from(value).ok())?;
            let value = as_u128(&value).and_then(|value| u16::try_from(value).ok())?;
            Some((key, value))
        })
        .collect()
}

fn value_map_u128(rows: Vec<(Value, Value)>) -> BTreeMap<u16, u128> {
    rows.into_iter()
        .filter_map(|(key, value)| {
            let key = as_u128(&key).and_then(|value| u16::try_from(value).ok())?;
            Some((key, as_u128(&value)?))
        })
        .collect()
}

fn json_string<'a>(value: &'a JsonValue, context: &str) -> Result<&'a str, CoreError> {
    match value {
        JsonValue::String(text) => Ok(text),
        _ => Err(CoreError::Rpc(format!("{context} is not a string"))),
    }
}

fn property_value<'a>(properties: &'a JsonValue, keys: &[&str]) -> Option<&'a JsonValue> {
    let object = properties.as_object()?;
    keys.iter().find_map(|key| object.get(*key))
}

fn first_property(value: &JsonValue) -> &JsonValue {
    value
        .as_array()
        .and_then(|items| items.first())
        .unwrap_or(value)
}

fn property_u64(properties: &JsonValue, keys: &[&str], fallback: u64) -> Result<u64, CoreError> {
    let Some(value) = property_value(properties, keys).map(first_property) else {
        return Ok(fallback);
    };
    if value.is_null() {
        return Ok(fallback);
    }
    json_u64(value)
}

fn property_string(properties: &JsonValue, keys: &[&str], fallback: &str) -> String {
    property_value(properties, keys)
        .map(first_property)
        .and_then(JsonValue::as_str)
        .unwrap_or(fallback)
        .to_owned()
}

fn json_number_u64(value: &JsonValue) -> Option<u64> {
    match value {
        JsonValue::Number(number) => number.to_string().parse().ok(),
        _ => None,
    }
}

fn json_number_u128(value: &JsonValue) -> Option<u128> {
    match value {
        JsonValue::Number(number) => number.to_string().parse().ok(),
        _ => None,
    }
}

fn json_number_i128(value: &JsonValue) -> Option<i128> {
    match value {
        JsonValue::Number(number) => number.to_string().parse().ok(),
        _ => None,
    }
}

fn json_u64(value: &JsonValue) -> Result<u64, CoreError> {
    if let Some(value) = json_number_u64(value) {
        return Ok(value);
    }
    let text = value
        .as_str()
        .ok_or_else(|| CoreError::Rpc(format!("expected integer, got {value}")))?;
    if let Some(hex) = text.strip_prefix("0x") {
        return u64::from_str_radix(hex, 16)
            .map_err(|error| CoreError::Rpc(format!("invalid hex integer {text}: {error}")));
    }
    text.parse::<u64>()
        .map_err(|error| CoreError::Rpc(format!("invalid integer {text}: {error}")))
}

fn json_u128(value: &JsonValue) -> Result<u128, CoreError> {
    if let Some(value) = json_number_u128(value) {
        return Ok(value);
    }
    let text = value
        .as_str()
        .ok_or_else(|| CoreError::Rpc(format!("expected integer, got {value}")))?;
    if let Some(hex) = text.strip_prefix("0x") {
        return u128::from_str_radix(hex, 16)
            .map_err(|error| CoreError::Rpc(format!("invalid hex integer {text}: {error}")));
    }
    text.parse::<u128>()
        .map_err(|error| CoreError::Rpc(format!("invalid integer {text}: {error}")))
}

fn json_to_value(value: &JsonValue) -> Result<Value, CoreError> {
    Ok(match value {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(value) => Value::Bool(*value),
        JsonValue::Number(value) => {
            let number = JsonValue::Number(value.clone());
            if let Some(signed) = json_number_i128(&number) {
                Value::Int(i128::from(signed))
            } else if let Some(unsigned) = json_number_u128(&number) {
                Value::Uint(unsigned)
            } else {
                return Err(CoreError::Codec(format!(
                    "non-integral JSON number cannot become SCALE Value: {value}"
                )));
            }
        }
        JsonValue::String(value) => Value::str(value),
        JsonValue::Array(items) => Value::List(
            items
                .iter()
                .map(json_to_value)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        JsonValue::Object(entries) => Value::record(
            entries
                .iter()
                .map(|(key, value)| Ok((key.clone(), json_to_value(value)?)))
                .collect::<Result<Vec<_>, CoreError>>()?,
        ),
    })
}

fn parse_h256(value: &str) -> Result<[u8; 32], CoreError> {
    let bytes = decode_hex(value)?;
    <[u8; 32]>::try_from(bytes.as_slice())
        .map_err(|_| CoreError::Rpc(format!("expected H256, got {} bytes", bytes.len())))
}

fn decode_hex(value: &str) -> Result<Vec<u8>, CoreError> {
    hex::decode(value.trim_start_matches("0x"))
        .map_err(|error| CoreError::Codec(format!("invalid hex {value}: {error}")))
}

fn hex_prefixed(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn nonce_account_key(address: &str) -> Result<String, CoreError> {
    Ok(hex_prefixed(&public_key_from_ss58(address)?))
}

fn reserve_nonce_range(
    reservations: &mut HashMap<String, u64>,
    account: String,
    chain_next: u64,
    count: u64,
) -> Result<u64, CoreError> {
    if count == 0 {
        return Err(CoreError::Policy(
            "nonce reservation count must be positive".into(),
        ));
    }
    let nonce = reservations
        .get(&account)
        .copied()
        .unwrap_or(chain_next)
        .max(chain_next);
    let next = nonce
        .checked_add(count)
        .ok_or_else(|| CoreError::Policy("nonce reservation overflow".into()))?;
    reservations.insert(account, next);
    Ok(nonce)
}

#[derive(Default)]
struct NonceReservations {
    owner: Arc<()>,
    tokens: HashMap<String, Arc<()>>,
    floors: HashMap<String, u64>,
    released: HashMap<String, Vec<(u64, u64)>>,
    external_plans: HashMap<String, BTreeMap<u64, Weak<ExternalPlanLifecycle>>>,
}

impl NonceReservations {
    fn included(&mut self, account: &str, nonce: u64, token: &Arc<()>) {
        if !self
            .tokens
            .get(account)
            .is_some_and(|current| Arc::ptr_eq(current, token))
        {
            return;
        }
        self.invalidate_external_plans(account, 0, nonce.saturating_add(1));
        if self
            .floors
            .get(account)
            .is_some_and(|floor| *floor <= nonce.saturating_add(1))
        {
            self.floors.remove(account);
            self.released.remove(account);
            self.tokens.remove(account);
        } else if let Some(ranges) = self.released.get_mut(account) {
            ranges.retain_mut(|(start, end)| {
                *start = (*start).max(nonce.saturating_add(1));
                *start < *end
            });
        }
    }

    fn reserve_external(
        &mut self,
        account: String,
        chain_next: u64,
    ) -> Result<(u64, Arc<ExternalPlanLifecycle>), CoreError> {
        let nonce = self.reserve(account.clone(), chain_next, 1)?;
        let lifecycle = Arc::new(ExternalPlanLifecycle {
            gate: Mutex::new(()),
            used: AtomicBool::new(false),
            owner: Arc::clone(&self.owner),
            reservation: Some((account.clone(), nonce)),
        });
        let plans = self.external_plans.entry(account).or_default();
        plans.retain(|_, state| state.strong_count() > 0);
        plans.insert(nonce, Arc::downgrade(&lifecycle));
        Ok((nonce, lifecycle))
    }

    fn owns_external_reservation(&self, lifecycle: &Arc<ExternalPlanLifecycle>) -> bool {
        let Some((account, nonce)) = &lifecycle.reservation else {
            return false;
        };
        self.external_plans
            .get(account)
            .and_then(|plans| plans.get(nonce))
            .and_then(Weak::upgrade)
            .is_some_and(|owner| Arc::ptr_eq(&owner, lifecycle))
    }

    fn check_external_plan(&self, plan: &ExternalSigningPlan) -> Result<(), CoreError> {
        if plan.lifecycle.used.load(Ordering::Acquire)
            || (plan.lifecycle.reservation.is_some()
                && !self.owns_external_reservation(&plan.lifecycle))
        {
            return Err(CoreError::Policy(
                "external signing plan is no longer usable".into(),
            ));
        }
        if let Some((account, nonce)) = &plan.lifecycle.reservation {
            if plan.params.nonce != *nonce || nonce_account_key(&plan.signer_address)? != *account {
                return Err(CoreError::Policy(
                    "external signing plan reservation was modified".into(),
                ));
            }
        }
        Ok(())
    }

    fn invalidate_external_plans(&mut self, account: &str, start: u64, end: u64) {
        if let Some(plans) = self.external_plans.get_mut(account) {
            plans.retain(|nonce, state| {
                if *nonce >= start && *nonce < end {
                    if let Some(state) = state.upgrade() {
                        state.used.store(true, Ordering::Release);
                    }
                    false
                } else {
                    state.strong_count() > 0
                }
            });
        }
    }

    fn reserve(&mut self, account: String, chain_next: u64, count: u64) -> Result<u64, CoreError> {
        if count == 0 {
            return Err(CoreError::Policy(
                "nonce reservation count must be positive".into(),
            ));
        }
        let ranges = self.released.entry(account.clone()).or_default();
        ranges.retain_mut(|(start, end)| {
            *start = (*start).max(chain_next);
            *start < *end
        });
        if let Some((start, end)) = ranges.first_mut() {
            if *end - *start < count {
                return Err(CoreError::Policy(
                    "fill the released nonce gap before reserving a larger range".into(),
                ));
            }
            let nonce = *start;
            *start += count;
            if *start == *end {
                ranges.remove(0);
            }
            self.tokens.insert(account, Arc::new(()));
            return Ok(nonce);
        }
        let nonce = reserve_nonce_range(&mut self.floors, account.clone(), chain_next, count)?;
        self.tokens.insert(account, Arc::new(()));
        Ok(nonce)
    }

    fn release(&mut self, account: String, nonce: u64, count: u64) {
        let Some(end) = nonce.checked_add(count) else {
            return;
        };
        let Some(&floor) = self.floors.get(&account) else {
            return;
        };
        if count == 0 || end > floor {
            return;
        }
        self.invalidate_external_plans(&account, nonce, end);
        let Some(floor) = self.floors.get_mut(&account) else {
            return;
        };
        let ranges = self.released.entry(account).or_default();
        ranges.push((nonce, end));
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for &(start, end) in ranges.iter() {
            if let Some(last) = merged.last_mut().filter(|last| last.1 >= start) {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        while merged.last().is_some_and(|range| range.1 == *floor) {
            if let Some((start, _)) = merged.pop() {
                *floor = start;
            }
        }
        *ranges = merged;
    }
}

#[cfg(test)]
mod nonce_reservation_tests {
    use super::{nonce_account_key, reserve_nonce_range, CoreError, HashMap, NonceReservations};
    use crate::keys::ss58_from_public;

    #[test]
    fn shield_pairs_preserve_detached_and_pending_reservations() -> Result<(), CoreError> {
        let account = nonce_account_key(&ss58_from_public([7; 32], 42))?;
        let mut reservations = HashMap::new();
        assert_eq!(
            reserve_nonce_range(&mut reservations, account.clone(), 10, 1)?,
            10
        );
        assert_eq!(
            reserve_nonce_range(&mut reservations, account.clone(), 10, 2)?,
            11
        );
        assert_eq!(
            reserve_nonce_range(&mut reservations, account.clone(), 10, 1)?,
            13
        );
        assert_eq!(reserve_nonce_range(&mut reservations, account, 20, 2)?, 20);
        Ok(())
    }

    #[test]
    fn rejected_ranges_leave_reservations_intact() {
        let mut reservations = HashMap::new();
        reservations.insert("account".into(), 9);
        for (chain_next, count) in [(0, 0), (u64::MAX, 1), (u64::MAX - 1, 2)] {
            assert!(
                reserve_nonce_range(&mut reservations, "account".into(), chain_next, count)
                    .is_err()
            );
            assert_eq!(reservations.get("account"), Some(&9));
        }
    }

    #[test]
    fn network_formats_share_account_reservations() -> Result<(), CoreError> {
        let a = nonce_account_key(&ss58_from_public([7; 32], 42))?;
        let b = nonce_account_key(&ss58_from_public([7; 32], 0))?;
        assert_eq!(a, b);
        let mut reservations = HashMap::new();
        assert_eq!(reserve_nonce_range(&mut reservations, a, 0, 2)?, 0);
        assert_eq!(reserve_nonce_range(&mut reservations, b, 0, 1)?, 2);
        Ok(())
    }

    #[test]
    fn cancelled_submit_cannot_release_an_earlier_shield_pair() -> Result<(), CoreError> {
        let mut reservations = NonceReservations::default();
        let account = "account".to_owned();
        assert_eq!(reservations.reserve(account.clone(), 10, 2)?, 10);
        assert_eq!(reservations.reserve(account.clone(), 10, 1)?, 12);
        reservations.release(account.clone(), 12, 1);
        assert_eq!(reservations.reserve(account.clone(), 10, 1)?, 12);
        assert_eq!(reservations.reserve(account.clone(), 10, 1)?, 13);
        reservations.release(account.clone(), 12, 1);
        assert_eq!(reservations.reserve(account.clone(), 10, 1)?, 12);
        assert_eq!(reservations.reserve(account, 10, 1)?, 14);
        Ok(())
    }
}

/// Parent-state runtime APIs check signatures before the next block initializes.
/// System::BlockHash stores the best head's hash only in that next initialization,
/// so using the head itself as an era birth makes shield detection fail even when
/// the carrier can later be included. Anchor to an already stored parent instead.
fn stored_mortal_era(period: u64, best: u64) -> (Value, u64) {
    let current = best.saturating_sub(1);
    (
        Value::record(vec![
            ("period".into(), Value::Uint(u128::from(period))),
            ("current".into(), Value::Uint(u128::from(current))),
        ]),
        era_birth(period, current),
    )
}

struct ShieldedEnvelope {
    outer_nonce: u64,
    period: u64,
    ciphertext: Vec<u8>,
    inner_hash: String,
}

fn prepare_shielded_envelope(
    nonce: u64,
    sign_inner: impl FnOnce(u64, u64) -> Result<(Vec<u8>, String), CoreError>,
    seal: impl FnOnce(&[u8]) -> Result<Vec<u8>, CoreError>,
) -> Result<ShieldedEnvelope, CoreError> {
    let inner_nonce = nonce
        .checked_add(1)
        .ok_or_else(|| CoreError::Policy("shielded nonce overflow".into()))?;
    let (inner, inner_hash) = sign_inner(inner_nonce, MEV_SHIELD_ERA_PERIOD)?;
    let ciphertext = seal(&inner)?;
    crate::mlkem::validate_shielded_ciphertext_size(ciphertext.len())?;
    Ok(ShieldedEnvelope {
        outer_nonce: nonce,
        period: MEV_SHIELD_ERA_PERIOD,
        ciphertext,
        inner_hash,
    })
}

#[cfg(test)]
mod shielded_envelope_tests {
    use super::{field, prepare_shielded_envelope, stored_mortal_era, CoreError, Value};

    #[test]
    fn mortal_era_birth_is_available_in_parent_state_before_block_initialization() {
        for period in [4, 8, 64, 128, 65536] {
            for best in [1, 4, 8, 9, 128, 65536, 65537] {
                let (era, birth) = stored_mortal_era(period, best);
                assert_eq!(
                    field(&era, "current"),
                    Some(&Value::Uint(u128::from(best - 1)))
                );
                assert!(
                    birth < best,
                    "the parent state's block-hash map excludes the current head"
                );
                assert!(
                    best - birth < period,
                    "the mortal transaction must remain live"
                );
            }
        }
        let (genesis, birth) = stored_mortal_era(8, 0);
        assert_eq!(field(&genesis, "current"), Some(&Value::Uint(0)));
        assert_eq!(birth, 0);
    }

    #[test]
    fn inner_and_carrier_have_runtime_accepted_eras_and_consecutive_nonces() -> Result<(), CoreError>
    {
        let envelope = prepare_shielded_envelope(
            41,
            |nonce, period| {
                assert_eq!(nonce, 42);
                assert_eq!(period, 8);
                Ok((vec![1, 2, 3], "0xinner".into()))
            },
            |bytes| {
                assert_eq!(bytes, &[1, 2, 3]);
                Ok(vec![9; 8192])
            },
        )?;
        assert_eq!(envelope.outer_nonce, 41);
        assert_eq!(envelope.period, 8);
        assert_eq!(envelope.inner_hash, "0xinner");
        assert_eq!(envelope.ciphertext.len(), 8192);
        Ok(())
    }

    #[test]
    fn overflowing_nonce_cannot_reach_the_signer() {
        let result = prepare_shielded_envelope(
            u64::MAX,
            |_, _| panic!("must not sign overflowing nonce"),
            |_| panic!("must not seal"),
        );
        assert!(result.is_err());
    }

    #[test]
    fn ciphertext_beyond_runtime_bound_cannot_be_submitted() {
        let result = prepare_shielded_envelope(
            0,
            |_, _| Ok((vec![1], "0xinner".into())),
            |_| Ok(vec![0; 32769]),
        );
        assert!(result.is_err());
    }

    // PROTECTED_REGRESSION: supported large Shield calls must not be blocked by the small-carrier weight tier; changes require explicit human approval.
    #[test]
    fn large_carriers_through_runtime_bound_are_submittable() -> Result<(), CoreError> {
        for size in [8193, 9460, 32768] {
            let envelope = prepare_shielded_envelope(
                63,
                |nonce, period| {
                    assert_eq!(nonce, 64);
                    assert_eq!(period, 8);
                    Ok((vec![1], "0xinner".into()))
                },
                |_| Ok(vec![0; size]),
            )?;
            assert_eq!(envelope.ciphertext.len(), size);
            assert_eq!(envelope.outer_nonce, 63);
            assert_eq!(envelope.inner_hash, "0xinner");
        }
        Ok(())
    }
}

#[cfg(test)]
mod reorg_finalization_tests {
    use super::{
        classify_inclusion_finalization, subnet_hyperparameters_v3, InclusionFinalization,
        SubnetHyperparameter, SubnetHyperparameterValue, Value,
    };

    #[test]
    fn canonical_inclusion_remains_pending_below_finalized_height() {
        assert_eq!(
            classify_inclusion_finalization("0xabc", Some("0xABC"), 10, 9),
            None
        );
    }

    #[test]
    fn canonical_inclusion_finalizes_at_or_above_its_height() {
        assert_eq!(
            classify_inclusion_finalization("0xabc", Some("0xABC"), 10, 10),
            Some(InclusionFinalization::Finalized)
        );
        assert_eq!(
            classify_inclusion_finalization("0xabc", Some("0xabc"), 10, 12),
            Some(InclusionFinalization::Finalized)
        );
    }

    #[test]
    fn replaced_or_missing_inclusion_hash_is_a_reorg() {
        assert_eq!(
            classify_inclusion_finalization("0xabc", Some("0xdef"), 10, 12),
            Some(InclusionFinalization::Reorged)
        );
        assert_eq!(
            classify_inclusion_finalization("0xabc", None, 10, 9),
            Some(InclusionFinalization::Reorged)
        );
    }

    #[test]
    fn subnet_hyperparameters_v3_are_typed_entries() {
        let raw = Value::List(vec![
            Value::record(vec![
                ("name".into(), Value::str("tempo")),
                (
                    "value".into(),
                    Value::record(vec![("U16".into(), Value::Int(12))]),
                ),
            ]),
            Value::record(vec![
                ("name".into(), Value::str("burn_increase_mult")),
                (
                    "value".into(),
                    Value::record(vec![(
                        "U64F64".into(),
                        Value::record(vec![("bits".into(), Value::Uint(1_u128 << 64))]),
                    )]),
                ),
            ]),
        ]);

        let typed = match subnet_hyperparameters_v3(&raw) {
            Ok(value) => value,
            Err(error) => panic!("valid V3 value failed to decode: {error}"),
        };
        assert_eq!(
            typed,
            Some(vec![
                SubnetHyperparameter {
                    name: "tempo".into(),
                    value: SubnetHyperparameterValue::U16(12),
                },
                SubnetHyperparameter {
                    name: "burn_increase_mult".into(),
                    value: SubnetHyperparameterValue::U64F64Bits(1_u128 << 64),
                },
            ])
        );

        let empty = match subnet_hyperparameters_v3(&Value::Null) {
            Ok(value) => value,
            Err(error) => panic!("null V3 value failed to decode: {error}"),
        };
        assert_eq!(empty, None);
    }
}

#[cfg(test)]
mod fee_quote_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn runtime() -> Runtime {
        crate::codec::extrinsic::hashed_tests::runtime_falcon()
    }

    #[test]
    fn fee_and_weight_rpc_use_sized_dummy_proofs_for_every_wallet_mode() {
        for crypto in [
            0,
            1,
            4,
            6,
            crate::keys::CRYPTO_MLDSA65,
            crate::keys::CRYPTO_MLDSA65_FIXED,
            crate::keys::CRYPTO_FALCON512,
            crate::keys::CRYPTO_FALCON512_HASHED,
            crate::keys::CRYPTO_FALCON1024,
            crate::keys::CRYPTO_FALCON1024_HASHED,
        ] {
            let runtime = runtime();
            let full = Keypair::from_seed(&[17; 32], crypto).unwrap();
            // Public-only keys cannot sign or derive a generation's public key.
            let public = Keypair::new(Some(&full.ss58_address()), None, crypto, 42).unwrap();
            let call = runtime
                .compose_call(
                    "System",
                    "remark",
                    &Value::record(vec![("remark".into(), Value::Bytes(vec![7; 300]))]),
                )
                .unwrap();
            let params = TxParams {
                era: Value::record(vec![
                    ("period".into(), Value::Uint(64)),
                    ("current".into(), Value::Uint(10)),
                ]),
                nonce: 64,
                tip: 0,
                tip_asset_id: None,
                genesis_hash: [8; 32],
                era_block_hash: [8; 32],
                metadata_hash: None,
            };
            let proof = if is_hashed_crypto(crypto) || is_pq_crypto(crypto) {
                full.sign_authorization(b"length control").unwrap()
            } else {
                full.sign(b"length control").unwrap()
            };
            let (control, _) = runtime
                .encode_signed_extrinsic(&call, full.public_key_bytes(), &proof, crypto, &params)
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let version = json!({"specVersion": runtime.spec_version, "transactionVersion": runtime.transaction_version, "specName": "test"});
            let server = thread::spawn(move || {
                let mut quotes = Vec::new();
                while quotes.len() < 2 {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut reader = BufReader::new(&mut stream);
                    let mut length = 0;
                    let mut headers = String::new();
                    loop {
                        let mut line = String::new();
                        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                        headers.push_str(&line);
                        if line == "\r\n" {
                            break;
                        }
                        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                            length = value.trim().parse::<usize>().unwrap();
                        }
                    }
                    match headers.lines().next().unwrap() {
                        "HEAD / HTTP/1.1" => {
                            // Readiness probes are not JSON-RPC requests or fee quotes.
                            assert_eq!(length, 0, "HEAD probe must not carry a body");
                            write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            )
                            .unwrap();
                            continue;
                        }
                        "POST / HTTP/1.1" => {}
                        other => panic!("unexpected mock HTTP request: {other}"),
                    }
                    assert!(length > 0, "mock request has no body length: {headers:?}");
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let request: JsonValue = serde_json::from_slice(&body).unwrap();
                    let result = match request["method"].as_str().unwrap() {
                        "state_getRuntimeVersion" => version.clone(),
                        "system_properties" => json!({}),
                        "system_accountNextIndex" => json!(64),
                        "chain_getHeader" => {
                            json!({"number":"0xa", "parentHash":hex_prefixed(&[8;32])})
                        }
                        "chain_getBlockHash" => json!(hex_prefixed(&[8; 32])),
                        "payment_queryInfo" => {
                            quotes
                                .push(decode_hex(request["params"][0].as_str().unwrap()).unwrap());
                            json!({"partialFee":"1234", "weight":{"ref_time":456, "proof_size":78}})
                        }
                        other => {
                            panic!("quote must not read authorization state or submit: {other}")
                        }
                    };
                    let response =
                        json!({"jsonrpc":"2.0", "id":request["id"], "result":result}).to_string();
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
                }
                quotes
            });
            let client = Client {
                endpoints: vec![endpoint],
                active_endpoint: RwLock::new(0),
                validated_endpoints: Mutex::new(HashMap::from([(0, Instant::now())])),
                nonce_reservations: Mutex::new(NonceReservations::default()),
                http: HttpClient::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(5))
                    .build()
                    .unwrap(),
                next_id: AtomicU64::new(1),
                runtime: RwLock::new(Arc::new(runtime)),
                genesis_hash: [8; 32],
                ss58_format: 42,
            };
            let probe = || {
                let response = client.http.head(client.endpoint()).send().unwrap();
                assert_eq!(response.status().as_u16(), 200);
                assert!(response.bytes().unwrap().is_empty());
            };
            // Reproduce a bodyless probe before each real quote. Both quotes must
            // still reach the server and satisfy the payload assertions below.
            probe();
            assert_eq!(client.estimate_fee(&call, &public).unwrap(), 1234);
            probe();
            assert_eq!(
                client.estimate_weight(&call, &public).unwrap(),
                json_to_value(&json!({"ref_time":456,"proof_size":78})).unwrap()
            );
            let quotes = server.join().unwrap();
            assert_eq!(quotes[0], quotes[1]);
            assert_eq!(quotes[0].len(), control.len());
            let mut body = quotes[0].as_slice();
            let _ = codec::Compact::<u32>::decode(&mut body).unwrap();
            let mut control_body = control.as_slice();
            let _ = codec::Compact::<u32>::decode(&mut control_body).unwrap();
            if crate::keys::is_falcon_crypto(crypto) {
                assert_eq!(&body[..2], &[0x84, 2]);
                let mut raw = &body[2..];
                let profile = full.mldsa_profile().unwrap();
                assert_eq!(
                    codec::Compact::<u32>::decode(&mut raw).unwrap().0 as usize,
                    subtensor_hashed::falcon::proof_len(profile).unwrap()
                );
                let address = subtensor_hashed::falcon::SignerAddress::decode(&mut raw).unwrap();
                assert_eq!(address.account, full.public_key_bytes());
                assert!(address.public_key.iter().all(|byte| *byte == 0));
                assert!(address.signature.iter().all(|byte| *byte == 0));
                assert_eq!(&raw[..65], &[vec![0], vec![0x4d; 64]].concat());
                let active = full.pq_public_key().unwrap();
                assert!(!quotes[0].windows(active.len()).any(|w| w == active));
            } else if is_pq_crypto(crypto) {
                assert_eq!(&body[..2], &[0x84, 2]);
                let mut raw = &body[2..];
                assert_eq!(codec::Compact::<u32>::decode(&mut raw).unwrap().0, 5367);
                let address = subtensor_hashed::mldsa::SignerAddress::decode(&mut raw).unwrap();
                assert_eq!(address.account, full.public_key_bytes());
                assert_eq!(address.public_key, [0; 1952]);
                assert_eq!(address.signature, [0; 3309]);
                assert_eq!(&raw[..65], &[vec![0], vec![0x4d; 64]].concat());
                let active = full.mldsa_public_key().unwrap();
                assert!(!quotes[0].windows(active.len()).any(|w| w == active));
            } else if is_hashed_crypto(crypto) {
                assert_eq!(&body[..2], &[0x84, 2]);
                let mut raw = &body[2..];
                assert_eq!(codec::Compact::<u32>::decode(&mut raw).unwrap().0, 106);
                let address = subtensor_hashed::SignerAddress::decode(&mut raw).unwrap();
                assert_eq!(address.account, full.public_key_bytes());
                assert_eq!(address.public_key, [0; 32]);
                assert_eq!(address.next_commitment, [0; 32]);
                assert_eq!(&raw[1..65], &[0; 64]);
                let active = full.hashed_public_key().unwrap();
                assert!(!quotes[0].windows(active.len()).any(|w| w == active));
            } else {
                assert_eq!(&body[35..99], &[0; 64]);
                assert_eq!(&body[..35], &control_body[..35]);
            }
            assert!(client
                .runtime()
                .unwrap()
                .decode_extrinsic(&quotes[0], true)
                .is_ok());
        }
    }
}

#[cfg(test)]
mod registered_signing_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use chacha20poly1305::{aead::Aead, KeyInit, XChaCha20Poly1305, XNonce};
    use ml_kem::{kem::Decapsulate, EncodedSizeUser, KemCore, MlKem768};
    use scale_info::{Field, Path, PortableType, Type, TypeDef, TypeDefArray, TypeDefComposite};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    const GENERATION: u64 = 12;
    const NONCE: u64 = 63;
    const PINNED_HASH: [u8; 32] = [8; 32];
    const ADVANCED_HASH: [u8; 32] = [9; 32];

    fn add_type(runtime: &mut Runtime, type_def: TypeDef<scale_info::form::PortableForm>) -> u32 {
        let id = runtime.types.types.len() as u32;
        runtime.types.types.push(PortableType {
            id,
            ty: Type {
                path: Path::default(),
                type_params: vec![],
                type_def,
                docs: vec![],
            },
        });
        id
    }

    fn record_type(runtime: &mut Runtime, fields: &[(&str, u32)]) -> u32 {
        add_type(
            runtime,
            TypeDef::Composite(TypeDefComposite {
                fields: fields
                    .iter()
                    .map(|(name, ty)| Field {
                        name: Some((*name).into()),
                        ty: (*ty).into(),
                        type_name: None,
                        docs: vec![],
                    })
                    .collect(),
            }),
        )
    }

    /// Add the account records to the legacy codec fixture. Calls, extensions,
    /// signing envelopes, and System.Account keys retain the real metadata.
    fn runtime(crypto: u8) -> Runtime {
        let mut runtime = crate::codec::extrinsic::hashed_tests::runtime_falcon();
        let u8_ty = add_type(
            &mut runtime,
            TypeDef::Primitive(scale_info::TypeDefPrimitive::U8),
        );
        let u64_ty = add_type(
            &mut runtime,
            TypeDef::Primitive(scale_info::TypeDefPrimitive::U64),
        );
        let bool_ty = add_type(
            &mut runtime,
            TypeDef::Primitive(scale_info::TypeDefPrimitive::Bool),
        );
        let commitment_len = if is_pq_crypto(crypto) { 64 } else { 32 };
        let commitment_ty = add_type(
            &mut runtime,
            TypeDef::Array(TypeDefArray {
                len: commitment_len,
                type_param: u8_ty.into(),
            }),
        );
        let descriptor_ty = record_type(
            &mut runtime,
            &[
                ("version", u8_ty),
                ("algorithm", u8_ty),
                ("initial_commitment", commitment_ty),
            ],
        );
        let authority_ty = record_type(
            &mut runtime,
            &[
                ("descriptor", descriptor_ty),
                ("generation", u64_ty),
                ("commitment", commitment_ty),
            ],
        );
        let account_ty = record_type(&mut runtime, &[("nonce", u64_ty)]);
        let system = runtime
            .pallets
            .iter_mut()
            .find(|p| p.name == "System")
            .unwrap();
        let account = system
            .storage
            .iter_mut()
            .find(|s| s.name == "Account")
            .unwrap();
        account.value_type = account_ty;
        let mut authority = account.clone();
        authority.prefix = "HashedAccounts".into();
        authority.name = if is_pq_crypto(crypto) {
            "MlDsaAccounts"
        } else {
            "Accounts"
        }
        .into();
        authority.value_type = authority_ty;
        runtime
            .pallets
            .iter_mut()
            .find(|p| p.name == "HashedAccounts")
            .unwrap()
            .storage = vec![authority];
        runtime
            .pallets
            .iter_mut()
            .find(|p| p.name == "AdminUtils")
            .unwrap()
            .storage
            .push(StorageInfo {
                name: "HashedAccountsEnabled".into(),
                prefix: "AdminUtils".into(),
                modifier: "Default".into(),
                hashers: vec![],
                key_types: vec![],
                value_type: bool_ty,
                default_bytes: vec![0],
            });
        runtime
    }

    #[derive(Default)]
    struct NodeState {
        nonce_override: Option<u64>,
        advanced: bool,
        pending: bool,
        advance_after_inner: bool,
        consume_nonce_on_advance: bool,
        nonce_reads: usize,
        finalized_reads: usize,
        authority_reads: Vec<String>,
        account_reads: Vec<String>,
        submitted: Vec<Vec<u8>>,
        included: Vec<Vec<u8>>,
        events: Vec<u8>,
        event_reads: Vec<String>,
        runtime_reads: Vec<Option<String>>,
        block_reads: usize,
        finality_lag: u64,
    }

    struct MockNode {
        client: Client,
        state: Arc<Mutex<NodeState>>,
        stop: Arc<AtomicBool>,
        server: Option<thread::JoinHandle<()>>,
        decrypt_key: <MlKem768 as KemCore>::DecapsulationKey,
    }

    impl Drop for MockNode {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(server) = self.server.take() {
                server.join().unwrap();
            }
        }
    }

    impl MockNode {
        fn new(signer: &Keypair) -> Self {
            let crypto = signer.crypto_type();
            let runtime = runtime(crypto);
            let address = [Value::str(signer.ss58_address())];
            let storage_key = |pallet, storage, params: &[Value]| {
                hex_prefixed(
                    &runtime
                        .storage_key(&storage_info(&runtime, pallet, storage).unwrap(), params)
                        .unwrap(),
                )
            };
            let enabled_key = storage_key("AdminUtils", "HashedAccountsEnabled", &[]);
            let authority_key = storage_key(
                "HashedAccounts",
                if is_pq_crypto(crypto) {
                    "MlDsaAccounts"
                } else {
                    "Accounts"
                },
                &address,
            );
            let account_key = storage_key("System", "Account", &address);
            let next_key = storage_key("MevShield", "NextKey", &[]);
            let events_key = storage_key("System", "Events", &[]);
            let descriptor = if is_pq_crypto(crypto) {
                signer.mldsa_descriptor().unwrap()
            } else {
                signer.hashed_descriptor().unwrap()
            };
            let authority = |generation: u64| {
                let mut encoded = descriptor.clone();
                encoded.extend(generation.encode());
                encoded.extend(
                    signer
                        .at_generation(generation)
                        .unwrap()
                        .authorization_current_commitment()
                        .unwrap(),
                );
                encoded
            };
            let (old_authority, new_authority) = if crate::keys::is_fixed_pq_crypto(crypto) {
                // A fixed signer must never read this deliberately absent record.
                (Vec::new(), Vec::new())
            } else {
                (authority(GENERATION), authority(GENERATION + 1))
            };
            let (decrypt_key, encrypt_key) = MlKem768::generate(&mut rand_core::OsRng);
            let key_info = storage_info(&runtime, "MevShield", "NextKey").unwrap();
            let mut encoded_key = Vec::new();
            runtime
                .encode_id(
                    key_info.value_type,
                    &Value::Bytes(encrypt_key.as_bytes().to_vec()),
                    &mut encoded_key,
                )
                .unwrap();
            let state = Arc::new(Mutex::new(NodeState::default()));
            let server_state = Arc::clone(&state);
            let stop = Arc::new(AtomicBool::new(false));
            let server_stop = Arc::clone(&stop);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let version = json!({"specVersion": runtime.spec_version, "transactionVersion": runtime.transaction_version, "specName": "test"});
            let server = thread::spawn(move || {
                while !server_stop.load(Ordering::Relaxed) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(value) => value,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(error) => panic!("mock accept failed: {error}"),
                    };
                    // Accepted sockets may inherit the listener's nonblocking mode
                    // (notably on macOS); request reads below use blocking timeouts.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut reader = BufReader::new(&mut stream);
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                        if line == "\r\n" {
                            break;
                        }
                        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                            length = value.trim().parse::<usize>().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let request: JsonValue = serde_json::from_slice(&body).unwrap();
                    let mut state = server_state.lock().unwrap();
                    let hash = if state.advanced {
                        ADVANCED_HASH
                    } else {
                        PINNED_HASH
                    };
                    let result = match request["method"].as_str().unwrap() {
                        "state_getRuntimeVersion" => {
                            state
                                .runtime_reads
                                .push(request["params"][0].as_str().map(str::to_owned));
                            version.clone()
                        }
                        "system_properties" => json!({}),
                        "chain_getFinalizedHead" => {
                            state.finalized_reads += 1;
                            json!(hex_prefixed(&hash))
                        }
                        "chain_getBlockHash" => json!(hex_prefixed(&hash)),
                        "chain_getHeader" => {
                            let best = request["params"].as_array().is_none_or(Vec::is_empty);
                            let number = 10 + if best { state.finality_lag } else { 0 };
                            json!({"number":format!("{number:#x}"), "parentHash":hex_prefixed(&PINNED_HASH)})
                        }
                        "chain_getBlock" => {
                            state.block_reads += 1;
                            json!({"block":{"extrinsics":state.included.iter().map(|xt| hex_prefixed(xt)).collect::<Vec<_>>()}})
                        }
                        "system_accountNextIndex" => {
                            state.nonce_reads += 1;
                            // Preparation and the inner proof already checked
                            // the nonce. Advance finality just before the
                            // carrier's check, after encryption has completed.
                            if state.advance_after_inner && state.nonce_reads == 3 {
                                state.advanced = true;
                            }
                            let nonce = NONCE
                                + u64::from(
                                    state.pending
                                        || (state.advanced && state.consume_nonce_on_advance),
                                );
                            json!(state.nonce_override.unwrap_or(nonce))
                        }
                        "state_getStorage" => {
                            let key = request["params"][0].as_str().unwrap();
                            let block = request["params"].get(1).and_then(JsonValue::as_str);
                            if key == next_key {
                                json!(hex_prefixed(&encoded_key))
                            } else if key == events_key {
                                state.event_reads.push(block.unwrap().to_owned());
                                json!(hex_prefixed(&state.events))
                            } else {
                                let block = block.expect("authority reads must specify a block");
                                let new = block == hex_prefixed(&ADVANCED_HASH);
                                assert!(new || block == hex_prefixed(&PINNED_HASH));
                                if key == enabled_key {
                                    json!("0x01")
                                } else if key == authority_key {
                                    state.authority_reads.push(block.into());
                                    json!(hex_prefixed(if new && state.consume_nonce_on_advance {
                                        &new_authority
                                    } else {
                                        &old_authority
                                    }))
                                } else if key == account_key {
                                    state.account_reads.push(block.into());
                                    json!(hex_prefixed(
                                        &(NONCE + u64::from(new && state.consume_nonce_on_advance))
                                            .encode()
                                    ))
                                } else {
                                    panic!("unexpected storage key {key}")
                                }
                            }
                        }
                        "author_submitExtrinsic" => {
                            state
                                .submitted
                                .push(decode_hex(request["params"][0].as_str().unwrap()).unwrap());
                            JsonValue::Null
                        }
                        method => panic!("unexpected RPC {method}"),
                    };
                    let response = if request["method"] == "author_submitExtrinsic" {
                        // Capture signing output without simulating block execution.
                        json!({"jsonrpc":"2.0", "id":request["id"], "error":{"code":1010,"message":"captured by signing test"}})
                    } else { json!({"jsonrpc":"2.0", "id":request["id"], "result":result}) }.to_string();
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
                }
            });
            Self {
                client: Client {
                    endpoints: vec![endpoint],
                    active_endpoint: RwLock::new(0),
                    validated_endpoints: Mutex::new(HashMap::from([(0, Instant::now())])),
                    nonce_reservations: Mutex::new(NonceReservations::default()),
                    http: HttpClient::builder()
                        .no_proxy()
                        .timeout(Duration::from_secs(5))
                        .build()
                        .unwrap(),
                    next_id: AtomicU64::new(1),
                    runtime: RwLock::new(Arc::new(runtime)),
                    genesis_hash: PINNED_HASH,
                    ss58_format: 42,
                },
                state,
                stop,
                server: Some(server),
                decrypt_key,
            }
        }

        fn call(&self) -> Vec<u8> {
            self.client
                .compose_call(
                    "System",
                    "remark",
                    &Value::record(vec![("remark".into(), Value::Bytes(vec![42]))]),
                )
                .unwrap()
        }

        fn decrypt(&self, ciphertext: &[u8]) -> Vec<u8> {
            let blob = &ciphertext[16..];
            let kem_len = usize::from(u16::from_le_bytes([blob[0], blob[1]]));
            let kem = ml_kem::Ciphertext::<MlKem768>::try_from(&blob[2..2 + kem_len]).unwrap();
            let shared = self.decrypt_key.decapsulate(&kem).unwrap();
            let nonce = &blob[2 + kem_len..2 + kem_len + 24];
            XChaCha20Poly1305::new_from_slice(shared.as_ref())
                .unwrap()
                .decrypt(XNonce::from_slice(nonce), &blob[2 + kem_len + 24..])
                .unwrap()
        }
    }

    fn assert_proof(
        node: &MockNode,
        signer: &Keypair,
        extrinsic: &[u8],
        call: &[u8],
        generation: u64,
        nonce: u64,
    ) {
        use sp_core::Pair;
        let runtime = node.client.runtime().unwrap();
        let decoded = runtime.decode_extrinsic(extrinsic, true).unwrap();
        assert_eq!(
            field(&decoded, "nonce").and_then(as_u128),
            Some(u128::from(nonce))
        );
        let era = match field(&decoded, "era").unwrap() {
            Value::List(parts) | Value::Tuple(parts) => Value::record(vec![
                ("period".into(), parts[0].clone()),
                ("phase".into(), parts[1].clone()),
            ]),
            value => value.clone(),
        };
        let params = TxParams {
            era,
            nonce,
            tip: 0,
            tip_asset_id: None,
            genesis_hash: PINNED_HASH,
            era_block_hash: PINNED_HASH,
            metadata_hash: Some(
                metadata_digest(
                    &runtime.metadata_bytes,
                    &ChainInfo {
                        spec_version: runtime.spec_version,
                        spec_name: "test".into(),
                        base58_prefix: 42,
                        decimals: 9,
                        token_symbol: "TAO".into(),
                    },
                )
                .unwrap(),
            ),
        };
        let (extra, additional) = runtime.signature_payload_parts(&params).unwrap();
        let mut payload = call.to_vec();
        payload.extend(extra);
        payload.extend(additional);
        let mut bytes = extrinsic;
        let _ = codec::Compact::<u32>::decode(&mut bytes).unwrap();
        assert_eq!(u8::decode(&mut bytes).unwrap(), 0x84);
        assert_eq!(u8::decode(&mut bytes).unwrap(), 2);
        let address = Vec::<u8>::decode(&mut bytes).unwrap();
        if crate::keys::is_falcon_crypto(signer.crypto_type()) {
            let proof = subtensor_hashed::falcon::SignerAddress::from_bytes(&address).unwrap();
            assert_eq!(proof.generation, generation);
            assert_eq!(proof.account, signer.public_key_bytes());
            assert!(proof.verify(&payload));
        } else if is_pq_crypto(signer.crypto_type()) {
            let proof =
                subtensor_hashed::mldsa::SignerAddress::decode(&mut address.as_slice()).unwrap();
            assert_eq!(proof.generation, generation);
            assert_eq!(proof.account, signer.public_key_bytes());
            assert!(proof.verify(&payload));
        } else {
            let proof = subtensor_hashed::SignerAddress::decode(&mut address.as_slice()).unwrap();
            assert_eq!(proof.generation, generation);
            assert_eq!(proof.account, signer.public_key_bytes());
            let scheme = u8::decode(&mut bytes).unwrap();
            let signature = <[u8; 64]>::decode(&mut bytes).unwrap();
            let payload = proof.signing_hash(&payload);
            let valid = if scheme == 1 {
                sp_core::sr25519::Pair::verify(
                    &sp_core::sr25519::Signature::from_raw(signature),
                    payload,
                    &sp_core::sr25519::Public::from_raw(proof.public_key),
                )
            } else {
                assert_eq!(scheme, 0);
                sp_core::ed25519::Pair::verify(
                    &sp_core::ed25519::Signature::from_raw(signature),
                    payload,
                    &sp_core::ed25519::Public::from_raw(proof.public_key),
                )
            };
            assert!(valid);
        }
    }

    fn wallet_modes() -> [u8; 5] {
        [
            crate::keys::CRYPTO_HASHED,
            crate::keys::CRYPTO_HASHED_ED25519,
            crate::keys::CRYPTO_MLDSA65,
            crate::keys::CRYPTO_FALCON512_HASHED,
            crate::keys::CRYPTO_FALCON1024_HASHED,
        ]
    }

    fn shield_events(node: &MockNode, inner_success: bool) -> Vec<u8> {
        let dispatch_info = Value::record(vec![
            (
                "weight".into(),
                Value::record(vec![
                    ("ref_time".into(), Value::Uint(1)),
                    ("proof_size".into(), Value::Uint(0)),
                ]),
            ),
            ("class".into(), Value::str("Normal")),
            ("pays_fee".into(), Value::str("Yes")),
        ]);
        let event = |index, pallet: &str, name: &str, attributes| {
            Value::record(vec![
                (
                    "phase".into(),
                    Value::record(vec![("ApplyExtrinsic".into(), Value::Uint(index))]),
                ),
                (
                    "event".into(),
                    Value::record(vec![(
                        pallet.into(),
                        Value::record(vec![(name.into(), attributes)]),
                    )]),
                ),
                ("topics".into(), Value::List(vec![])),
            ])
        };
        let mut records = vec![event(
            0,
            "System",
            "ExtrinsicSuccess",
            Value::record(vec![("dispatch_info".into(), dispatch_info.clone())]),
        )];
        records.push(event(
            1,
            "System",
            if inner_success {
                "ExtrinsicSuccess"
            } else {
                "ExtrinsicFailed"
            },
            Value::record(if inner_success {
                vec![("dispatch_info".into(), dispatch_info)]
            } else {
                vec![
                    ("dispatch_error".into(), Value::str("BadOrigin")),
                    ("dispatch_info".into(), dispatch_info),
                ]
            }),
        ));
        records.push(event(
            1,
            "TransactionPayment",
            "TransactionFeePaid",
            Value::record(vec![
                ("who".into(), Value::Bytes(vec![42; 32])),
                ("actual_fee".into(), Value::Uint(3)),
                ("tip".into(), Value::Uint(0)),
            ]),
        ));
        let runtime = node.client.runtime().unwrap();
        let mut encoded = Vec::new();
        runtime
            .encode_id(
                storage_info(&runtime, "System", "Events")
                    .unwrap()
                    .value_type,
                &Value::List(records),
                &mut encoded,
            )
            .unwrap();
        encoded
    }

    fn successful_carrier() -> TxOutcome {
        let mut carrier = TxOutcome::pool_rejection("carrier".into(), "success".into());
        carrier.success = true;
        carrier.block_number = Some(10);
        carrier.fee_rao = Some(7);
        carrier
    }

    #[test]
    fn receipts_report_nested_dispatch_failures_after_successful_wrappers() {
        for (pallet, name, result_field) in [
            ("Sudo", "Sudid", "sudo_result"),
            ("Sudo", "SudoAsDone", "sudo_result"),
            ("Proxy", "ProxyExecuted", "result"),
            ("Multisig", "MultisigExecuted", "result"),
            ("Utility", "BatchInterrupted", "error"),
            ("Utility", "ItemFailed", "error"),
        ] {
            for module in [false, true] {
                let signer =
                    Keypair::from_seed(&[34; 32], crate::keys::CRYPTO_MLDSA65_FIXED).unwrap();
                let node = MockNode::new(&signer);
                let runtime = node.client.runtime().unwrap();
                let event = |pallet: &str, name: &str, attributes| {
                    Value::record(vec![
                        (
                            "phase".into(),
                            Value::record(vec![("ApplyExtrinsic".into(), Value::Uint(1))]),
                        ),
                        (
                            "event".into(),
                            Value::record(vec![(
                                pallet.into(),
                                Value::record(vec![(name.into(), attributes)]),
                            )]),
                        ),
                        ("topics".into(), Value::List(vec![])),
                    ])
                };
                let error = if module {
                    Value::record(vec![(
                        "Module".into(),
                        Value::record(vec![
                            ("index".into(), Value::Uint(5)),
                            ("error".into(), Value::Bytes(vec![2, 0, 0, 0])),
                        ]),
                    )])
                } else {
                    Value::str("BadOrigin")
                };
                let attributes = |result| {
                    let mut fields = vec![(result_field.into(), result)];
                    if pallet == "Multisig" {
                        fields.extend([
                            ("approving".into(), Value::Bytes(vec![42; 32])),
                            (
                                "timepoint".into(),
                                Value::record(vec![
                                    ("height".into(), Value::Uint(1)),
                                    ("index".into(), Value::Uint(0)),
                                ]),
                            ),
                            ("multisig".into(), Value::Bytes(vec![43; 32])),
                            ("call_hash".into(), Value::Bytes(vec![44; 32])),
                        ]);
                    } else if name == "BatchInterrupted" {
                        fields.push(("index".into(), Value::Uint(1)));
                    }
                    Value::record(fields)
                };
                let mut records = Vec::new();
                if result_field != "error" {
                    records.push(event(
                        pallet,
                        name,
                        attributes(Value::record(vec![("Ok".into(), Value::Null)])),
                    ));
                }
                records.push(event(
                    pallet,
                    name,
                    attributes(if result_field == "error" {
                        error
                    } else {
                        Value::record(vec![("Err".into(), error)])
                    }),
                ));
                records.push(event(
                    "System",
                    "ExtrinsicSuccess",
                    Value::record(vec![(
                        "dispatch_info".into(),
                        Value::record(vec![
                            (
                                "weight".into(),
                                Value::record(vec![
                                    ("ref_time".into(), Value::Uint(1)),
                                    ("proof_size".into(), Value::Uint(0)),
                                ]),
                            ),
                            ("class".into(), Value::str("Normal")),
                            ("pays_fee".into(), Value::str("Yes")),
                        ]),
                    )]),
                ));
                let mut encoded = Vec::new();
                runtime
                    .encode_id(
                        storage_info(&runtime, "System", "Events")
                            .unwrap()
                            .value_type,
                        &Value::List(records),
                        &mut encoded,
                    )
                    .unwrap();
                node.state.lock().unwrap().events = encoded;
                let outcome = node
                    .client
                    .decode_outcome("nested".into(), hex_prefixed(&ADVANCED_HASH), 10, 1)
                    .unwrap();
                assert!(!outcome.success, "{pallet}.{name} hid a dispatch failure");
                let error = outcome.error.unwrap();
                assert_eq!(
                    error.name,
                    if module {
                        "InsufficientBalance"
                    } else {
                        "BadOrigin"
                    }
                );
                assert_eq!(
                    error.pallet.as_deref(),
                    if module { Some("Balances") } else { None }
                );
                let state = node.state.lock().unwrap();
                assert_eq!(state.runtime_reads, vec![Some(hex_prefixed(&PINNED_HASH))]);
                assert_eq!(state.event_reads, vec![hex_prefixed(&ADVANCED_HASH)]);
            }
        }
    }

    #[test]
    fn receipts_use_execution_parent_metadata_and_inclusion_storage() {
        for (number, inclusion, execution) in [
            (10, ADVANCED_HASH, PINNED_HASH),
            (0, PINNED_HASH, PINNED_HASH),
        ] {
            let signer = Keypair::from_seed(&[34; 32], crate::keys::CRYPTO_MLDSA65_FIXED).unwrap();
            let node = MockNode::new(&signer);
            node.state.lock().unwrap().events = shield_events(&node, false);
            let outcome = node
                .client
                .decode_outcome("inner".into(), hex_prefixed(&inclusion), number, 1)
                .unwrap();
            assert!(!outcome.success);
            assert_eq!(outcome.error.unwrap().name, "BadOrigin");
            assert_eq!(outcome.fee_rao, Some(3));
            let state = node.state.lock().unwrap();
            assert_eq!(state.runtime_reads, vec![Some(hex_prefixed(&execution))]);
            assert_eq!(state.event_reads, vec![hex_prefixed(&inclusion)]);
        }
    }

    #[test]
    fn shield_reports_inner_dispatch_outcome_and_both_fees() {
        for success in [false, true] {
            let signer = Keypair::from_seed(&[34; 32], crate::keys::CRYPTO_MLDSA65_FIXED).unwrap();
            let node = MockNode::new(&signer);
            let inner = vec![42];
            let events = shield_events(&node, success);
            {
                let mut state = node.state.lock().unwrap();
                state.included = vec![vec![41], inner.clone()];
                state.events = events;
            }
            let result = node
                .client
                .resolve_shielded_inner(
                    &inner,
                    "inner".into(),
                    successful_carrier(),
                    true,
                    Duration::from_secs(5),
                )
                .unwrap();
            assert_eq!(result.success, success);
            assert_eq!(
                result.error.as_ref().map(|error| error.name.as_str()),
                if success { None } else { Some("BadOrigin") }
            );
            assert_eq!(result.extrinsic_hash, "inner");
            assert_eq!(result.extrinsic_index, Some(1));
            assert_eq!(result.fee_rao, Some(10));
            assert_eq!(result.data["carrier_extrinsic_hash"], Value::str("carrier"));
            assert_eq!(result.data["carrier_fee_rao"], Value::Uint(7));
            assert_eq!(result.data["inner_fee_rao"], Value::Uint(3));
        }
    }

    #[test]
    fn shield_carrier_success_does_not_hide_missing_inner_inclusion() {
        let signer = Keypair::from_seed(&[35; 32], crate::keys::CRYPTO_MLDSA65_FIXED).unwrap();
        let node = MockNode::new(&signer);
        node.state.lock().unwrap().included = vec![vec![41]];
        let result = node
            .client
            .resolve_shielded_inner(
                &[42],
                "inner".into(),
                successful_carrier(),
                false,
                Duration::from_millis(100),
            )
            .unwrap();
        assert!(!result.success);
        assert!(result.message.contains("not observed"));
        assert_eq!(
            result.data.get("submission_uncertain"),
            Some(&Value::Bool(true))
        );
        assert_eq!(result.extrinsic_hash, "inner");
        assert_eq!(result.fee_rao, Some(7));
        assert_eq!(result.data["carrier_extrinsic_hash"], Value::str("carrier"));
        assert!(node.state.lock().unwrap().block_reads > 0);
    }

    #[test]
    fn fixed_ms_signs_queued_nonces_without_authority_records() {
        for crypto in [
            crate::keys::CRYPTO_MLDSA65_FIXED,
            crate::keys::CRYPTO_FALCON512,
            crate::keys::CRYPTO_FALCON1024,
        ] {
            let signer = Keypair::from_seed(&[31; 32], crypto).unwrap();
            let node = MockNode::new(&signer);
            let call = node.call();
            node.state.lock().unwrap().pending = true;
            for nonce in [NONCE, NONCE + 1, NONCE + 2] {
                let (encoded, _) = node
                    .client
                    .sign_extrinsic(&call, &signer, nonce, None)
                    .unwrap();
                assert_proof(&node, &signer, &encoded, &call, 0, nonce);
            }
            let state = node.state.lock().unwrap();
            assert!(state.authority_reads.is_empty());
            assert!(state.account_reads.is_empty());
        }
    }

    #[test]
    fn fixed_ms_shield_signs_both_nonces_with_the_same_key() {
        for crypto in [
            crate::keys::CRYPTO_MLDSA65_FIXED,
            crate::keys::CRYPTO_FALCON512,
            crate::keys::CRYPTO_FALCON1024,
        ] {
            let signer = Keypair::from_seed(&[32; 32], crypto).unwrap();
            let node = MockNode::new(&signer);
            let call = node.call();
            let outcome = node.client.submit_shielded(&call, &signer, false).unwrap();
            assert!(!outcome.success); // The server captures, then rejects the carrier.
            let state = node.state.lock().unwrap();
            assert!(state.authority_reads.is_empty());
            assert!(state.account_reads.is_empty());
            assert_eq!(state.finalized_reads, 1);
            let outer = &state.submitted[0];
            let runtime = node.client.runtime().unwrap();
            let decoded = runtime.decode_extrinsic(outer, true).unwrap();
            let Value::List(args) = field(field(&decoded, "call").unwrap(), "call_args").unwrap()
            else {
                panic!("decoded call arguments")
            };
            let ciphertext = args
                .iter()
                .find_map(|arg| {
                    (field(arg, "name") == Some(&Value::str("ciphertext")))
                        .then(|| value_bytes(field(arg, "value").unwrap()).unwrap())
                })
                .unwrap();
            let inner = node.decrypt(&ciphertext);
            let outer_call = runtime
                .compose_call(
                    "MevShield",
                    "submit_encrypted",
                    &Value::record(vec![("ciphertext".into(), Value::Bytes(ciphertext))]),
                )
                .unwrap();
            assert_proof(&node, &signer, outer, &outer_call, 0, NONCE);
            assert_proof(&node, &signer, &inner, &call, 0, NONCE + 1);
        }
    }

    #[test]
    fn shield_uses_short_mortal_eras_for_every_wallet_mode() {
        for crypto in [0, 1, 4, 6, 7, 8] {
            let signer = Keypair::from_seed(&[36; 32], crypto).unwrap();
            let fixture = Keypair::from_seed(&[36; 32], crate::keys::CRYPTO_HASHED).unwrap();
            let node = MockNode::new(if crypto <= 1 { &fixture } else { &signer });
            let call = node.call();
            let outcome = node.client.submit_shielded(&call, &signer, false).unwrap();
            assert!(!outcome.success); // The server captures, then rejects the carrier.
            let outer = node.state.lock().unwrap().submitted[0].clone();
            let runtime = node.client.runtime().unwrap();
            let decoded = runtime.decode_extrinsic(&outer, true).unwrap();
            let Value::List(args) = field(field(&decoded, "call").unwrap(), "call_args").unwrap()
            else {
                panic!("decoded call arguments")
            };
            let ciphertext = args
                .iter()
                .find_map(|arg| {
                    (field(arg, "name") == Some(&Value::str("ciphertext")))
                        .then(|| value_bytes(field(arg, "value").unwrap()).unwrap())
                })
                .unwrap();
            let inner = node.decrypt(&ciphertext);
            for extrinsic in [&outer, &inner] {
                let decoded = runtime.decode_extrinsic(extrinsic, true).unwrap();
                let era = field(&decoded, "era").unwrap();
                assert_eq!(tuple_item(era, 0).and_then(as_u128), Some(8));
            }
            let (ordinary, _) = node
                .client
                .sign_extrinsic(&call, &signer, NONCE, Some(DEFAULT_ERA_PERIOD))
                .unwrap();
            let decoded = runtime.decode_extrinsic(&ordinary, true).unwrap();
            assert_eq!(
                tuple_item(field(&decoded, "era").unwrap(), 0).and_then(as_u128),
                Some(64)
            );
        }
    }

    #[test]
    fn shield_era_is_anchored_on_the_best_head_despite_finality_lag() {
        for crypto in [4, 6, 7, 8] {
            let signer = Keypair::from_seed(&[37; 32], crypto).unwrap();
            let node = MockNode::new(&signer);
            node.state.lock().unwrap().finality_lag = 20;
            let call = node.call();
            node.client.submit_shielded(&call, &signer, false).unwrap();
            let outer = node.state.lock().unwrap().submitted[0].clone();
            let runtime = node.client.runtime().unwrap();
            let decoded = runtime.decode_extrinsic(&outer, true).unwrap();
            // Best head 30 anchors on stored parent 29 (phase 29 % 8 = 5);
            // finalized head 10 would anchor on 9 (phase 1).
            let era = field(&decoded, "era").unwrap();
            assert_eq!(tuple_item(era, 1).and_then(as_u128), Some(5));
        }
    }

    #[test]
    fn fixed_ms_shield_rejects_exhausted_inner_nonce_before_submitting() {
        for crypto in [
            crate::keys::CRYPTO_MLDSA65_FIXED,
            crate::keys::CRYPTO_FALCON512,
            crate::keys::CRYPTO_FALCON1024,
        ] {
            let signer = Keypair::from_seed(&[33; 32], crypto).unwrap();
            let node = MockNode::new(&signer);
            node.state.lock().unwrap().nonce_override = Some(u64::from(u32::MAX) - 1);
            let error = node
                .client
                .submit_shielded(&node.call(), &signer, false)
                .unwrap_err();
            assert!(error.to_string().contains("nonce exhausted"));
            assert!(node.state.lock().unwrap().submitted.is_empty());
        }
    }

    #[test]
    fn standard_keys_keep_explicit_nonce_signing_without_registered_authority() {
        for crypto in [crate::keys::CRYPTO_ED25519, crate::keys::CRYPTO_SR25519] {
            let signer = Keypair::from_seed(&[26; 32], crypto).unwrap();
            let fixture = Keypair::from_seed(&[26; 32], crate::keys::CRYPTO_HASHED).unwrap();
            let node = MockNode::new(&fixture);
            let (encoded, _) = node
                .client
                .sign_extrinsic(&node.call(), &signer, NONCE + 7, None)
                .unwrap();
            let decoded = node
                .client
                .runtime()
                .unwrap()
                .decode_extrinsic(&encoded, true)
                .unwrap();
            assert_eq!(
                field(&decoded, "nonce").and_then(as_u128),
                Some(u128::from(NONCE + 7))
            );
            let state = node.state.lock().unwrap();
            assert_eq!(state.finalized_reads, 0);
            assert_eq!(state.nonce_reads, 0);
            assert!(state.authority_reads.is_empty());
            assert!(state.account_reads.is_empty());
        }
    }

    #[test]
    fn shield_pair_pins_authority_and_nonce_when_finality_advances() {
        for crypto in wallet_modes() {
            let signer = Keypair::from_seed(&[27; 32], crypto).unwrap();
            let node = MockNode::new(&signer);
            node.state.lock().unwrap().advance_after_inner = true;
            let call = node.call();
            let outcome = node.client.submit_shielded(&call, &signer, false).unwrap();
            assert!(!outcome.success); // Mock node only captures the signed carrier.
            let state = node.state.lock().unwrap();
            assert!(state.advanced);
            assert_eq!(state.finalized_reads, 1);
            assert_eq!(state.authority_reads, [hex_prefixed(&PINNED_HASH)]);
            assert_eq!(state.account_reads, [hex_prefixed(&PINNED_HASH)]);
            assert_eq!(state.submitted.len(), 1);
            let outer = &state.submitted[0];
            let decoded = node
                .client
                .runtime()
                .unwrap()
                .decode_extrinsic(outer, true)
                .unwrap();
            let outer_call = field(&decoded, "call").unwrap();
            let args = field(outer_call, "call_args").unwrap();
            let Value::List(args) = args else {
                panic!("decoded call arguments")
            };
            let ciphertext = args
                .iter()
                .find_map(|arg| {
                    (field(arg, "name") == Some(&Value::str("ciphertext")))
                        .then(|| value_bytes(field(arg, "value").unwrap()).unwrap())
                })
                .unwrap();
            let inner = node.decrypt(&ciphertext);
            let encoded_outer = node
                .client
                .runtime()
                .unwrap()
                .compose_call(
                    "MevShield",
                    "submit_encrypted",
                    &Value::record(vec![("ciphertext".into(), Value::Bytes(ciphertext))]),
                )
                .unwrap();
            assert_proof(&node, &signer, outer, &encoded_outer, GENERATION, NONCE);
            assert_proof(&node, &signer, &inner, &call, GENERATION + 1, NONCE + 1);
        }
    }

    #[test]
    fn shield_rejects_nonce_consumed_between_inner_and_carrier() {
        for crypto in wallet_modes() {
            let signer = Keypair::from_seed(&[28; 32], crypto).unwrap();
            let node = MockNode::new(&signer);
            {
                let mut state = node.state.lock().unwrap();
                state.advance_after_inner = true;
                state.consume_nonce_on_advance = true;
            }
            let error = node
                .client
                .submit_shielded(&node.call(), &signer, false)
                .unwrap_err();
            assert!(error.to_string().contains("pending transaction"));
            let state = node.state.lock().unwrap();
            assert!(state.advanced);
            assert_eq!(state.authority_reads, [hex_prefixed(&PINNED_HASH)]);
            assert!(state.submitted.is_empty());
        }
    }

    #[test]
    fn registered_submissions_reject_pending_and_explicit_future_nonces_then_refresh() {
        for crypto in wallet_modes() {
            let signer = Keypair::from_seed(&[29; 32], crypto).unwrap();
            let node = MockNode::new(&signer);
            let call = node.call();
            node.state.lock().unwrap().pending = true;
            let error = node
                .client
                .submit_with_wait(
                    &call,
                    &signer,
                    None,
                    Some(DEFAULT_ERA_PERIOD),
                    TxWait::Included,
                    DEFAULT_RECEIPT_TIMEOUT,
                )
                .unwrap_err();
            assert!(error.to_string().contains("pending transaction"));
            node.state.lock().unwrap().pending = false;
            let error = node
                .client
                .sign_extrinsic(&call, &signer, NONCE + 1, Some(DEFAULT_ERA_PERIOD))
                .unwrap_err();
            assert!(error.to_string().contains("current on-chain nonce"));
            let (first, _) = node
                .client
                .sign_extrinsic(&call, &signer, NONCE, Some(DEFAULT_ERA_PERIOD))
                .unwrap();
            assert_proof(&node, &signer, &first, &call, GENERATION, NONCE);
            {
                let mut state = node.state.lock().unwrap();
                state.advanced = true;
                state.consume_nonce_on_advance = true;
            }
            let (next, _) = node
                .client
                .sign_extrinsic(&call, &signer, NONCE + 1, None)
                .unwrap();
            assert_proof(&node, &signer, &next, &call, GENERATION + 1, NONCE + 1);
            assert!(node.state.lock().unwrap().submitted.is_empty());
        }
    }
}
