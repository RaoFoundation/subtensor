//! Build-and-patch workflow for producing a local test chainspec from live network state.
//!
//! This module implements the `build-patched-spec` subcommand scenario:
//!
//! 1. Start a temporary node and sync it to the requested chain.
//! 2. Wait until sync is considered stable (RPC-reported near-head status).
//! 3. Stop the temporary node and run `export-state` from the synced database.
//! 4. Apply patching to the raw chainspec:
//!    - replace validator/authority sets with selected dev authorities,
//!    - set Sudo to the first selected validator,
//!    - clear session-derived keys and localize top-level chain fields.
//! 5. Write the final patched chainspec JSON to the requested output path.
//!
//! The result is intended for local/mainnet-clone style testing where runtime state is taken from a
//! live network, but governance/validator control is reassigned to test authorities.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jsonrpsee::{
    core::client::ClientT,
    http_client::{HttpClient, HttpClientBuilder},
    rpc_params,
};
use serde_json::{Value, json};
use sp_runtime::codec::{DecodeAll, Encode};

use crate::cli::CloneStateCmd;

type CloneResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const RPC_POLL_INTERVAL: Duration = Duration::from_secs(2);
const GRANDPA_AUTHORITIES_WELL_KNOWN_KEY: &[u8] = b":grandpa_authorities";

/// Execute `build-patched-spec`: sync network state, export raw chainspec, apply clone patch.
pub fn run(cmd: &CloneStateCmd, skip_history_backfill: bool) -> sc_cli::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|err| sc_cli::Error::Application(Box::new(err)))?;

    runtime
        .block_on(async_run(cmd, skip_history_backfill))
        .map_err(sc_cli::Error::Application)
}

