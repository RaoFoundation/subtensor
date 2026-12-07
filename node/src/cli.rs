use crate::{
    client::{FullBackend, FullClient},
    consensus::{AuraConsensus, BabeConsensus},
    ethereum::{EthConfiguration, FrontierBackend},
    service::new_chain_ops,
};
use node_subtensor_runtime::opaque::Block;
use sc_cli::RunCmd;
use sc_consensus::BasicQueue;
use sc_service::{Configuration, TaskManager};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, clap::Parser)]
pub struct Cli {
    #[command(subcommand)]
    pub subcommand: Option<Subcommand>,

    #[clap(flatten)]
    pub run: RunCmd,

    /// Choose sealing method: manual, instant, or interval=<ms>.
    #[arg(long)]
    pub sealing: Option<Sealing>,

    /// Whether to try Aura or Babe consensus on first start.
    ///
    /// After starting, the consensus used by the node will automatically
    /// switch to whatever is required to continue validating / syncing.
    ///
    /// TODO: Remove this after the Babe transition has settled.
    #[arg(long, value_enum, ignore_case = true, default_value_t=SupportedConsensusMechanism::default())]
    pub initial_consensus: SupportedConsensusMechanism,

    #[command(flatten)]
    pub eth: EthConfiguration,

    /// Control historical gap-backfill during initial/catch-up sync.
    ///
    /// `keep` preserves complete history (default for normal node runs).
    /// `skip` is faster/lighter but historical block data may be incomplete.
    /// For `build-patched-spec`, the implicit default is `skip` unless this flag is explicitly set.
    #[arg(long, value_enum, default_value_t = HistoryBackfill::Keep)]
    pub history_backfill: HistoryBackfill,

    /// Expose `grandpa_genWarpSyncCheckpoint` for generating a trusted warp-sync checkpoint.
    ///
    /// The response is compact but requires retained GRANDPA transition history. Public endpoints
    /// should apply their normal RPC rate limits.
    #[arg(long, default_value_t = false)]
    pub enable_warp_sync_checkpoint_rpc: bool,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, clap::Subcommand)]
pub enum Subcommand {
    // Key management cli utilities (supports all 11 Bittensor key types in `key insert`)
    #[command(subcommand)]
    Key(KeySubcommand),

    // Build a chain specification.
    BuildSpec(sc_cli::BuildSpecCmd),

    // Validate blocks.
    CheckBlock(sc_cli::CheckBlockCmd),

    // Export blocks.
    ExportBlocks(sc_cli::ExportBlocksCmd),

    // Export the state of a given block into a chain spec.
    ExportState(sc_cli::ExportStateCmd),

    // Import blocks.
    ImportBlocks(sc_cli::ImportBlocksCmd),

    // Remove the whole chain.
    PurgeChain(sc_cli::PurgeChainCmd),

    // Revert the chain to a previous state.
    Revert(sc_cli::RevertCmd),

    // Sub-commands concerned with benchmarking.
    #[cfg(feature = "runtime-benchmarks")]
    #[command(subcommand)]
    Benchmark(frame_benchmarking_cli::BenchmarkCmd),

    // Db meta columns information.
    ChainInfo(sc_cli::ChainInfoCmd),

    // Build a patched test chainspec from synced network state.
    #[command(name = "build-patched-spec")]
    CloneState(CloneStateCmd),
}

/// Build a patched clone chainspec by syncing state, exporting raw state, and applying test patch.
#[derive(Debug, Clone, clap::Args)]
pub struct CloneStateCmd {
    /// Chain spec identifier or path (same semantics as `--chain`).
    #[arg(long, value_name = "CHAIN")]
    pub chain: String,

    /// Base path used for syncing and state export.
    #[arg(long, value_name = "PATH")]
    pub base_path: PathBuf,

    /// Output file path for the final patched chainspec JSON.
    #[arg(long, value_name = "FILE")]
    pub output: PathBuf,

    /// Sync mode for the temporary sync node.
    #[arg(long, value_enum, default_value_t = sc_cli::SyncMode::Warp)]
    pub sync: sc_cli::SyncMode,

    /// Database backend for the temporary sync/export node.
    #[arg(long, value_enum, default_value_t = sc_cli::Database::ParityDb)]
    pub database: sc_cli::Database,

