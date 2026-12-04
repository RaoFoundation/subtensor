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
    // Key management cli utilities (classical Sr25519/Ed25519/Ecdsa and all 8 PQ/rotating profiles)
    #[command(subcommand)]
    Key(UnifiedKeySubcommand),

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

/// Unified cryptography scheme covering classical Substrate keys and all 8 Bittensor
/// post-quantum / rotating consensus validator key profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum UnifiedScheme {
    /// Classical Sr25519 (default for Aura).
    #[default]
    #[value(name = "Sr25519", alias = "sr25519")]
    Sr25519,
    /// Classical Ed25519 (default for GRANDPA).
    #[value(name = "Ed25519", alias = "ed25519")]
    Ed25519,
    /// Classical ECDSA.
    #[value(name = "Ecdsa", alias = "ecdsa")]
    Ecdsa,
    /// Rotating classical Sr25519 (profile 1).
    #[value(name = "rotating-sr25519", alias = "1")]
    RotatingSr25519,
    /// Rotating classical Ed25519 (profile 3).
    #[value(name = "rotating-ed25519", alias = "3")]
    RotatingEd25519,
    /// Rotating ML-DSA-65 (profile 4).
    #[value(name = "rotating-mldsa65", alias = "rotating-ml-dsa-65", alias = "4")]
    RotatingMlDsa65,
    /// Fixed ML-DSA-65 (profile 5; works statelessly in Aura and GRANDPA without registration).
    #[value(
        name = "fixed-mldsa65",
        alias = "fixed-ml-dsa-65",
        alias = "mldsa65",
        alias = "ml-dsa-65",
        alias = "5"
    )]
    FixedMlDsa65,
    /// Rotating Falcon-512 (profile 6).
    #[value(
        name = "rotating-falcon512",
        alias = "rotating-falcon-512",
        alias = "6"
    )]
    RotatingFalcon512,
    /// Fixed Falcon-512 (profile 7; works statelessly in Aura and GRANDPA without registration).
    #[value(
        name = "fixed-falcon512",
        alias = "fixed-falcon-512",
        alias = "falcon512",
        alias = "falcon-512",
        alias = "7"
    )]
    FixedFalcon512,
    /// Rotating Falcon-1024 (profile 8).
    #[value(
        name = "rotating-falcon1024",
        alias = "rotating-falcon-1024",
        alias = "8"
    )]
    RotatingFalcon1024,
    /// Fixed Falcon-1024 (profile 9; works statelessly in Aura and GRANDPA without registration).
    #[value(
        name = "fixed-falcon1024",
        alias = "fixed-falcon-1024",
        alias = "falcon1024",
        alias = "falcon-1024",
        alias = "9"
    )]
    FixedFalcon1024,
}

/// Unified `node-subtensor key` subcommand supporting classical and PQ/rotating consensus keys.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, clap::Subcommand)]
pub enum UnifiedKeySubcommand {
    /// Generate a random node key, write it to a file or stdout and write the
    /// corresponding peer-id to stderr.
    #[command(name = "generate-node-key")]
    GenerateNodeKey(GenerateNodeKeyForwardCmd),

    /// Generate a random classical key or standalone off-curve PQ/rotating consensus session key.
    Generate(UnifiedGenerateKeyCmd),

    /// Offline one-way derivation of a role-specific PQ/rotating consensus session credential
    /// tied to a separate controller wallet (keeps controller/spending master seeds off validator
    /// hosts).
    #[command(name = "derive-session")]
    DeriveSession(DeriveConsensusSessionCmd),

    /// Inspect a secret URI, PQ session credential URI, or public key / authority ID.
    Inspect(UnifiedInspectKeyCmd),

    /// Load a node key from a file or stdin and print the corresponding peer-id.
    InspectNodeKey(sc_cli::InspectNodeKeyCmd),

    /// Insert a classical key or role-scoped PQ/rotating consensus session credential
    /// (`pqsession:v1:...`) into the node's keystore.
    Insert(UnifiedInsertKeyCmd),
}

/// Pass-through arguments forwarded verbatim to `sc_cli::KeySubcommand::GenerateNodeKey`.
#[derive(Debug, Clone, clap::Args)]
pub struct GenerateNodeKeyForwardCmd {
    /// Arguments passed directly to upstream `generate-node-key`.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

/// Unified `key insert` command (identical flags to upstream Substrate plus all 8 PQ/rotating
/// profiles using role-scoped `pqsession:v1:...` session credentials).
#[derive(Debug, Clone, clap::Args)]
pub struct UnifiedInsertKeyCmd {
    /// For classical keys: BIP39 mnemonic, 0x-hex seed, dev SURI, or path to file.
    /// For PQ/rotating consensus keys: role-scoped `pqsession:v1:...` session credential URI
    /// (produced by `key derive-session` or `key generate`; raw spending-wallet mnemonics and
    /// master seeds are rejected). If not given, you will be prompted for the URI.
    #[arg(long)]
    pub suri: Option<String>,