async fn async_run(cmd: &CloneStateCmd, skip_history_backfill: bool) -> CloneResult<()> {
    let validators = selected_validators(cmd);
    let selected_names = validators
        .iter()
        .map(|seed| seed.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(",");

    fs::create_dir_all(&cmd.base_path)?;

    if let Some(parent) = cmd.output.parent() {
        fs::create_dir_all(parent)?;
    }

    let current_exe = std::env::current_exe()?;
    let database_arg = database_arg(cmd.database);
    let sync_arg = sync_arg(cmd.sync);

    log::info!(
        "build-patched-spec: validators={} history_backfill={}",
        selected_names,
        if skip_history_backfill {
            "skip"
        } else {
            "keep"
        }
    );

    let mut sync_args = vec![
        "--base-path".to_string(),
        cmd.base_path.display().to_string(),
        "--chain".to_string(),
        cmd.chain.clone(),
        "--sync".to_string(),
        sync_arg.to_string(),
        "--database".to_string(),
        database_arg.to_string(),
        "--rpc-port".to_string(),
        cmd.rpc_port.to_string(),
        "--port".to_string(),
        cmd.port.to_string(),
        "--out-peers".to_string(),
        cmd.out_peers.to_string(),
        "--rpc-methods".to_string(),
        "unsafe".to_string(),
        "--no-telemetry".to_string(),
        "--no-prometheus".to_string(),
        "--no-mdns".to_string(),
        "--name".to_string(),
        "build-patched-spec-sync".to_string(),
        "--history-backfill".to_string(),
        if skip_history_backfill {
            "skip".to_string()
        } else {
            "keep".to_string()
        },
    ];

    for bootnode in &cmd.bootnodes {
        sync_args.push("--bootnodes".to_string());
        sync_args.push(bootnode.clone());
    }

    log::info!("build-patched-spec: starting sync node");

    let mut sync_child = Command::new(&current_exe)
        .args(&sync_args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;

    let sync_wait_result = wait_for_sync_completion(&mut sync_child, cmd).await;
    let stop_result = stop_child_gracefully(&mut sync_child).await;

    sync_wait_result?;
    stop_result?;

    let raw_tmp = temp_raw_path()?;

    log::info!("build-patched-spec: exporting raw state");

    export_raw_state(&current_exe, cmd, database_arg, &raw_tmp)?;

    log::info!("build-patched-spec: applying clone patch");

    patch_raw_chainspec_file(&raw_tmp, &cmd.output, &validators)?;

    if let Err(err) = fs::remove_file(&raw_tmp) {
        log::warn!(
            "build-patched-spec: warning: failed to remove temp file {}: {err}",
            raw_tmp.display()
        );
    }

    log::info!("build-patched-spec: wrote {}", cmd.output.display());

    Ok(())
}

async fn wait_for_sync_completion(sync_child: &mut Child, cmd: &CloneStateCmd) -> CloneResult<()> {
    let timeout = Duration::from_secs(cmd.sync_timeout_sec);
    let start = Instant::now();
    let mut stable_ready_checks = 0u8;
    let rpc_url = format!("http://127.0.0.1:{}", cmd.rpc_port);
    let rpc_client = HttpClientBuilder::default()
        .request_timeout(Duration::from_secs(10))
        .build(rpc_url)?;

    log::info!(
        "build-patched-spec: waiting for sync completion (timeout={}s)",
        cmd.sync_timeout_sec
    );

    while sync_child
        .try_wait()
        .map_err(|err| std::io::Error::other(format!("Failed to poll sync node process: {err}")))?
        .is_none()
    {
        if start.elapsed() > timeout {
            return Err(format!(
                "Timed out waiting for sync completion after {} seconds",
                cmd.sync_timeout_sec
            )
            .into());
        }

        match query_sync_status(&rpc_client).await {
            Ok(status) => {
                let is_ready = !status.is_syncing
                    && status.peers > 0
                    && status.current > 0
                    && status.highest > 0
                    && status.current.saturating_add(cmd.sync_lag_blocks) >= status.highest;

                if is_ready {
                    stable_ready_checks = stable_ready_checks.saturating_add(1);
                    if stable_ready_checks >= 3 {
                        log::info!("build-patched-spec: sync target reached");
                        return Ok(());
                    }
                } else {
                    stable_ready_checks = 0;
                }
            }
            Err(_) => {
                // RPC may not be ready yet.
                stable_ready_checks = 0;
            }
        }

        tokio::time::sleep(RPC_POLL_INTERVAL).await;
    }

    let status = sync_child
        .try_wait()
        .map_err(|err| std::io::Error::other(format!("Failed to poll sync node process: {err}")))?
        .ok_or_else(|| std::io::Error::other("Sync node status became unavailable"))?;

    Err(format!("Sync node exited unexpectedly: {status}").into())
}

async fn stop_child_gracefully(child: &mut Child) -> CloneResult<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }

    Command::new("kill")
        .arg("-INT")
        .arg(child.id().to_string())
        .status()?;

    for _ in 0..30 {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    child.kill()?;

    child.wait()?;

    Ok(())
}

fn export_raw_state(
    current_exe: &Path,
    cmd: &CloneStateCmd,
    database_arg: &str,
    raw_tmp: &Path,
) -> CloneResult<()> {
    let stdout = File::create(raw_tmp)?;
    let status = Command::new(current_exe)
        .args([
            "export-state",
            "--chain",
            &cmd.chain,
            "--base-path",
            &cmd.base_path.display().to_string(),
            "--database",
            database_arg,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::inherit())
        .status()?;

    if !status.success() {
        return Err(format!("export-state failed with status {status}").into());
    }

    Ok(())
}

struct SyncStatus {
    current: u64,
    highest: u64,
    peers: u64,
    is_syncing: bool,
}

async fn query_sync_status(rpc_client: &HttpClient) -> CloneResult<SyncStatus> {
    let sync = rpc_call(rpc_client, "system_syncState").await?;
    let health = rpc_call(rpc_client, "system_health").await?;

    let current = parse_u64_field(&sync, "currentBlock")
        .ok_or_else(|| "system_syncState.currentBlock missing".to_string())?;
    let highest = parse_u64_field(&sync, "highestBlock")
        .ok_or_else(|| "system_syncState.highestBlock missing".to_string())?;
    let peers = parse_u64_field(&health, "peers")
        .ok_or_else(|| "system_health.peers missing".to_string())?;
    let is_syncing = health
        .get("isSyncing")
        .and_then(Value::as_bool)
        .ok_or_else(|| "system_health.isSyncing missing".to_string())?;

    Ok(SyncStatus {
        current,
        highest,
        peers,
        is_syncing,
    })
}

async fn rpc_call(rpc_client: &HttpClient, method: &str) -> CloneResult<Value> {
    rpc_client
        .request(method, rpc_params![])
        .await
        .map_err(Into::into)
}

fn parse_u64_field(value: &Value, field: &str) -> Option<u64> {
    let field_value = value.get(field)?;

    if let Value::Number(number) = field_value {
        return number.to_string().parse::<u64>().ok();
    }

    let s = field_value.as_str()?;

    s.parse::<u64>()
        .ok()
        .or_else(|| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
}

fn temp_raw_path() -> CloneResult<PathBuf> {
    let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    Ok(std::env::temp_dir().join(format!("subtensor-clone-export-{epoch}.json")))
}

fn sync_arg(mode: sc_cli::SyncMode) -> &'static str {
    match mode {
        sc_cli::SyncMode::Full => "full",
        sc_cli::SyncMode::Fast => "fast",
        sc_cli::SyncMode::FastUnsafe => "fast-unsafe",
        sc_cli::SyncMode::Warp => "warp",
    }
}

fn database_arg(database: sc_cli::Database) -> &'static str {
    match database {
        #[cfg(feature = "rocksdb")]
        sc_cli::Database::RocksDb => "rocksdb",
        sc_cli::Database::ParityDb => "paritydb",
        sc_cli::Database::Auto => "auto",
        sc_cli::Database::ParityDbDeprecated => "paritydb-experimental",
    }
}

fn selected_validators(cmd: &CloneStateCmd) -> Vec<&'static str> {
    let explicit = cmd.alice || cmd.bob || cmd.charlie;
    let mut selected = Vec::new();

    if explicit {
        if cmd.alice {
            selected.push("Alice");
        }
        if cmd.bob {
            selected.push("Bob");
        }
        if cmd.charlie {
            selected.push("Charlie");
        }
    } else {
        selected.push("Alice"); // only alice by default
    }

    selected
}