    /// RPC port used by the temporary sync node.
    #[arg(long, default_value_t = 9966)]
    pub rpc_port: u16,

    /// P2P port used by the temporary sync node.
    #[arg(long, default_value_t = 30466)]
    pub port: u16,

    /// Maximum outbound peers for the temporary sync node. Clone jobs run
    /// behind NAT and receive no inbound connections, so every peer is one
    /// this node dials; warp proofs come only from peers on a compatible
    /// release, and more outbound slots raise the chance of reaching one.
    #[arg(long, default_value_t = 150)]
    pub out_peers: u32,

    /// Maximum time to wait for sync completion.
    #[arg(long, default_value_t = 7200)]
    pub sync_timeout_sec: u64,

    /// Accept sync completion when current is within this many blocks of highest.
    #[arg(long, default_value_t = 8)]
    pub sync_lag_blocks: u64,

    /// Optional bootnodes for the sync step. Repeatable.
    #[arg(long, value_name = "BOOTNODE")]
    pub bootnodes: Vec<String>,

    /// Include Alice in patched validator authorities (default if no validator flags are passed;
    /// Sudo is assigned to the first selected validator in Alice->Bob->Charlie order).
    #[arg(long, default_value_t = false)]
    pub alice: bool,

    /// Include Bob in patched validator authorities (if any validator flag is set, only selected
    /// validators are used; Sudo is assigned to the first selected validator in Alice->Bob->Charlie
    /// order).
    #[arg(long, default_value_t = false)]
    pub bob: bool,

    /// Include Charlie in patched validator authorities (if any validator flag is set, only
    /// selected validators are used; Sudo is assigned to the first selected validator in
    /// Alice->Bob->Charlie order).
    #[arg(long, default_value_t = false)]
    pub charlie: bool,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum, Default)]
pub enum HistoryBackfill {
    #[default]
    Keep,
    Skip,
}

impl AsRef<str> for HistoryBackfill {
    fn as_ref(&self) -> &str {
        match self {
            HistoryBackfill::Keep => "keep",
            HistoryBackfill::Skip => "skip",
        }
    }
}

impl fmt::Display for HistoryBackfill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Available Sealing methods.
#[derive(Copy, Clone, Debug, Default)]
pub enum Sealing {
    /// Seal using rpc method.
    #[default]
    Manual,
    /// Seal when transaction is executed.
    Instant,
    /// Seal on a fixed timer interval.  Value is the period in milliseconds.
    Interval(u64),
}

impl std::str::FromStr for Sealing {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "manual" => Ok(Sealing::Manual),
            "instant" => Ok(Sealing::Instant),
            s => s
                .parse::<u64>()
                .map(Sealing::Interval)
                .map_err(|_| format!(
                    "unknown sealing mode '{s}': expected 'manual', 'instant', or a number of milliseconds"
                )),
        }
    }
}

/// Supported consensus mechanisms.
#[derive(Copy, Clone, Debug, Default, clap::ValueEnum)]
pub enum SupportedConsensusMechanism {
    // Babe
    Babe,
    /// Aura
    #[default]
    Aura,
}

// Convinience methods for static dispatch of different service methods with
// different consensus mechanisms.
impl SupportedConsensusMechanism {
    pub fn new_chain_ops(
        &self,
        config: &mut Configuration,
        eth_config: &EthConfiguration,
        skip_history_backfill: bool,
    ) -> Result<
        (
            Arc<FullClient>,
            Arc<FullBackend>,
            BasicQueue<Block>,
            TaskManager,
            FrontierBackend,
        ),
        sc_service::Error,
    > {
        match self {
            SupportedConsensusMechanism::Aura => {
                new_chain_ops::<AuraConsensus>(config, eth_config, skip_history_backfill)
            }
            SupportedConsensusMechanism::Babe => {
                new_chain_ops::<BabeConsensus>(config, eth_config, skip_history_backfill)
            }
        }
    }
}

#[derive(Debug, clap::Parser)]
struct UpstreamKeyCli {
    #[command(subcommand)]
    cmd: sc_cli::KeySubcommand,
}