    /// Key type: `"aura"` or `"gran"` (plus any 4-byte Substrate key type for classical keys).
    #[arg(long)]
    pub key_type: String,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub shared_params: sc_cli::SharedParams,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub keystore_params: sc_cli::KeystoreParams,

    /// Cryptography scheme (`Sr25519`, `Ed25519`, `Ecdsa`, or any of the 8 PQ/rotating profiles).
    #[arg(long, value_name = "SCHEME", value_enum, ignore_case = true)]
    pub scheme: UnifiedScheme,
}

/// Offline one-way derivation of a role-specific PQ/rotating consensus session credential
/// (`pqsession:v1:...`) bound to a separate controller wallet identity.
#[derive(Debug, Clone, clap::Args)]
pub struct DeriveConsensusSessionCmd {
    /// Controller wallet secret URI (BIP39 mnemonic, 0x-hex seed, dev SURI, or path to file).
    /// Runs strictly offline: only the one-way derived role-specific `pqsession:v1:...` credential
    /// is emitted for validator-host insertion; the controller master seed is never written to disk.
    #[arg(long)]
    pub suri: Option<String>,

    /// Target consensus role (`aura` or `gran`).
    #[arg(long)]
    pub key_type: String,

    /// Separate controller account ID (SS58 or 0x-prefixed 32-byte hex). If omitted, derived from
    /// `--suri` using `--controller-scheme` (which defaults to `--scheme`).
    #[arg(long)]
    pub controller: Option<String>,

    /// Wallet scheme used to derive `--controller` from `--suri` when `--controller` is omitted.
    #[arg(long, value_name = "SCHEME", value_enum, ignore_case = true)]
    pub controller_scheme: Option<UnifiedScheme>,

    /// Deterministic session rotation index (increment to derive a fresh consensus keypair).
    #[arg(long, default_value_t = 0)]
    pub session_index: u32,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub keystore_params: sc_cli::KeystoreParams,

    /// Consensus key profile (any of the 8 existing PQ/rotating Bittensor wallet profiles).
    #[arg(long, value_name = "SCHEME", value_enum, ignore_case = true)]
    pub scheme: UnifiedScheme,
}

/// Unified `key generate` command supporting classical and standalone PQ/rotating session keys.
#[derive(Debug, Clone, clap::Args)]
pub struct UnifiedGenerateKeyCmd {
    /// Number of words in the generated phrase (classical schemes only: 12, 15, 18, 21, or 24).
    #[arg(short = 'w', long, value_name = "WORDS")]
    pub words: Option<usize>,

    /// Consensus key type (`aura` or `gran`) when generating a PQ/rotating consensus session key.
    #[arg(long)]
    pub key_type: Option<String>,

    /// Optional separate controller account ID (SS58 or 0x-prefixed 32-byte hex) to bind into
    /// the generated role-scoped `pqsession:v1:...` credential.
    #[arg(long)]
    pub controller: Option<String>,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub keystore_params: sc_cli::KeystoreParams,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub network_scheme: sc_cli::NetworkSchemeFlag,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub output_scheme: sc_cli::OutputTypeFlag,

    /// Cryptography scheme (`Sr25519`, `Ed25519`, `Ecdsa`, or any of the 8 PQ/rotating profiles).
    #[arg(long, value_name = "SCHEME", value_enum, ignore_case = true, default_value_t = UnifiedScheme::Sr25519)]
    pub scheme: UnifiedScheme,
}

/// Unified `key inspect` command supporting classical and PQ/rotating consensus keys.
#[derive(Debug, Clone, clap::Args)]
pub struct UnifiedInspectKeyCmd {
    /// Secret URI, BIP39 mnemonic, raw hex seed, SS58 address, or hex public key / authority ID.
    pub uri: Option<String>,

    /// Treat `uri` as a hex-encoded public key / authority ID.
    #[arg(long)]
    pub public: bool,

    /// Optional consensus key type (`aura` or `gran`) when inspecting a PQ/rotating key.
    /// If omitted for a PQ/rotating scheme, prints both Aura and GRANDPA public bundles.
    #[arg(long)]
    pub key_type: Option<String>,

    /// Key generation index to inspect for rotating PQ/rotating profiles (default 0).
    #[arg(long, default_value_t = 0)]
    pub generation: u64,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub keystore_params: sc_cli::KeystoreParams,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub network_scheme: sc_cli::NetworkSchemeFlag,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub output_scheme: sc_cli::OutputTypeFlag,

    /// Cryptography scheme (`Sr25519`, `Ed25519`, `Ecdsa`, or any of the 8 PQ/rotating profiles).
    #[arg(long, value_name = "SCHEME", value_enum, ignore_case = true, default_value_t = UnifiedScheme::Sr25519)]
    pub scheme: UnifiedScheme,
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