fn patch_raw_chainspec_file(
    input: &Path,
    output: &Path,
    validators: &[&'static str],
) -> CloneResult<()> {
    let file = File::open(input)?;
    let reader = BufReader::with_capacity(64 * 1024 * 1024, file);
    let mut spec: Value = serde_json::from_reader(reader)?;
    patch_raw_spec(&mut spec, validators)?;

    let out = File::create(output)?;
    let writer = BufWriter::with_capacity(64 * 1024 * 1024, out);
    serde_json::to_writer(writer, &spec)?;
    Ok(())
}

fn decode_top_hex(top: &serde_json::Map<String, Value>, key: &str) -> Option<Vec<u8>> {
    let hex_str = top.get(key)?.as_str()?;
    hex::decode(hex_str.strip_prefix("0x").unwrap_or(hex_str)).ok()
}

/// Detect whether the exported state uses V500+ scheme-tagged `PqAuthorityId` storage
/// (`true`) or pre-V500 raw 32-byte keys (`false`).
///
/// Because every `PqAuthorityId` encodes to at least 33 bytes (discriminant + key) while
/// pre-V500 authorities encode to exactly 32 bytes, non-empty `Aura::Authorities` and
/// `Grandpa::Authorities` encodings are mutually exclusive. When neither key is present,
/// fall back to the embedded runtime version in `:code` (defaulting to V500+ tagged).
fn exported_state_uses_tagged_authorities(top: &serde_json::Map<String, Value>) -> bool {
    if let Some(raw) = decode_top_hex(top, &storage_key("Aura", "Authorities")) {
        if let Ok(tagged) = Vec::<subtensor_pq_consensus::PqAuthorityId>::decode_all(&mut &raw[..])
            && !tagged.is_empty()
        {
            return true;
        }
        if let Ok(legacy) = Vec::<[u8; 32]>::decode_all(&mut &raw[..])
            && !legacy.is_empty()
        {
            return false;
        }
    }
    if let Some(raw) = decode_top_hex(top, &storage_key("Grandpa", "Authorities")) {
        if let Ok(tagged) =
            Vec::<(subtensor_pq_consensus::PqAuthorityId, u64)>::decode_all(&mut &raw[..])
            && !tagged.is_empty()
        {
            return true;
        }
        if let Ok(legacy) = Vec::<([u8; 32], u64)>::decode_all(&mut &raw[..])
            && !legacy.is_empty()
        {
            return false;
        }
    }
    if let Some(wasm) = decode_top_hex(top, &to_hex(b":code")) {
        struct RawCodeFetcher<'a>(&'a [u8]);
        impl sp_core::traits::FetchRuntimeCode for RawCodeFetcher<'_> {
            fn fetch_runtime_code(&self) -> Option<std::borrow::Cow<'_, [u8]>> {
                Some(std::borrow::Cow::Borrowed(self.0))
            }
        }
        let fetcher = RawCodeFetcher(&wasm);
        let runtime_code = sp_core::traits::RuntimeCode {
            code_fetcher: &fetcher,
            hash: sp_io::hashing::blake2_256(&wasm).to_vec(),
            heap_pages: None,
        };
        let executor = sc_executor::WasmExecutor::<crate::client::HostFunctions>::builder().build();
        let mut ext = sp_io::TestExternalities::default();
        if let Ok(version) =
            sc_executor::RuntimeVersionOf::runtime_version(&executor, &mut ext.ext(), &runtime_code)
        {
            return version.spec_version >= 500;
        }
    }
    true
}