#[derive(Debug, clap::Args)]
pub struct GenerateNodeKeyArgs {
    /// Arguments forwarded verbatim to Substrate's `key generate-node-key`.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

/// Key utilities for the CLI, extending `key insert` to support all 11 Bittensor key types
/// through the unified [`crate::pq_keystore::PqKeystore`].
#[derive(Debug, clap::Subcommand)]
pub enum KeySubcommand {
    /// Generate a random node key, write it to a file or stdout and write the
    /// corresponding peer-id to stderr
    GenerateNodeKey(GenerateNodeKeyArgs),

    /// Generate a random account
    Generate(sc_cli::GenerateCmd),

    /// Gets a public key and a SS58 address from the provided Secret URI
    Inspect(sc_cli::InspectKeyCmd),

    /// Load a node key from a file or stdin and print the corresponding peer-id
    InspectNodeKey(sc_cli::InspectNodeKeyCmd),

    /// Insert a key into the node keystore (supports all 11 Bittensor key types).
    Insert(InsertKeyCmd),
}

impl KeySubcommand {
    pub fn run<C: sc_cli::SubstrateCli>(&self, cli: &C) -> sc_cli::Result<()> {
        use clap::Parser as _;
        match self {
            KeySubcommand::GenerateNodeKey(fwd) => {
                let mut argv = vec!["key".to_string(), "generate-node-key".to_string()];
                argv.extend(fwd.args.iter().cloned());
                let parsed = UpstreamKeyCli::try_parse_from(argv)
                    .map_err(|e| sc_cli::Error::Input(e.to_string()))?;
                parsed.cmd.run(cli)
            }
            KeySubcommand::Generate(cmd) => cmd.run(),
            KeySubcommand::Inspect(cmd) => cmd.run(),
            KeySubcommand::InspectNodeKey(cmd) => cmd.run(),
            KeySubcommand::Insert(cmd) => cmd.run(cli),
        }
    }
}

/// Unified `key insert` command supporting all 11 Bittensor key types (classical Sr25519/Ed25519/
/// ECDSA, fixed ML-DSA-65/Falcon-512/Falcon-1024, and rotating Sr25519/Ed25519/ML-DSA-65/
/// Falcon-512/Falcon-1024) from standard wallet mnemonics, 32-byte hex seeds, dev SURIs, or
/// unencrypted Bittensor JSON wallet files.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "insert",
    about = "Insert a key into the keystore of a node (all 11 Bittensor key types)."
)]
pub struct InsertKeyCmd {
    /// The secret key URI (BIP39 mnemonic, 0x hex seed, dev //SURI, or path to a URI / Bittensor
    /// JSON keyfile). If omitted, prompts interactively.
    #[arg(long)]
    pub suri: Option<String>,

    /// Key type, examples: "aura", "gran", or "imon".
    #[arg(long)]
    pub key_type: String,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub shared_params: sc_cli::SharedParams,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub keystore_params: sc_cli::KeystoreParams,

    /// Key scheme (all 11 Bittensor types: sr25519, ed25519, ecdsa, mldsa65, falcon512,
    /// falcon1024, rotating-sr25519, rotating-ed25519, rotating-mldsa65, rotating-falcon512,
    /// rotating-falcon1024). Optional when `--suri` is a Bittensor JSON wallet file.
    #[arg(long, value_name = "SCHEME")]
    pub scheme: Option<String>,

    /// Active key generation for rotating accounts (defaults to 0).
    #[arg(long, default_value_t = 0)]
    pub generation: u64,

    /// Derive an on-curve fixed PQ key instead of the default off-curve key.
    #[arg(long, default_value_t = false)]
    pub on_curve: bool,
}

fn profile_from_wallet_crypto_type(
    code: u64,
) -> Option<subtensor_pq_consensus::ConsensusKeyProfile> {
    use subtensor_pq_consensus::ConsensusKeyProfile as P;
    match code {
        0 => Some(P::ClassicalEd25519),
        1 => Some(P::ClassicalSr25519),
        2 => Some(P::ClassicalEcdsa),
        4 => Some(P::RotatingSr25519),
        6 => Some(P::RotatingEd25519),
        7 => Some(P::RotatingMlDsa65),
        8 => Some(P::FixedMlDsa65),
        9 => Some(P::FixedFalcon512),
        10 => Some(P::RotatingFalcon512),
        11 => Some(P::FixedFalcon1024),
        12 => Some(P::RotatingFalcon1024),
        _ => None,
    }
}

fn parse_insert_scheme(
    raw: &str,
) -> Result<subtensor_pq_consensus::ConsensusKeyProfile, sc_cli::Error> {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    let alias = match normalized.as_str() {
        "rotatingsr25519" | "hashedsr25519" => "rotating-sr25519",
        "rotatinged25519" | "hasheded25519" => "rotating-ed25519",
        "rotatingmldsa65" | "hashedmldsa65" => "rotating-mldsa65",
        "fixedmldsa65" => "mldsa65",
        "rotatingfalcon512" | "hashedfalcon512" => "rotating-falcon512",
        "fixedfalcon512" => "falcon512",
        "rotatingfalcon1024" | "hashedfalcon1024" => "rotating-falcon1024",
        "fixedfalcon1024" => "falcon1024",
        other => other,
    };
    subtensor_pq_consensus::ConsensusKeyProfile::from_name(alias)
        .ok_or_else(|| sc_cli::Error::Input(format!("unsupported key scheme '{raw}'")))
}

impl InsertKeyCmd {
    pub fn run<C: sc_cli::SubstrateCli>(&self, cli: &C) -> sc_cli::Result<()> {
        let raw_suri = sc_cli::utils::read_uri(self.suri.as_ref())?;
        let trimmed = raw_suri.trim();

        // If `--suri` pointed to an unencrypted Bittensor JSON wallet file, extract its secret
        // and optional scheme/curve metadata transparently so operators pass any wallet identically.
        let mut inferred_profile = None;
        let mut inferred_off_curve = !self.on_curve;
        let effective_suri = if trimmed.starts_with('{')
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
            && val.is_object()
        {
            if let Some(code) = val.get("cryptoType").and_then(|v| v.as_u64()) {
                inferred_profile = profile_from_wallet_crypto_type(code);
            }
            if !self.on_curve
                && let Some(oc) = val.get("offCurve").and_then(|v| v.as_bool())
            {
                inferred_off_curve = oc;
            }
            val.get("secretPhrase")
                .or_else(|| val.get("secretSeed"))
                .or_else(|| val.get("privateKey"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    sc_cli::Error::Input(
                        "wallet JSON file has no usable secretPhrase/secretSeed/privateKey".into(),
                    )
                })?
                .to_string()
        } else {
            trimmed.to_string()
        };

        let profile = match &self.scheme {
            Some(s) => parse_insert_scheme(s)?,
            None => inferred_profile.ok_or_else(|| {
                sc_cli::Error::Input(
                    "missing --scheme (required unless --suri is a Bittensor JSON wallet file)"
                        .into(),
                )
            })?,
        };

        let key_type = sp_core::crypto::KeyTypeId::try_from(self.key_type.as_str())
            .map_err(|_| sc_cli::Error::KeyTypeInvalid)?;
        let base_path = self.shared_params.base_path()?.unwrap_or_else(|| {
            sc_service::config::BasePath::from_project("", "", &C::executable_name())
        });
        let chain_id = self.shared_params.chain_id(self.shared_params.is_dev());
        let chain_spec = cli.load_spec(&chain_id)?;
        let config_dir = base_path.config_dir(chain_spec.id());

        match self.keystore_params.keystore_config(&config_dir)? {
            sc_service::config::KeystoreConfig::Path { path, password } => {
                let local: sp_keystore::KeystorePtr =
                    sc_keystore::LocalKeystore::open(path.clone(), password.clone())?.into();
                let pq_keystore =
                    crate::pq_keystore::PqKeystore::new_with_safety_check_and_password(
                        local,
                        Some(&path),
                        password,
                        None,
                    )
                    .map_err(|e| sc_cli::Error::Input(format!("failed to open keystore: {e}")))?;
                pq_keystore
                    .insert_wallet_key(
                        key_type,
                        profile,
                        &effective_suri,
                        self.generation,
                        inferred_off_curve,
                    )
                    .map_err(|e| sc_cli::Error::Input(format!("failed to insert key: {e}")))?;
                Ok(())
            }
            sc_service::config::KeystoreConfig::InMemory => Err(sc_cli::Error::Input(
                "in-memory keystore is not supported for `key insert`".into(),
            )),
        }
    }
}