fn patch_raw_spec(spec: &mut Value, validators: &[&'static str]) -> CloneResult<()> {
    let sudo = validators
        .first()
        .ok_or_else(|| "at least one validator must be selected".to_string())?;

    let top = spec
        .pointer_mut("/genesis/raw/top")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "missing or invalid genesis.raw.top".to_string())?;

    let use_tagged = exported_state_uses_tagged_authorities(top);
    let (aura_encoded, grandpa_encoded) = if use_tagged {
        let aura_keys = validators
            .iter()
            .map(|seed| crate::chain_spec::authority_keys_from_seed(seed).0)
            .collect::<Vec<_>>();
        let grandpa_entries = validators
            .iter()
            .map(|seed| (crate::chain_spec::authority_keys_from_seed(seed).1, 1u64))
            .collect::<Vec<_>>();
        (aura_keys.encode(), grandpa_entries.encode())
    } else {
        let aura_keys = validators
            .iter()
            .map(|seed| crate::chain_spec::get_from_seed::<sp_core::sr25519::Public>(seed))
            .collect::<Vec<_>>();
        let grandpa_entries = validators
            .iter()
            .map(|seed| {
                (
                    crate::chain_spec::get_from_seed::<sp_core::ed25519::Public>(seed),
                    1u64,
                )
            })
            .collect::<Vec<_>>();
        (aura_keys.encode(), grandpa_entries.encode())
    };

    top.insert(
        storage_key("Aura", "Authorities"),
        Value::String(to_hex(&aura_encoded)),
    );
    top.remove(&storage_key("Aura", "PendingAuthorities"));

    top.insert(
        storage_key("Grandpa", "Authorities"),
        Value::String(to_hex(&grandpa_encoded)),
    );

    let mut well_known = vec![0x01u8];
    well_known.extend_from_slice(&grandpa_encoded);
    top.insert(
        to_hex(GRANDPA_AUTHORITIES_WELL_KNOWN_KEY),
        Value::String(to_hex(&well_known)),
    );

    top.insert(
        storage_key("Grandpa", "CurrentSetId"),
        Value::String(to_hex(&0u64.to_le_bytes())),
    );
    top.insert(
        storage_key("Grandpa", "State"),
        Value::String("0x00".into()),
    );
    top.remove(&storage_key("Grandpa", "PendingChange"));
    top.remove(&storage_key("Grandpa", "NextForced"));
    top.remove(&storage_key("Grandpa", "Stalled"));
    remove_by_prefix(top, &storage_key("Grandpa", "SetIdSession"));

    // Reset coupled PQ consensus activation, staged rotations, authority mappings,
    // and Shield keys so a clone exported after PQ activation can author and finalize
    // cleanly with the classical development validators installed above.
    top.remove(&storage_key("AdminUtils", "PqAuraFromSlot"));
    top.remove(&storage_key("AdminUtils", "PqGrandpaFromSetId"));
    top.remove(&storage_key("AdminUtils", "PqPreviousActivation"));
    top.remove(&storage_key("AdminUtils", "PqAuthorityRegistrations"));
    top.remove(&storage_key("AdminUtils", "PendingAuraAccounts"));
    top.remove(&storage_key("AdminUtils", "PendingGrandpaRotation"));
    remove_by_prefix(top, &storage_key("AdminUtils", "AuthorityAccount"));
    top.remove(&storage_key("MevShield", "CurrentKey"));
    top.remove(&storage_key("MevShield", "PendingKey"));
    top.remove(&storage_key("MevShield", "NextKey"));
    top.remove(&storage_key("MevShield", "PendingKeyExpiresAt"));
    top.remove(&storage_key("MevShield", "NextKeyExpiresAt"));
    remove_by_prefix(top, &storage_key("MevShield", "AuthorKeys"));

    let sudo_account =
        crate::chain_spec::get_account_id_from_seed::<sp_core::sr25519::Public>(sudo);
    top.insert(
        storage_key("Sudo", "Key"),
        Value::String(to_hex(&sudo_account.encode())),
    );

    // Strip any pre-existing PQ/Hashed bindings on the installed dev accounts.
    // When cloning a frozen chain, preserve `PqKeys::EcFrozen` and bind the dev
    // Sudo account to its deterministic ML-DSA-65 dev key (canonical
    // `bittensor/pq-suri-seed/v1` derivation for `DEV_PHRASE` + `//{sudo}`) so
    // frozen clones stay frozen and Sudo stays usable via that PQ key.
    clear_dev_pq_bindings(top, sudo, validators);
    let ec_frozen = decode_top_hex(top, &storage_key("PqKeys", "EcFrozen"))
        .is_some_and(|raw| bool::decode_all(&mut raw.as_slice()).unwrap_or(false));
    if ec_frozen {
        bind_dev_pq_sudo(top, sudo, &sudo_account)?;
    }

    remove_by_prefix(top, &storage_prefix("Session"));

    // The dynamic-tempo epoch scheduler anchors on absolute block numbers
    // (`LastEpochBlock + tempo`, `PendingEpochAt`). Mainnet state carries
    // mainnet-scale values (~8.6M), but the clone restarts numbering at 0, so
    // `blocks_since = current - last` saturates to 0 and no subnet would run
    // an epoch for millions of blocks. Dropping the entries resets them to
    // their ValueQuery default (0), which restores the legacy behaviour of
    // each subnet's first epoch firing within its first `tempo` blocks.
    remove_by_prefix(top, &storage_key("SubtensorModule", "LastEpochBlock"));
    remove_by_prefix(top, &storage_key("SubtensorModule", "PendingEpochAt"));

    set_validator_balances(top, sudo, validators, ec_frozen);

    clear_top_level(spec);
    Ok(())
}

fn blake2_128_concat_key(pallet: &str, item: &str, encoded_key: &[u8]) -> String {
    let prefix = frame_support::storage::storage_prefix(pallet.as_bytes(), item.as_bytes());
    let hash = sp_io::hashing::blake2_128(encoded_key);
    let mut full_key = prefix.to_vec();
    full_key.extend_from_slice(&hash);
    full_key.extend_from_slice(encoded_key);
    to_hex(&full_key)
}

/// Derive the canonical 32-byte ML-DSA-65 seed for Substrate's dev SURI `//{seed}`
/// (matching `bittensor_core::derive_substrate_suri_pq_seed(DEV_PHRASE, None, "//{seed}", 0)`).
pub fn dev_sudo_pq_seed(seed: &str) -> CloneResult<[u8; 32]> {
    use sp_core::Pair as _;
    let (_, dev_mini) = sp_core::sr25519::Pair::from_phrase(sp_core::crypto::DEV_PHRASE, None)
        .map_err(|err| format!("failed to parse Substrate DEV_PHRASE: {err:?}"))?;
    let junction = sp_core::crypto::DeriveJunction::from(seed).harden();
    let mut preimage = Vec::with_capacity(25 + 1 + 32 + 4 + 1 + 32);
    preimage.extend_from_slice(b"bittensor/pq-suri-seed/v1");
    preimage.push(0u8); // classical_scheme = Sr25519
    preimage.extend_from_slice(&dev_mini);
    preimage.extend_from_slice(&1u32.to_le_bytes()); // 1 junction
    preimage.push(1u8); // hard junction
    preimage.extend_from_slice(junction.inner());
    Ok(sp_io::hashing::blake2_256(&preimage))
}

fn bind_dev_pq_sudo(
    top: &mut serde_json::Map<String, Value>,
    sudo: &'static str,
    sudo_account: &subtensor_runtime_common::AccountId,
) -> CloneResult<()> {
    let pq_seed = dev_sudo_pq_seed(sudo)?;
    let public = pallet_pq_keys::ml_dsa_65_public_from_seed(&pq_seed);
    let bound = pallet_pq_keys::BoundPqKey::<sp_runtime::traits::ConstU32<1952>> {
        scheme: pallet_pq_keys::PqScheme::MlDsa65,
        public: sp_runtime::BoundedVec::truncate_from(public.to_vec()),
    };
    top.insert(
        blake2_128_concat_key("PqKeys", "PqKeyOf", &sudo_account.encode()),
        Value::String(to_hex(&bound.encode())),
    );
    Ok(())
}

fn clear_dev_pq_bindings(
    top: &mut serde_json::Map<String, Value>,
    sudo: &'static str,
    validators: &[&'static str],
) {
    let mut seeds: Vec<&'static str> = validators.to_vec();
    if !seeds.contains(&sudo) {
        seeds.push(sudo);
    }

    for seed in seeds {
        let account_id =
            crate::chain_spec::get_account_id_from_seed::<sp_core::sr25519::Public>(seed);
        let encoded_id = account_id.encode();

        for reverse_item in ["BindingH160OfAccount", "PqCommitmentH160OfAccount"] {
            let reverse_key = blake2_128_concat_key("PqKeys", reverse_item, &encoded_id);
            if let Some(raw_h160) = decode_top_hex(top, &reverse_key)
                && raw_h160.len() == 20
            {
                for h160_item in [
                    "PqKeyOfH160",
                    "PqCommitmentOfH160",
                    "PqCommitmentAccountOfH160",
                    "MigratedH160",
                ] {
                    top.remove(&blake2_128_concat_key("PqKeys", h160_item, &raw_h160));
                }
            }
            top.remove(&reverse_key);
        }

        for pq_item in ["PqKeyOf", "PqCommitmentOf", "MigratedAccounts"] {
            top.remove(&blake2_128_concat_key("PqKeys", pq_item, &encoded_id));
        }

        for hashed_item in [
            "Accounts",
            "MlDsaAccounts",
            "DerivedAuthorities",
            "VerifiedDerivedPq",
            "StatelessPqAuthorities",
        ] {
            top.remove(&blake2_128_concat_key(
                "HashedAccounts",
                hashed_item,
                &encoded_id,
            ));
        }

        if let Some(alias) = encoded_id.get(..20) {
            let alias_key = blake2_128_concat_key("HashedAccounts", "EvmAliases", alias);
            if top
                .get(&alias_key)
                .and_then(Value::as_str)
                .is_some_and(|v| v.eq_ignore_ascii_case(&to_hex(&encoded_id)))
            {
                top.remove(&alias_key);
            }
        }
    }
}

/// Insert a `System::Account` entry for each validator seed (and `sudo`) so that dev
/// authorities have enough free balance to produce transactions on the cloned chain.
fn set_validator_balances(
    top: &mut serde_json::Map<String, Value>,
    sudo: &'static str,
    validators: &[&'static str],
    ec_frozen: bool,
) {
    const FREE_BALANCE: u64 = 1_000_000_000_000_000; // 1M TAO (9 decimals)

    let mut seeds: Vec<&'static str> = validators.to_vec();
    if !seeds.contains(&sudo) {
        seeds.push(sudo);
    }

    for seed in seeds {
        let account_id =
            crate::chain_spec::get_account_id_from_seed::<sp_core::sr25519::Public>(seed);
        let full_key = blake2_128_concat_key("System", "Account", &account_id.encode());

        let account_info = frame_system::AccountInfo {
            nonce: 0u32,
            consumers: 0u32,
            providers: 1u32, // >=1 to keep account alive
            // Mirror `PqKeys::bind`'s `inc_sufficients` when Sudo is PQ-bound on a frozen clone.
            sufficients: u32::from(ec_frozen && seed == sudo),
            data: pallet_balances::AccountData {
                free: FREE_BALANCE,
                ..Default::default()
            },
        };

        top.insert(full_key, Value::String(to_hex(&account_info.encode())));
    }
}

fn remove_by_prefix(map: &mut serde_json::Map<String, Value>, prefix: &str) {
    let mut keys_to_remove = VecDeque::new();
    for key in map.keys() {
        if key.starts_with(prefix) {
            keys_to_remove.push_back(key.clone());
        }
    }
    while let Some(key) = keys_to_remove.pop_front() {
        map.remove(&key);
    }
}

fn clear_top_level(spec: &mut Value) {
    if let Some(object) = spec.as_object_mut() {
        object.insert("bootNodes".into(), json!([]));
        object.insert("codeSubstitutes".into(), json!({}));
        object.insert("chainType".into(), json!("Local"));
        object.remove("grandpaWarpSyncCheckpoint");
    }
}

fn storage_key(pallet: &str, item: &str) -> String {
    let key = frame_support::storage::storage_prefix(pallet.as_bytes(), item.as_bytes());
    to_hex(&key)
}

fn storage_prefix(pallet: &str) -> String {
    format!(
        "0x{}",
        hex::encode(sp_io::hashing::twox_128(pallet.as_bytes()))
    )
}

fn to_hex(data: &[u8]) -> String {
    format!("0x{}", hex::encode(data))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn target_artifact_path(name: &str) -> PathBuf {
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target"));
        target_dir.join("clone-spec-tests").join(name)
    }

    fn default_cmd() -> CloneStateCmd {
        CloneStateCmd {
            chain: "finney".to_string(),
            base_path: target_artifact_path("base"),
            output: target_artifact_path("out.json"),
            sync: sc_cli::SyncMode::Warp,
            database: sc_cli::Database::ParityDb,
            rpc_port: 9966,
            port: 30466,
            out_peers: 150,
            sync_timeout_sec: 10,
            sync_lag_blocks: 8,
            bootnodes: Vec::new(),
            alice: false,
            bob: false,
            charlie: false,
        }
    }

    fn make_minimal_spec() -> Value {
        let mut top = serde_json::Map::new();
        top.insert(storage_key("Grandpa", "PendingChange"), json!("0x01"));
        top.insert(storage_key("Grandpa", "NextForced"), json!("0x02"));
        top.insert(storage_key("Grandpa", "Stalled"), json!("0x03"));
        top.insert(
            format!("{}{}", storage_key("Grandpa", "SetIdSession"), "deadbeef"),
            json!("0x04"),
        );
        top.insert(format!("{}abcd", storage_prefix("Session")), json!("0x05"));
        top.insert(storage_key("Balances", "TotalIssuance"), json!("0x06"));

        json!({
            "genesis": { "raw": { "top": top } },
            "bootNodes": ["/dns4/example.com/tcp/30333/p2p/12D3KooW..."],
            "codeSubstitutes": { "0x01": "0x02" },
            "chainType": "Live"
        })
    }

    #[test]
    fn selected_validators_defaults_to_alice() {
        let cmd = default_cmd();
        let selected = selected_validators(&cmd);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected.first(), Some(&"Alice"));
    }

    #[test]
    fn selected_validators_respects_explicit_flags() {
        let mut cmd = default_cmd();
        cmd.bob = true;
        cmd.charlie = true;

        let selected = selected_validators(&cmd);
        assert_eq!(selected, vec!["Bob", "Charlie"]);
    }

    #[test]
    fn parse_u64_field_supports_u64_decimal_and_hex_string() {
        let value = json!({
            "a": 42,
            "b": "123",
            "c": "0x2a"
        });

        assert_eq!(parse_u64_field(&value, "a"), Some(42));
        assert_eq!(parse_u64_field(&value, "b"), Some(123));
        assert_eq!(parse_u64_field(&value, "c"), Some(42));
        assert_eq!(parse_u64_field(&value, "missing"), None);
    }

    #[test]
    fn patch_raw_spec_updates_authorities_sudo_and_top_level() {
        let mut spec = make_minimal_spec();
        let validators = vec!["Alice", "Bob"];
        patch_raw_spec(&mut spec, &validators).expect("patch should succeed");

        let top = spec
            .pointer("/genesis/raw/top")
            .and_then(Value::as_object)
            .expect("top should be object");

        let aura_hex = top
            .get(&storage_key("Aura", "Authorities"))
            .and_then(Value::as_str)
            .expect("aura authorities key should exist");
        let aura_raw = hex::decode(aura_hex.trim_start_matches("0x")).expect("hex decode aura");
        let expected_aura = vec![
            crate::chain_spec::authority_keys_from_seed("Alice").0,
            crate::chain_spec::authority_keys_from_seed("Bob").0,
        ]
        .encode();
        assert_eq!(aura_raw, expected_aura);

        let sudo_hex = top
            .get(&storage_key("Sudo", "Key"))
            .and_then(Value::as_str)
            .expect("sudo key should exist");
        assert_eq!(
            sudo_hex,
            to_hex(
                &crate::chain_spec::get_account_id_from_seed::<sp_core::sr25519::Public>("Alice")
                    .encode()
            )
            .as_str()
        );

        assert!(!top.contains_key(&storage_key("Grandpa", "PendingChange")));
        assert!(!top.contains_key(&storage_key("Grandpa", "NextForced")));
        assert!(!top.contains_key(&storage_key("Grandpa", "Stalled")));
        assert!(
            top.keys()
                .all(|k| !k.starts_with(&storage_prefix("Session")))
        );

        assert_eq!(spec.get("chainType"), Some(&json!("Local")));
        assert_eq!(spec.get("bootNodes"), Some(&json!([])));
        assert_eq!(spec.get("codeSubstitutes"), Some(&json!({})));
    }

    #[test]
    fn patch_raw_spec_fails_when_top_missing() {
        let mut spec = json!({});
        let err = patch_raw_spec(&mut spec, &["Alice"]).expect_err("must fail");
        assert!(
            err.to_string()
                .contains("missing or invalid genesis.raw.top"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn patch_raw_spec_preserves_pre_v500_raw_authority_encoding() {
        let mut spec = make_minimal_spec();
        let top = spec
            .pointer_mut("/genesis/raw/top")
            .and_then(Value::as_object_mut)
            .expect("top");
        // Seed pre-V500 raw 32-byte Aura and Grandpa authorities.
        let legacy_aura = vec![[0x11u8; 32], [0x22u8; 32]].encode();
        let legacy_grandpa = vec![([0x33u8; 32], 1u64), ([0x44u8; 32], 1u64)].encode();
        top.insert(
            storage_key("Aura", "Authorities"),
            Value::String(to_hex(&legacy_aura)),
        );
        top.insert(
            storage_key("Grandpa", "Authorities"),
            Value::String(to_hex(&legacy_grandpa)),
        );

        patch_raw_spec(&mut spec, &["Alice", "Bob"]).expect("patch pre-V500 spec");
        let top = spec
            .pointer("/genesis/raw/top")
            .and_then(Value::as_object)
            .expect("top");

        let aura_raw = decode_top_hex(top, &storage_key("Aura", "Authorities")).expect("aura");
        let expected_aura = vec![
            crate::chain_spec::get_from_seed::<sp_core::sr25519::Public>("Alice"),
            crate::chain_spec::get_from_seed::<sp_core::sr25519::Public>("Bob"),
        ]
        .encode();
        assert_eq!(aura_raw, expected_aura);

        let grandpa_raw =
            decode_top_hex(top, &storage_key("Grandpa", "Authorities")).expect("grandpa");
        let expected_grandpa = vec![
            (
                crate::chain_spec::get_from_seed::<sp_core::ed25519::Public>("Alice"),
                1u64,
            ),
            (
                crate::chain_spec::get_from_seed::<sp_core::ed25519::Public>("Bob"),
                1u64,
            ),
        ]
        .encode();
        assert_eq!(grandpa_raw, expected_grandpa);
    }

    #[test]
    fn patch_raw_spec_resets_coupled_pq_consensus_and_shield_state() {
        use subtensor_pq_consensus::{ConsensusSchemeId, PqAuthorityId};

        let mut spec = make_minimal_spec();
        let top = spec
            .pointer_mut("/genesis/raw/top")
            .and_then(Value::as_object_mut)
            .expect("top");
        let pq_pub = ConsensusSchemeId::MlDsa44
            .public_from_seed(&[0x55; 32])
            .expect("pq pub");
        let pq_id = PqAuthorityId::new(ConsensusSchemeId::MlDsa44, pq_pub).expect("pq id");
        top.insert(
            storage_key("Aura", "Authorities"),
            Value::String(to_hex(&vec![pq_id.clone()].encode())),
        );
        top.insert(
            storage_key("Aura", "PendingAuthorities"),
            Value::String("0x01".into()),
        );
        top.insert(
            storage_key("Grandpa", "Authorities"),
            Value::String(to_hex(&vec![(pq_id, 1u64)].encode())),
        );
        top.insert(
            storage_key("AdminUtils", "PqAuraFromSlot"),
            Value::String("0x0a00000000000000".into()),
        );
        top.insert(
            storage_key("AdminUtils", "PqGrandpaFromSetId"),
            Value::String("0x0200000000000000".into()),
        );
        top.insert(
            storage_key("AdminUtils", "PqPreviousActivation"),
            Value::String("0x0000".into()),
        );
        top.insert(
            storage_key("AdminUtils", "PqAuthorityRegistrations"),
            Value::String("0x01".into()),
        );
        top.insert(
            storage_key("AdminUtils", "PendingAuraAccounts"),
            Value::String("0x01".into()),
        );
        top.insert(
            storage_key("AdminUtils", "PendingGrandpaRotation"),
            Value::String("0x01".into()),
        );
        top.insert(
            format!("{}cafe", storage_key("AdminUtils", "AuthorityAccount")),
            Value::String("0x01".into()),
        );
        top.insert(
            storage_key("MevShield", "CurrentKey"),
            Value::String("0x01".into()),
        );
        top.insert(
            storage_key("MevShield", "PendingKey"),
            Value::String("0x01".into()),
        );
        top.insert(
            storage_key("MevShield", "NextKey"),
            Value::String("0x01".into()),
        );
        top.insert(
            format!("{}beef", storage_key("MevShield", "AuthorKeys")),
            Value::String("0x01".into()),
        );

        patch_raw_spec(&mut spec, &["Alice"]).expect("patch PQ-activated V500 spec");
        let top = spec
            .pointer("/genesis/raw/top")
            .and_then(Value::as_object)
            .expect("top");

        let aura_raw = decode_top_hex(top, &storage_key("Aura", "Authorities")).expect("aura");
        assert_eq!(
            aura_raw,
            vec![crate::chain_spec::authority_keys_from_seed("Alice").0].encode()
        );
        for removed in [
            storage_key("Aura", "PendingAuthorities"),
            storage_key("AdminUtils", "PqAuraFromSlot"),
            storage_key("AdminUtils", "PqGrandpaFromSetId"),
            storage_key("AdminUtils", "PqPreviousActivation"),
            storage_key("AdminUtils", "PqAuthorityRegistrations"),
            storage_key("AdminUtils", "PendingAuraAccounts"),
            storage_key("AdminUtils", "PendingGrandpaRotation"),
            storage_key("MevShield", "CurrentKey"),
            storage_key("MevShield", "PendingKey"),
            storage_key("MevShield", "NextKey"),
        ] {
            assert!(!top.contains_key(&removed), "stale key remained: {removed}");
        }
        assert!(
            top.keys()
                .all(|k| !k.starts_with(&storage_key("AdminUtils", "AuthorityAccount")))
        );
        assert!(
            top.keys()
                .all(|k| !k.starts_with(&storage_key("MevShield", "AuthorKeys")))
        );
    }

    #[test]
    fn patch_raw_spec_strips_source_warp_sync_checkpoint() {
        let mut spec = make_minimal_spec();
        spec.as_object_mut().expect("object").insert(
            "grandpaWarpSyncCheckpoint".into(),
            json!({
                "finalizedBlockHeader": "0x01",
                "grandpaAuthoritySet": "0x02"
            }),
        );

        patch_raw_spec(&mut spec, &["Alice"]).expect("patch should succeed");

        assert!(
            spec.get("grandpaWarpSyncCheckpoint").is_none(),
            "patched clone spec must not inherit source chain's warp sync checkpoint"
        );
    }

    #[test]
    fn patch_raw_spec_preserves_ec_freeze_and_binds_dev_pq_sudo() {
        let mut spec = make_minimal_spec();
        let alice_id =
            crate::chain_spec::get_account_id_from_seed::<sp_core::sr25519::Public>("Alice")
                .encode();
        let alice_h160 = vec![0x42u8; 20];
        let unrelated_id = vec![0x99u8; 32];
        let unrelated_h160 = vec![0x77u8; 20];

        let top = spec
            .pointer_mut("/genesis/raw/top")
            .and_then(Value::as_object_mut)
            .expect("top");

        top.insert(
            storage_key("PqKeys", "EcFrozen"),
            Value::String("0x01".into()),
        );
        top.insert(
            blake2_128_concat_key("PqKeys", "PqCommitmentOf", &alice_id),
            Value::String("0x01".into()),
        );
        top.insert(
            blake2_128_concat_key("PqKeys", "BindingH160OfAccount", &alice_id),
            Value::String(to_hex(&alice_h160)),
        );
        top.insert(
            blake2_128_concat_key("PqKeys", "PqKeyOfH160", &alice_h160),
            Value::String("0x01".into()),
        );
        top.insert(
            blake2_128_concat_key("HashedAccounts", "Accounts", &alice_id),
            Value::String("0x01".into()),
        );
        let alice_alias = alice_id.get(..20).expect("32-byte AccountId");
        top.insert(
            blake2_128_concat_key("HashedAccounts", "EvmAliases", alice_alias),
            Value::String(to_hex(&alice_id)),
        );

        let unrelated_pq_key = blake2_128_concat_key("PqKeys", "PqKeyOf", &unrelated_id);
        let unrelated_h160_key = blake2_128_concat_key("PqKeys", "PqKeyOfH160", &unrelated_h160);
        top.insert(unrelated_pq_key.clone(), Value::String("0x01".into()));
        top.insert(unrelated_h160_key.clone(), Value::String("0x01".into()));

        patch_raw_spec(&mut spec, &["Alice"]).expect("patch frozen spec");
        let top = spec
            .pointer("/genesis/raw/top")
            .and_then(Value::as_object)
            .expect("top");

        // EcFrozen stays set on frozen clones.
        assert_eq!(
            decode_top_hex(top, &storage_key("PqKeys", "EcFrozen")),
            Some(vec![1u8])
        );

        // Alice receives a valid deterministic ML-DSA-65 PqKeyOf binding.
        let pq_key_raw =
            decode_top_hex(top, &blake2_128_concat_key("PqKeys", "PqKeyOf", &alice_id))
                .expect("Alice must have PqKeyOf binding on frozen clone");
        let bound = pallet_pq_keys::BoundPqKey::<sp_runtime::traits::ConstU32<1952>>::decode_all(
            &mut pq_key_raw.as_slice(),
        )
        .expect("decode BoundPqKey");
        assert_eq!(bound.scheme, pallet_pq_keys::PqScheme::MlDsa65);
        let expected_seed = dev_sudo_pq_seed("Alice").expect("derive Alice dev PQ seed");
        // Must match `bittensor_core::derive_substrate_suri_pq_seed(DEV_PHRASE, None, "//Alice", 0)`.
        assert_eq!(
            hex::encode(expected_seed),
            "cd75635ce32cb5f2feb524f194af26f242192bedf9ac06816a6d200e431adf4d"
        );
        assert_eq!(
            bound.public.as_slice(),
            pallet_pq_keys::ml_dsa_65_public_from_seed(&expected_seed).as_slice()
        );
        let sig = pallet_pq_keys::sign_ml_dsa_65(
            &expected_seed,
            b"frozen-clone-sudo",
            pallet_pq_keys::PQ_TRANSACTION_CONTEXT,
            &[7u8; 32],
        )
        .expect("sign with dev sudo PQ seed");
        assert!(pallet_pq_keys::verify_pq_signature(
            pallet_pq_keys::PqScheme::MlDsa65,
            bound.public.as_slice(),
            &sig,
            b"frozen-clone-sudo",
        ));

        // Alice's System::Account carries sufficients == 1 matching PqKeys::bind.
        let account_raw =
            decode_top_hex(top, &blake2_128_concat_key("System", "Account", &alice_id))
                .expect("Alice account");
        let info = frame_system::AccountInfo::<u32, pallet_balances::AccountData<u64>>::decode_all(
            &mut account_raw.as_slice(),
        )
        .expect("decode AccountInfo");
        assert_eq!(info.sufficients, 1);

        // Conflicting bindings on Alice were cleared; unrelated accounts stay untouched.
        assert!(!top.contains_key(&blake2_128_concat_key(
            "PqKeys",
            "PqCommitmentOf",
            &alice_id
        )));
        assert!(!top.contains_key(&blake2_128_concat_key("PqKeys", "PqKeyOfH160", &alice_h160)));
        assert!(!top.contains_key(&blake2_128_concat_key(
            "HashedAccounts",
            "Accounts",
            &alice_id
        )));
        assert!(!top.contains_key(&blake2_128_concat_key(
            "HashedAccounts",
            "EvmAliases",
            alice_alias
        )));
        assert!(top.contains_key(&unrelated_pq_key));
        assert!(top.contains_key(&unrelated_h160_key));
    }

    #[test]
    fn patch_raw_spec_keeps_classical_sudo_on_unfrozen_chain() {
        let mut spec = make_minimal_spec();
        let alice_id =
            crate::chain_spec::get_account_id_from_seed::<sp_core::sr25519::Public>("Alice")
                .encode();
        patch_raw_spec(&mut spec, &["Alice"]).expect("patch unfrozen spec");
        let top = spec
            .pointer("/genesis/raw/top")
            .and_then(Value::as_object)
            .expect("top");
        assert!(!top.contains_key(&storage_key("PqKeys", "EcFrozen")));
        assert!(!top.contains_key(&blake2_128_concat_key("PqKeys", "PqKeyOf", &alice_id)));
    }
}
