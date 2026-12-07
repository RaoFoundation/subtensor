//! Service and ServiceFactory implementation. Specialized wrapper over substrate service.

mod grandpa_warp_sync;
mod warp_sync_checkpoint;

use crate::consensus::ConsensusMechanism;
use futures::{FutureExt, StreamExt as _, channel::mpsc};
use node_subtensor_runtime::{GrandpaId, RuntimeApi, TransactionConverter, opaque::Block};
use sc_chain_spec::ChainType;
use sc_client_api::{Backend as BackendT, BlockBackend};
use sc_consensus::{BasicQueue, BoxBlockImport};
use sc_consensus_grandpa::BlockNumberOps;
use sc_consensus_slots::BackoffAuthoringOnFinalizedHeadLagging;
use sc_consensus_slots::SlotProportion;
use sc_keystore::LocalKeystore;
use sc_network::config::SyncMode;
use sc_network_sync::strategy::warp::{WarpSyncConfig, WarpSyncProvider};
use sc_service::{Configuration, PartialComponents, TaskManager, error::Error as ServiceError};
use sc_telemetry::{Telemetry, TelemetryHandle, TelemetryWorker, log};
use sc_transaction_pool::TransactionPoolHandle;
use sc_transaction_pool_api::OffchainTransactionPoolFactory;
use sc_transaction_pool_api::TransactionPool as _;
use sp_core::H256;
use sp_core::crypto::KeyTypeId;
use sp_keystore::Keystore;
use sp_runtime::key_types;
use sp_runtime::traits::{Block as BlockT, NumberFor};
use stc_shield::{self, MemoryShieldKeystore};
use std::collections::HashSet;
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::{sync::Arc, time::Duration};
use stp_shield::ShieldKeystorePtr;
use substrate_prometheus_endpoint::Registry;

use crate::cli::Sealing;
use crate::client::{FullBackend, FullClient, HostFunctions, RuntimeExecutor};
use crate::ethereum::{
    BackendType, EthConfiguration, FrontierBackend, FrontierPartialComponents, StorageOverride,
    StorageOverrideHandler, db_config_dir, new_frontier_partial, spawn_frontier_tasks,
};

const LOG_TARGET: &str = "node-service";

/// The minimum period of blocks on which justifications will be
/// imported and generated.
const GRANDPA_JUSTIFICATION_PERIOD: u32 = 512;

pub type FullSelectChain = sc_consensus::LongestChain<FullBackend, Block>;
pub type GrandpaBlockImport = sc_consensus_grandpa::GrandpaBlockImport<
    FullBackend,
    Block,
    FullClient,
    FullSelectChain,
    GrandpaId,
>;
type GrandpaLinkHalf =
    sc_consensus_grandpa::LinkHalf<Block, FullClient, FullSelectChain, GrandpaId>;

fn warp_sync_provider(
    genesis_hash: H256,
    chain_type: sc_chain_spec::ChainType,
    backend: Arc<FullBackend>,
    authority_set: sc_consensus_grandpa::SharedAuthoritySet<H256, NumberFor<Block>, GrandpaId>,
    trusted_checkpoint: Option<sc_consensus_grandpa::AuthoritySetHardFork<Block, GrandpaId>>,
) -> WarpSyncConfig<Block> {
    let warp_sync_config = grandpa_warp_sync::config(genesis_hash, chain_type);
    log::warn!("{}", warp_sync_config.log_message());
    let initial_set_id = warp_sync_config.one_time_initial_set_id(trusted_checkpoint.is_some());
    let inner =
        sc_consensus_grandpa::warp_proof::NetworkProvider::<Block, FullBackend, GrandpaId>::new(
            backend,
            authority_set,
            warp_sync_config.into_hard_forks(trusted_checkpoint),
        );
    let provider: Arc<dyn WarpSyncProvider<Block>> = match initial_set_id {
        Some(initial_set_id) => Arc::new(grandpa_warp_sync::InitialSetIdProvider::new(
            inner,
            initial_set_id,
        )),
        None => Arc::new(inner),
    };

    WarpSyncConfig::WithProvider(provider)
}
#[allow(clippy::upper_case_acronyms)]
pub type BIQ<'a> = Box<
    dyn FnOnce(
            Arc<FullClient>,
            Arc<FullBackend>,
            &Configuration,
            &EthConfiguration,
            &TaskManager,
            Option<TelemetryHandle>,
            GrandpaBlockImport,
            Arc<TransactionPoolHandle<Block, FullClient>>,
        ) -> Result<(BasicQueue<Block>, BoxBlockImport<Block>), sc_service::Error>
        + 'a,
>;

#[allow(clippy::expect_used)]
pub fn new_partial(
    config: &Configuration,
    eth_config: &EthConfiguration,
    build_import_queue: BIQ,
) -> Result<
    PartialComponents<
        FullClient,
        FullBackend,
        FullSelectChain,
        BasicQueue<Block>,
        TransactionPoolHandle<Block, FullClient>,
        (
            Option<Telemetry>,
            BoxBlockImport<Block>,
            GrandpaLinkHalf,
            FrontierBackend,
            Arc<dyn StorageOverride<Block>>,
        ),
    >,
    ServiceError,
> {
    let telemetry = config
        .telemetry_endpoints
        .clone()
        .filter(|x| !x.is_empty())
        .map(|endpoints| -> Result<_, sc_telemetry::Error> {
            let worker = TelemetryWorker::new(16)?;
            let telemetry = worker.handle().new_telemetry(endpoints);
            Ok((worker, telemetry))
        })
        .transpose()?;

    let executor = sc_service::new_wasm_executor::<HostFunctions>(&config.executor);
    let (client, backend, keystore_container, task_manager) =
        sc_service::new_full_parts::<Block, RuntimeApi, RuntimeExecutor>(
            config,
            telemetry.as_ref().map(|(_, telemetry)| telemetry.handle()),
            executor,
        )?;

    // Prepare keystore for authoring Babe blocks.
    copy_keys(
        &keystore_container.local_keystore(),
        key_types::AURA,
        key_types::BABE,
    )?;

    let client = Arc::new(client);

    let telemetry = telemetry.map(|(worker, telemetry)| {
        task_manager
            .spawn_handle()
            .spawn("telemetry", None, worker.run());
        telemetry
    });

    let select_chain = sc_consensus::LongestChain::new(backend.clone());

    let skip_block_justifications = if config.chain_spec.chain_type() == ChainType::Live {
        // Mainnet patch
        let hash_5614869 =
            H256::from_str("0xb49f8cd2a49b51a493fc55a8c9524ba08c3aa6b702f20af02878c1ec68e3ff5f")
                .expect("Invalid hash string.");
        let hash_5614888 =
            H256::from_str("0x04c71efb77060bfacfb49cd61826d594148ccda2ee23d66c7db819b16b55911c")
                .expect("Invalid hash string.");

        Some(HashSet::from([hash_5614869, hash_5614888]))
    } else {
        // Testnet patch
        let hash_4589660 =
            H256::from_str("0x819a5e54ffa2d267d469c6da44de5e8819b1aad1717a1389c959eab4349722ca")
                .expect("Invalid hash string.");

        Some(HashSet::from([hash_4589660]))
    };

    log::warn!(
        "Grandpa block import patch enabled. Chain type = {:?}. Skip justifications for blocks = {skip_block_justifications:?}",
        config.chain_spec.chain_type()
    );

    let (grandpa_block_import, grandpa_link) =
        sc_consensus_grandpa::block_import_generic::<_, _, _, _, GrandpaId>(
            client.clone(),
            GRANDPA_JUSTIFICATION_PERIOD,
            &client,
            select_chain.clone(),
            telemetry.as_ref().map(|x| x.handle()),
            skip_block_justifications,
        )?;

    let storage_override = Arc::new(StorageOverrideHandler::<_, _, _>::new(client.clone()));
    let frontier_backend = match eth_config.frontier_backend_type {
        BackendType::KeyValue => FrontierBackend::KeyValue(Arc::new(fc_db::kv::Backend::open(
            Arc::clone(&client),
            &config.database,
            &db_config_dir(config),
        )?)),
        BackendType::Sql => {
            let db_path = db_config_dir(config).join("sql");
            std::fs::create_dir_all(&db_path).expect("failed creating sql db directory");
            let backend = futures::executor::block_on(fc_db::sql::Backend::new(
                fc_db::sql::BackendConfig::Sqlite(fc_db::sql::SqliteBackendConfig {
                    path: Path::new("sqlite:///")
                        .join(db_path)
                        .join("frontier.db3")
                        .to_str()
                        .unwrap_or(""),
                    create_if_missing: true,
                    thread_count: eth_config.frontier_sql_backend_thread_count,
                    cache_size: eth_config.frontier_sql_backend_cache_size,
                }),
                eth_config.frontier_sql_backend_pool_size,
                std::num::NonZeroU32::new(eth_config.frontier_sql_backend_num_ops_timeout),
                storage_override.clone(),
            ))
            .unwrap_or_else(|err| panic!("failed creating sql backend: {err:?}"));
            FrontierBackend::Sql(Arc::new(backend))
        }
    };

    let transaction_pool = Arc::from(
        sc_transaction_pool::Builder::new(
            task_manager.spawn_essential_handle(),
            client.clone(),
            config.role.is_authority().into(),
        )
        .with_options(config.transaction_pool.clone())
        .with_prometheus(config.prometheus_registry())
        .build(),
    );

    let (import_queue, block_import) = build_import_queue(
        client.clone(),
        backend.clone(),
        config,
        eth_config,
        &task_manager,
        telemetry.as_ref().map(|x| x.handle()),
        grandpa_block_import,
        transaction_pool.clone(),
    )?;

    Ok(PartialComponents {
        client,
        backend,
        keystore_container,
        task_manager,
        select_chain,
        import_queue,
        transaction_pool,
        other: (
            telemetry,
            block_import,
            grandpa_link,
            frontier_backend,
            storage_override,
        ),
    })
}

/// Build the import queue for the template runtime (manual seal).
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "runtime-benchmarks")]
pub fn build_manual_seal_import_queue(
    client: Arc<FullClient>,
    _backend: Arc<FullBackend>,
    config: &Configuration,
    _eth_config: &EthConfiguration,
    task_manager: &TaskManager,
    _telemetry: Option<TelemetryHandle>,
    grandpa_block_import: GrandpaBlockImport,
    _transaction_pool_handle: Arc<TransactionPoolHandle<Block, FullClient>>,
) -> Result<(BasicQueue<Block>, BoxBlockImport<Block>), ServiceError> {
    let conditional_block_import =
        crate::conditional_evm_block_import::ConditionalEVMBlockImport::new(
            grandpa_block_import.clone(),
            fc_consensus::FrontierBlockImport::new(grandpa_block_import.clone(), client.clone()),
            false,
        );
    Ok((
        sc_consensus_manual_seal::import_queue(
            Box::new(conditional_block_import.clone()),
            &task_manager.spawn_essential_handle(),
            config.prometheus_registry(),
        ),
        Box::new(conditional_block_import),
    ))
}

/// Builds a new service for a full client.
#[allow(clippy::expect_used)]
pub async fn new_full<NB, CM>(
    mut config: Configuration,
    eth_config: EthConfiguration,
    sealing: Option<Sealing>,
    custom_service_signal: Option<Arc<AtomicBool>>,
    skip_history_backfill: bool,
    enable_warp_sync_checkpoint_rpc: bool,
) -> Result<TaskManager, ServiceError>
where
    NumberFor<Block>: BlockNumberOps,
    NB: sc_network::NetworkBackend<Block, <Block as BlockT>::Hash>,
    CM: ConsensusMechanism,
{
    // Substrate doesn't seem to support fast sync option in our configuration.
    if matches!(config.network.sync_mode, SyncMode::LightState { .. }) {
        log::error!(
            "Supported sync modes: full, warp. Provided: {:?}",
            config.network.sync_mode
        );
        return Err(ServiceError::Other("Unsupported sync mode".to_string()));
    }

    let mut consensus_mechanism = CM::new();
    let build_import_queue = consensus_mechanism.build_biq(skip_history_backfill)?;

    let PartialComponents {
        client,
        backend,
        mut task_manager,
        import_queue,
        keystore_container,
        select_chain,
        transaction_pool,
        other: (mut telemetry, block_import, grandpa_link, frontier_backend, storage_override),
    } = new_partial(&config, &eth_config, build_import_queue)?;

    let (keystore_path, keystore_password) = match &config.keystore {
        sc_service::config::KeystoreConfig::Path { path, password } => {
            (Some(path.as_path()), password.clone())
        }
        sc_service::config::KeystoreConfig::InMemory => (None, None),
    };
    let safety_checker = build_authority_safety_checker(client.clone());
    let pq_keystore: sp_keystore::KeystorePtr =
        crate::pq_keystore::PqKeystore::new_with_safety_check_and_password(
            keystore_container.keystore(),
            keystore_path,
            keystore_password,
            Some(safety_checker),
        )
        .map_err(ServiceError::Other)?;

    let FrontierPartialComponents {
        filter_pool,
        fee_history_cache,
        fee_history_cache_limit,
    } = new_frontier_partial(&eth_config)?;

    let maybe_registry = config.prometheus_config.as_ref().map(|cfg| &cfg.registry);
    let mut net_config = sc_network::config::FullNetworkConfiguration::<_, _, NB>::new(
        &config.network,
        maybe_registry.cloned(),
    );
    let peer_store_handle = net_config.peer_store_handle();
    let metrics = NB::register_notification_metrics(maybe_registry);

    let genesis_hash = client.block_hash(0u32)?.expect("Genesis block exists; qed");
    let grandpa_protocol_name =
        sc_consensus_grandpa::protocol_standard_name(&genesis_hash, &config.chain_spec);

    let (grandpa_protocol_config, grandpa_notification_service) =
        sc_consensus_grandpa::grandpa_peers_set_config::<_, NB>(
            grandpa_protocol_name.clone(),
            metrics.clone(),
            peer_store_handle,
        );

    let warp_sync_config = if sealing.is_some() {
        None
    } else {
        net_config.add_notification_protocol(grandpa_protocol_config);
        let trusted_checkpoint =
            warp_sync_checkpoint::trusted_checkpoint(config.chain_spec.as_ref())?;
        if let Some(checkpoint) = trusted_checkpoint.as_ref() {
            log::info!(
                target: LOG_TARGET,
                "Using trusted GRANDPA authority checkpoint at #{} ({:?}), set ID {}",
                checkpoint.block.1,
                checkpoint.block.0,
                checkpoint.set_id,
            );
        }
        Some(warp_sync_provider(
            genesis_hash,
            config.chain_spec.chain_type(),
            backend.clone(),
            grandpa_link.shared_authority_set().clone(),
            trusted_checkpoint,
        ))
    };

    let (network, system_rpc_tx, tx_handler_controller, sync_service) =
        sc_service::build_network(sc_service::BuildNetworkParams {
            config: &config,
            net_config,
            client: client.clone(),
            transaction_pool: transaction_pool.clone(),
            spawn_handle: task_manager.spawn_handle(),
            import_queue,
            block_announce_validator_builder: None,
            warp_sync_config,
            block_relay: None,
            metrics,
        })?;

    consensus_mechanism.spawn_essential_handles(
        &mut task_manager,
        client.clone(),
        custom_service_signal,
        sync_service.clone(),
    )?;

    if config.offchain_worker.enabled && config.role.is_authority() {
        let public_keys = pq_keystore.sr25519_public_keys(pallet_drand::KEY_TYPE);

        if public_keys.is_empty() {
            match sp_keystore::Keystore::sr25519_generate_new(
                &*pq_keystore,
                pallet_drand::KEY_TYPE,
                None,
            ) {
                Ok(_) => {
                    log::debug!("Offchain worker key generated");
                }
                Err(e) => {
                    log::error!("Failed to create SR25519 key for offchain worker: {e:?}");
                }
            }
        } else {
            log::debug!("Offchain worker key already exists");
        }

        task_manager.spawn_essential_handle().spawn(
            "offchain-workers-runner",
            None,
            sc_offchain::OffchainWorkers::new(sc_offchain::OffchainWorkerOptions {
                runtime_api_provider: client.clone(),
                is_validator: config.role.is_authority(),
                keystore: Some(pq_keystore.clone()),
                offchain_db: backend.offchain_storage(),
                transaction_pool: Some(OffchainTransactionPoolFactory::new(
                    transaction_pool.clone(),
                )),
                network_provider: Arc::new(network.clone()),
                enable_http_requests: true,
                custom_extensions: |_| vec![],
            })?
            .run(client.clone(), task_manager.spawn_handle())
            .boxed(),
        );
    }

    let role = config.role;
    let force_authoring = config.force_authoring;
    let backoff_authoring_blocks =
        Some(BackoffAuthoringOnFinalizedHeadLagging::<NumberFor<Block>> {
            unfinalized_slack: 6u32,
            ..Default::default()
        });
    let name = config.network.node_name.clone();
    let frontier_backend = Arc::new(frontier_backend);
    let enable_grandpa = !config.disable_grandpa && sealing.is_none();
    let prometheus_registry = config.prometheus_registry().cloned();

    // Channel for the rpc handler to communicate with the authorship task.
    let (command_sink, commands_stream) = mpsc::channel(1000);

    // Sinks for pubsub notifications.
    // Everytime a new subscription is created, a new mpsc channel is added to the sink pool.
    // The MappingSyncWorker sends through the channel on block import and the subscription emits a notification to the subscriber on receiving a message through this channel.
    // This way we avoid race conditions when using native substrate block import notification stream.
    let pubsub_notification_sinks: fc_mapping_sync::EthereumBlockNotificationSinks<
        fc_mapping_sync::EthereumBlockNotification<Block>,
    > = Default::default();
    let pubsub_notification_sinks = Arc::new(pubsub_notification_sinks);

    // for ethereum-compatibility rpc.
    config.rpc.id_provider = Some(Box::new(fc_rpc::EthereumSubIdProvider));

    let rpc_builder = {
        let client = client.clone();
        let pool = transaction_pool.clone();
        let network = network.clone();
        let sync_service = sync_service.clone();

        let is_authority = role.is_authority();
        let enable_dev_signer = eth_config.enable_dev_signer;
        let max_past_logs = eth_config.max_past_logs;
        let execute_gas_limit_multiplier = eth_config.execute_gas_limit_multiplier;
        let filter_pool = filter_pool.clone();
        let frontier_backend = frontier_backend.clone();
        let pubsub_notification_sinks = pubsub_notification_sinks.clone();
        let storage_override = storage_override.clone();
        let fee_history_cache = fee_history_cache.clone();
        let block_data_cache = Arc::new(fc_rpc::EthBlockDataCacheTask::new(
            task_manager.spawn_handle(),
            storage_override.clone(),
            eth_config.eth_log_block_cache,
            eth_config.eth_statuses_cache,
            prometheus_registry.clone(),
        ));

        let shield_keystore = Arc::new(MemoryShieldKeystore::new());
        let slot_duration = consensus_mechanism.slot_duration(&client)?;
        let pending_create_inherent_data_providers = move |_, ()| {
            let keystore = shield_keystore.clone();
            async move { CM::pending_create_inherent_data_providers(slot_duration, keystore) }
        };

        let mut rpc_methods = consensus_mechanism.rpc_methods(
            client.clone(),
            pq_keystore.clone(),
            select_chain.clone(),
        )?;
        if enable_warp_sync_checkpoint_rpc {
            rpc_methods.push(warp_sync_checkpoint::rpc_methods(
                config.chain_spec.cloned_box(),
                client.clone(),
                grandpa_link.shared_authority_set().clone(),
            )?);
        }
        Box::new(move |subscription_task_executor| {
            let eth_deps = crate::rpc::EthDeps {
                client: client.clone(),
                pool: pool.clone(),
                graph: pool.clone(),
                converter: Some(TransactionConverter::<Block>::default()),
                is_authority,
                enable_dev_signer,
                network: network.clone(),
                sync: sync_service.clone(),
                frontier_backend: match &*frontier_backend {
                    fc_db::Backend::KeyValue(b) => b.clone(),
                    fc_db::Backend::Sql(b) => b.clone(),
                },
                storage_override: storage_override.clone(),
                block_data_cache: block_data_cache.clone(),
                filter_pool: filter_pool.clone(),
                max_past_logs,
                fee_history_cache: fee_history_cache.clone(),
                fee_history_cache_limit,
                execute_gas_limit_multiplier,
                forced_parent_hashes: None,
                pending_create_inherent_data_providers: pending_create_inherent_data_providers
                    .clone(),
            };
            let deps = crate::rpc::FullDeps {
                client: client.clone(),
                pool: pool.clone(),
                command_sink: if sealing.is_some() {
                    Some(command_sink.clone())
                } else {
                    None
                },
                eth: eth_deps,
            };
            crate::rpc::create_full(
                deps,
                subscription_task_executor,
                pubsub_notification_sinks.clone(),
                CM::frontier_consensus_data_provider(client.clone())?,
                rpc_methods.as_slice(),
            )
            .map_err(Into::into)
        })
    };

    let _rpc_handlers = sc_service::spawn_tasks(sc_service::SpawnTasksParams {
        config,
        client: client.clone(),
        backend: backend.clone(),
        task_manager: &mut task_manager,
        keystore: pq_keystore.clone(),
        transaction_pool: transaction_pool.clone(),
        rpc_builder,
        network: network.clone(),
        system_rpc_tx,
        tx_handler_controller,
        sync_service: sync_service.clone(),
        telemetry: telemetry.as_mut(),
    })?;

    spawn_frontier_tasks(
        &task_manager,
        client.clone(),
        backend,
        frontier_backend,
        filter_pool,
        storage_override,
        fee_history_cache,
        fee_history_cache_limit,
        sync_service.clone(),
        pubsub_notification_sinks,
    )
    .await;

    if role.is_authority() {
        // manual-seal authorship — use a fixed keystore so the single-validator dev
        // node doesn't drift: MemoryShieldKeystore rolls on every own-block import
        // (every block in single-validator mode), advancing current_dec_key() 2 pairs
        // ahead of PendingKey on-chain. DevShieldKeystore avoids this by keeping the
        // same keypair for both next_enc_key() and current_dec_key().
        if let Some(sealing) = sealing {
            let dev_shield_keystore: stp_shield::ShieldKeystorePtr =
                Arc::new(crate::dev_keystore::DevShieldKeystore::new());
            run_manual_seal_authorship(
                sealing,
                client,
                transaction_pool,
                select_chain.clone(),
                block_import,
                &task_manager,
                prometheus_registry.as_ref(),
                telemetry.as_ref(),
                commands_stream,
                dev_shield_keystore,
            )?;
            log::info!("Manual Seal Ready");
            return Ok(task_manager);
        }

        let shield_keystore = Arc::new(MemoryShieldKeystore::new());

        stc_shield::spawn_key_rotation_on_own_import(
            &task_manager.spawn_handle(),
            client.clone(),
            shield_keystore.clone(),
        );

        let proposer_factory = sc_basic_authorship::ProposerFactory::new(
            task_manager.spawn_handle(),
            client.clone(),
            transaction_pool.clone(),
            prometheus_registry.as_ref(),
            telemetry.as_ref().map(|x| x.handle()),
            shield_keystore.clone(),
        );

        let slot_duration = consensus_mechanism.slot_duration(&client)?;

        let create_inherent_data_providers = move |_, ()| {
            let keystore = shield_keystore.clone();
            async move { CM::create_inherent_data_providers(slot_duration, keystore) }
        };

        consensus_mechanism.start_authoring(
            &mut task_manager,
            crate::consensus::StartAuthoringParams {
                slot_duration,
                client,
                select_chain,
                block_import,
                proposer_factory,
                sync_oracle: sync_service.clone(),
                justification_sync_link: sync_service.clone(),
                create_inherent_data_providers,
                force_authoring,
                backoff_authoring_blocks,
                keystore: pq_keystore.clone(),
                block_proposal_slot_portion: SlotProportion::new(2f32 / 3f32),
                max_block_proposal_slot_portion: None,
                telemetry: telemetry.as_ref().map(|x| x.handle()),
            },
        )?;
    }

    if enable_grandpa {
        // if the node isn't actively participating in consensus then it doesn't
        // need a keystore, regardless of which protocol we use below.
        let keystore = if role.is_authority() {
            Some(pq_keystore)
        } else {
            None
        };

        let grandpa_config = sc_consensus_grandpa::Config {
            // FIXME #1578 make this available through chainspec
            gossip_duration: Duration::from_millis(333),
            justification_generation_period: GRANDPA_JUSTIFICATION_PERIOD,
            name: Some(name),
            observer_enabled: false,
            keystore,
            local_role: role,
            telemetry: telemetry.as_ref().map(|x| x.handle()),
            protocol_name: grandpa_protocol_name,
        };

        // start the full GRANDPA voter
        // NOTE: non-authorities could run the GRANDPA observer protocol, but at
        // this point the full voter should provide better guarantees of block
        // and vote data availability than the observer. The observer has not
        // been tested extensively yet and having most nodes in a network run it
        // could lead to finality stalls.
        let grandpa_voter =
            sc_consensus_grandpa::run_grandpa_voter(sc_consensus_grandpa::GrandpaParams {
                config: grandpa_config,
                link: grandpa_link,
                network,
                sync: sync_service,
                notification_service: grandpa_notification_service,
                voting_rule: sc_consensus_grandpa::VotingRulesBuilder::default().build(),
                prometheus_registry,
                shared_voter_state: sc_consensus_grandpa::SharedVoterState::<GrandpaId>::empty(),
                telemetry: telemetry.as_ref().map(|x| x.handle()),
                offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(transaction_pool),
            })?;

        // the GRANDPA voter task is considered infallible, i.e.
        // if it fails we take down the service with it.
        task_manager
            .spawn_essential_handle()
            .spawn_blocking("grandpa-voter", None, grandpa_voter);
    }

    Ok(task_manager)
}

pub async fn build_full<CM: ConsensusMechanism>(
    config: Configuration,
    eth_config: EthConfiguration,
    sealing: Option<Sealing>,
    custom_service_signal: Option<Arc<AtomicBool>>,
    skip_history_backfill: bool,
    enable_warp_sync_checkpoint_rpc: bool,
) -> Result<TaskManager, ServiceError> {
    match config.network.network_backend {
        sc_network::config::NetworkBackendType::Libp2p => {
            new_full::<sc_network::NetworkWorker<_, _>, CM>(
                config,
                eth_config,
                sealing,
                custom_service_signal,
                skip_history_backfill,
                enable_warp_sync_checkpoint_rpc,
            )
            .await
        }
        sc_network::config::NetworkBackendType::Litep2p => {
            new_full::<sc_network::Litep2pNetworkBackend, CM>(
                config,
                eth_config,
                sealing,
                custom_service_signal,
                skip_history_backfill,
                enable_warp_sync_checkpoint_rpc,
            )
            .await
        }
    }
}

pub fn new_chain_ops<CM: ConsensusMechanism>(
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
    ServiceError,
> {
    config.keystore = sc_service::config::KeystoreConfig::InMemory;
    let mut consensus_mechanism = CM::new();
    let PartialComponents {
        client,
        backend,
        import_queue,
        task_manager,
        other,
        ..
    } = new_partial(
        config,
        eth_config,
        consensus_mechanism.build_biq(skip_history_backfill)?,
    )?;
    Ok((client, backend, import_queue, task_manager, other.3))
}

type SealStream = std::pin::Pin<
    Box<
        dyn futures::Stream<
                Item = sc_consensus_manual_seal::rpc::EngineCommand<<Block as BlockT>::Hash>,
            > + Send,
    >,
>;

#[allow(clippy::too_many_arguments)]
fn run_manual_seal_authorship(
    sealing: Sealing,
    client: Arc<FullClient>,
    transaction_pool: Arc<TransactionPoolHandle<Block, FullClient>>,
    select_chain: FullSelectChain,
    block_import: BoxBlockImport<Block>,
    task_manager: &TaskManager,
    prometheus_registry: Option<&Registry>,
    telemetry: Option<&Telemetry>,
    commands_stream: mpsc::Receiver<
        sc_consensus_manual_seal::rpc::EngineCommand<<Block as BlockT>::Hash>,
    >,
    shield_keystore: ShieldKeystorePtr,
) -> Result<(), ServiceError> {
    let proposer_factory = sc_basic_authorship::ProposerFactory::new(
        task_manager.spawn_handle(),
        client.clone(),
        transaction_pool.clone(),
        prometheus_registry,
        telemetry.as_ref().map(|x| x.handle()),
        shield_keystore.clone(),
    );

    let timestamp = Arc::new(AtomicU64::new(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u64::MAX as u128) as u64,
    ));

    /// Provide a synthetic timestamp starting after the current wall-clock slot.
    /// Each call advances by one slot, allowing interval sealing to run faster
    /// than real time while remaining ahead of cloned consensus state.
    struct MockTimestampInherentDataProvider {
        timestamp: Arc<AtomicU64>,
    }

    #[async_trait::async_trait]
    impl sp_inherents::InherentDataProvider for MockTimestampInherentDataProvider {
        async fn provide_inherent_data(
            &self,
            inherent_data: &mut sp_inherents::InherentData,
        ) -> Result<(), sp_inherents::Error> {
            let slot_duration = subtensor_runtime_common::time::SLOT_DURATION;
            let timestamp = self
                .timestamp
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                    Some(current.saturating_add(slot_duration))
                })
                .map(|previous| previous.saturating_add(slot_duration))
                .unwrap_or(u64::MAX);
            inherent_data.put_data(sp_timestamp::INHERENT_IDENTIFIER, &timestamp)
        }

        async fn try_handle_error(
            &self,
            _identifier: &sp_inherents::InherentIdentifier,
            _error: &[u8],
        ) -> Option<Result<(), sp_inherents::Error>> {
            // The pallet never reports error.
            None
        }
    }

    let create_inherent_data_providers = move |_, ()| {
        let keystore = shield_keystore.clone();
        let timestamp = timestamp.clone();
        async move {
            Ok((
                MockTimestampInherentDataProvider { timestamp },
                stc_shield::InherentDataProvider::new(keystore),
            ))
        }
    };

    struct ManualSealAuraConsensusDataProvider {
        slot_duration: sp_consensus_slots::SlotDuration,
    }

    impl sc_consensus_manual_seal::ConsensusDataProvider<Block>
        for ManualSealAuraConsensusDataProvider
    {
        type Proof = ();

        fn create_digest(
            &self,
            _parent: &<Block as BlockT>::Header,
            inherents: &sp_inherents::InherentData,
        ) -> Result<sp_runtime::Digest, sc_consensus_manual_seal::Error> {
            use sp_timestamp::TimestampInherentData as _;
            let timestamp = inherents.timestamp_inherent_data()?.ok_or_else(|| {
                sc_consensus_manual_seal::Error::StringError("Timestamp inherent missing".into())
            })?;
            let slot = sp_consensus_slots::Slot::from_timestamp(timestamp, self.slot_duration);
            let digest_item =
                <sp_runtime::DigestItem as sp_consensus_aura::digests::CompatibleDigestItem<
                    subtensor_pq_consensus::AuraAuthoritySignature,
                >>::aura_pre_digest(slot);
            Ok(sp_runtime::Digest {
                logs: vec![digest_item],
            })
        }

        fn append_block_import(
            &self,
            _parent: &<Block as BlockT>::Header,
            _params: &mut sc_consensus::BlockImportParams<Block>,
            _inherents: &sp_inherents::InherentData,
            _proof: Self::Proof,
        ) -> Result<(), sc_consensus_manual_seal::Error> {
            Ok(())
        }
    }

    let aura_slot_duration = sc_consensus_aura::slot_duration(&*client)
        .map_err(|e| ServiceError::Other(e.to_string()))?;
    let aura_data_provider = ManualSealAuraConsensusDataProvider {
        slot_duration: aura_slot_duration,
    };

    let seal_stream: SealStream = match sealing {
        Sealing::Manual => Box::pin(commands_stream),
        Sealing::Instant => Box::pin(transaction_pool.import_notification_stream().map(|_| {
            sc_consensus_manual_seal::rpc::EngineCommand::SealNewBlock {
                create_empty: false,
                finalize: false,
                parent_hash: None,
                sender: None,
            }
        })),
        Sealing::Interval(millis) => Box::pin(
            futures::stream::unfold(
                tokio::time::interval(std::time::Duration::from_millis(millis)),
                |mut interval| async move {
                    interval.tick().await;
                    Some(((), interval))
                },
            )
            .map(
                |_| sc_consensus_manual_seal::rpc::EngineCommand::SealNewBlock {
                    create_empty: true,
                    finalize: true,
                    parent_hash: None,
                    sender: None,
                },
            ),
        ),
    };

    let manual_seal =
        sc_consensus_manual_seal::run_manual_seal(sc_consensus_manual_seal::ManualSealParams {
            block_import,
            env: proposer_factory,
            client,
            pool: transaction_pool,
            commands_stream: seal_stream,
            select_chain,
            consensus_data_provider: Some(Box::new(aura_data_provider)),
            create_inherent_data_providers,
        });

    // we spawn the future on a background thread managed by service.
    task_manager
        .spawn_essential_handle()
        .spawn_blocking("manual-seal", None, manual_seal);
    Ok(())
}

/// Copy `from_key_type` keys to also exist as `to_key_type`.
///
/// Used for the Aura to Babe migration, where Aura validators need their keystore to copy their
/// Aura keys over to Babe. This works because Aura and Babe keys use identical crypto.
///
/// While not required to retain beyond the initial Aura to Babe migration, it is nice to leave it
/// so the node always retains the ability to perform Aura to Babe migrations in the future, in case
/// there is a requirement to do something like regenesis testnet.
fn copy_keys(
    keystore: &LocalKeystore,
    from_key_type: KeyTypeId,
    to_key_type: KeyTypeId,
) -> sc_keystore::Result<()> {
    use std::collections::HashSet;

    let from_keys: HashSet<_> = keystore
        .raw_public_keys(from_key_type)?
        .into_iter()
        .collect();
    let to_keys: HashSet<_> = keystore.raw_public_keys(to_key_type)?.into_iter().collect();
    let to_copy: Vec<_> = from_keys.difference(&to_keys).collect();

    log::debug!(target: LOG_TARGET, "from_keys: {from_keys:?}");
    log::debug!(target: LOG_TARGET, "to_keys: {to_keys:?}");
    log::debug!(target: LOG_TARGET, "to_copy: {:?} from {:?} to {:?}", &to_copy, from_key_type, to_key_type);

    for public in to_copy {
        if let Some(phrase) = keystore.key_phrase_by_type(public, from_key_type)? {
            if keystore.insert(to_key_type, &phrase, public).is_err() {
                log::error!(
                    target: LOG_TARGET,
                    "Failed to copy key {:?} into keystore, insert operation failed.",
                    &public,
                );
            };
        } else {
            log::error!(
                target: LOG_TARGET,
                "Failed to copy key from {from_key_type:?} to {to_key_type:?} as the key phrase is not available"
            );
        }
    }

    Ok(())
}

fn storage_value_key(pallet: &[u8], item: &[u8]) -> Vec<u8> {
    let mut key = Vec::with_capacity(32);
    key.extend_from_slice(&sp_core::hashing::twox_128(pallet));
    key.extend_from_slice(&sp_core::hashing::twox_128(item));
    key
}

fn storage_map_blake2_128_concat_key(pallet: &[u8], item: &[u8], account: &[u8; 32]) -> Vec<u8> {
    let mut key = Vec::with_capacity(80);
    key.extend_from_slice(&sp_core::hashing::twox_128(pallet));
    key.extend_from_slice(&sp_core::hashing::twox_128(item));
    key.extend_from_slice(&sp_core::hashing::blake2_128(account));
    key.extend_from_slice(account);
    key
}

fn is_active_rotating_authority<F>(
    target: &crate::pq_keystore::AuthoritySafetyTarget,
    read_storage: &F,
) -> Result<bool, String>
where
    F: Fn(&[u8]) -> Result<Option<Vec<u8>>, String>,
{
    use node_subtensor_runtime::{AuraId, GrandpaId};
    use sp_application_crypto::key_types::{AURA, GRANDPA};
    use sp_runtime::codec::DecodeAll as _;
    use subtensor_pq_consensus::RotatingAuthorityId;

    type PendingChangeTuple = (
        subtensor_runtime_common::BlockNumber,
        subtensor_runtime_common::BlockNumber,
        Vec<(GrandpaId, u64)>,
        Option<subtensor_runtime_common::BlockNumber>,
    );

    let (Some(profile), Some(gen_num), Some(comm)) =
        (target.profile, target.generation, target.commitment)
    else {
        return Ok(false);
    };
    let matches_rot = |rot: &RotatingAuthorityId| -> bool {
        rot.account == target.account_id
            && rot.consensus_profile() == Some(profile)
            && rot.generation == gen_num
            && rot.commitment().ok() == Some(comm)
    };
    if target.key_type == AURA {
        if let Some(raw) = read_storage(&storage_value_key(b"Aura", b"Authorities"))?
            && let Ok(auths) = Vec::<AuraId>::decode_all(&mut &raw[..])
        {
            return Ok(auths
                .iter()
                .any(|id| id.as_rotating().is_some_and(|rot| matches_rot(&rot))));
        }
    } else if target.key_type == GRANDPA {
        if let Some(raw) = read_storage(&storage_value_key(b"Grandpa", b"Authorities"))?
            && let Ok(auths) = Vec::<(GrandpaId, u64)>::decode_all(&mut &raw[..])
            && auths
                .iter()
                .any(|(id, _)| id.as_rotating().is_some_and(matches_rot))
        {
            return Ok(true);
        }
        if let Some(raw) = read_storage(&storage_value_key(b"Grandpa", b"PendingChange"))?
            && let Ok((_, _, next_authorities, _)) = PendingChangeTuple::decode_all(&mut &raw[..])
            && next_authorities
                .iter()
                .any(|(id, _)| id.as_rotating().is_some_and(matches_rot))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn check_authority_safety_with_storage<F>(
    target: &crate::pq_keystore::AuthoritySafetyTarget,
    read_storage: F,
) -> Result<(), String>
where
    F: Fn(&[u8]) -> Result<Option<Vec<u8>>, String>,
{
    use node_subtensor_runtime::pallet_hashed_accounts::{AccountRecord, MlDsaAccountRecord};
    use sp_runtime::codec::{self, Decode as _};
    use subtensor_pq_consensus::{ConsensusKeyProfile, rotating};

    // 1. Block the active Sudo::Key for EVERY key type (including all 3 classical types).
    let sudo_key_storage = storage_value_key(b"Sudo", b"Key");
    if let Some(raw_sudo) = read_storage(&sudo_key_storage)? {
        let sudo_account: [u8; 32] = raw_sudo
            .as_slice()
            .try_into()
            .map_err(|_| "corrupt Sudo::Key storage entry".to_string())?;
        if sudo_account == target.account_id {
            return Err("cannot insert active Sudo::Key into validator keystore".into());
        }
    }

    let accounts_raw = read_storage(&storage_map_blake2_128_concat_key(
        b"HashedAccounts",
        b"Accounts",
        &target.account_id,
    ))?;
    let mldsa_raw = read_storage(&storage_map_blake2_128_concat_key(
        b"HashedAccounts",
        b"MlDsaAccounts",
        &target.account_id,
    ))?;
    let derived_raw = read_storage(&storage_map_blake2_128_concat_key(
        b"HashedAccounts",
        b"DerivedAuthorities",
        &target.account_id,
    ))?;

    // 2. Classical keys may never collide with registered HashedAccounts entries.
    if target.is_classical {
        if accounts_raw.is_some() || mldsa_raw.is_some() || derived_raw.is_some() {
            return Err(
                "classical authority conflicts with registered HashedAccounts entry".into(),
            );
        }
        return Ok(());
    }

    // 3. PQ / rotating keys: allow registered (both on-curve and off-curve) when profile,
    // generation, and commitment match; also allow restoring an exact active/pending rotating
    // authority during a generation transition (after the Sudo::Key block above).
    if derived_raw.is_some() {
        return Err("cannot use derived protected account as validator authority".into());
    }

    if is_active_rotating_authority(target, &read_storage)? {
        return Ok(());
    }

    if let Some(raw) = accounts_raw {
        let rec = AccountRecord::decode(&mut &raw[..])
            .map_err(|e| format!("corrupt HashedAccounts::Accounts entry: {e}"))?;
        let scheme_byte = codec::Encode::encode(&rec.descriptor.scheme)
            .first()
            .copied();
        let expected_profile = match scheme_byte {
            Some(1) => ConsensusKeyProfile::RotatingSr25519,
            Some(3) => ConsensusKeyProfile::RotatingEd25519,
            _ => {
                return Err("unknown v1 scheme in HashedAccounts::Accounts".into());
            }
        };
        if target.profile != Some(expected_profile) {
            return Err(
                "rotating v1 authority profile does not match HashedAccounts::Accounts".into(),
            );
        }
        if let Some(gen_num) = target.generation
            && gen_num != rec.generation
        {
            return Err(
                "rotating v1 authority generation does not match HashedAccounts::Accounts".into(),
            );
        }
        if let Some(comm) = target.commitment
            && rotating::v1_commitment_from_key_commitment(&comm) != Some(rec.commitment)
        {
            return Err(
                "rotating v1 authority commitment does not match HashedAccounts::Accounts".into(),
            );
        }
        return Ok(());
    }

    if let Some(raw) = mldsa_raw {
        let rec = MlDsaAccountRecord::decode(&mut &raw[..])
            .map_err(|e| format!("corrupt HashedAccounts::MlDsaAccounts entry: {e}"))?;
        if target.profile.map(ConsensusKeyProfile::as_u8) != Some(rec.descriptor.algorithm) {
            return Err(
                "PQ/rotating authority profile does not match HashedAccounts::MlDsaAccounts".into(),
            );
        }
        if let Some(gen_num) = target.generation
            && gen_num != rec.generation
        {
            return Err(
                "PQ/rotating authority generation does not match HashedAccounts::MlDsaAccounts"
                    .into(),
            );
        }
        if let Some(comm) = target.commitment
            && comm != rec.commitment
        {
            return Err(
                "PQ/rotating authority commitment does not match HashedAccounts::MlDsaAccounts"
                    .into(),
            );
        }
        return Ok(());
    }

    if target.generation.unwrap_or(0) != 0 {
        return Err(
            "unregistered rotating PQ/classical authority with generation > 0 must be registered in HashedAccounts before validator use"
                .into(),
        );
    }

    if subtensor_pq_consensus::rejects_legacy_public_keys(&target.account_id) {
        return Ok(());
    }

    Err(
        "unregistered on-curve PQ/rotating key must be registered in HashedAccounts before validator use"
            .into(),
    )
}

fn build_authority_safety_checker(
    client: Arc<FullClient>,
) -> crate::pq_keystore::AuthoritySafetyChecker {
    use sc_client_api::{HeaderBackend as _, StorageProvider as _};
    use sp_core::storage::StorageKey;

    Arc::new(move |target| {
        let best_hash = client.info().best_hash;
        check_authority_safety_with_storage(target, |key| {
            client
                .storage(best_hash, &StorageKey(key.to_vec()))
                .map(|opt| opt.map(|data| data.0))
                .map_err(|e| format!("failed reading best-block state for safety check: {e}"))
        })
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod safety_check_tests {
    use super::*;
    use crate::pq_keystore::AuthoritySafetyTarget;
    use node_subtensor_runtime::pallet_hashed_accounts::{AccountRecord, MlDsaAccountRecord};
    use sp_runtime::codec::{self, Encode as _};
    use std::collections::HashMap;
    use subtensor_pq_consensus::{ConsensusKeyProfile, rotating};

    fn find_account_with_curve(off_curve: bool) -> [u8; 32] {
        for seed in 0u64..10_000 {
            let candidate = sp_core::hashing::blake2_256(&seed.to_le_bytes());
            if subtensor_pq_consensus::rejects_legacy_public_keys(&candidate) == off_curve {
                return candidate;
            }
        }
        panic!("could not find test account");
    }

    #[test]
    fn blocks_sudo_key_for_all_classes_and_enforces_on_curve_registration() {
        let sudo_classical = [0x11u8; 32];
        let on_curve_unregistered = find_account_with_curve(false);
        let on_curve_registered = {
            let mut found = None;
            for seed in 100u64..10_000 {
                let candidate = sp_core::hashing::blake2_256(&seed.to_le_bytes());
                if candidate != on_curve_unregistered
                    && !subtensor_pq_consensus::rejects_legacy_public_keys(&candidate)
                {
                    found = Some(candidate);
                    break;
                }
            }
            found.expect("on-curve registered account")
        };
        let off_curve_unregistered = find_account_with_curve(true);
        let registered_comm = [0x77u8; 64];

        let mut storage: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
        storage.insert(storage_value_key(b"Sudo", b"Key"), sudo_classical.to_vec());
        let rec = MlDsaAccountRecord {
            descriptor: codec::Decode::decode(
                &mut &[
                    2u8, // version
                    4u8, // RotatingMlDsa65
                ]
                .into_iter()
                .chain(registered_comm)
                .collect::<Vec<_>>()[..],
            )
            .expect("decode mldsa descriptor"),
            generation: 2,
            commitment: registered_comm,
        };
        storage.insert(
            storage_map_blake2_128_concat_key(
                b"HashedAccounts",
                b"MlDsaAccounts",
                &on_curve_registered,
            ),
            rec.encode(),
        );

        let reader = |k: &[u8]| Ok(storage.get(k).cloned());

        use sp_application_crypto::key_types::{AURA, GRANDPA};

        // 1. Classical Sudo::Key MUST be blocked!
        assert!(
            check_authority_safety_with_storage(
                &AuthoritySafetyTarget {
                    key_type: AURA,
                    account_id: sudo_classical,
                    profile: Some(ConsensusKeyProfile::ClassicalSr25519),
                    is_classical: true,
                    generation: None,
                    commitment: None,
                },
                reader,
            )
            .is_err()
        );

        // 2. Unregistered on-curve PQ/rotating key MUST be rejected!
        assert!(
            check_authority_safety_with_storage(
                &AuthoritySafetyTarget {
                    key_type: AURA,
                    account_id: on_curve_unregistered,
                    profile: Some(ConsensusKeyProfile::RotatingMlDsa65),
                    is_classical: false,
                    generation: Some(0),
                    commitment: Some([0x22u8; 64]),
                },
                reader,
            )
            .is_err()
        );

        // 3. Registered on-curve PQ/rotating key MUST be allowed when generation/commitment match!
        check_authority_safety_with_storage(
            &AuthoritySafetyTarget {
                key_type: AURA,
                account_id: on_curve_registered,
                profile: Some(ConsensusKeyProfile::RotatingMlDsa65),
                is_classical: false,
                generation: Some(2),
                commitment: Some(registered_comm),
            },
            reader,
        )
        .expect("registered on-curve allowed");

        // 4. Registered on-curve with wrong generation MUST be rejected when NOT active!
        assert!(
            check_authority_safety_with_storage(
                &AuthoritySafetyTarget {
                    key_type: AURA,
                    account_id: on_curve_registered,
                    profile: Some(ConsensusKeyProfile::RotatingMlDsa65),
                    is_classical: false,
                    generation: Some(0),
                    commitment: Some(registered_comm),
                },
                reader,
            )
            .is_err()
        );

        // 5. Off-curve unregistered PQ/rotating key at gen 0 MUST be allowed, while gen > 0 MUST be rejected!
        check_authority_safety_with_storage(
            &AuthoritySafetyTarget {
                key_type: AURA,
                account_id: off_curve_unregistered,
                profile: Some(ConsensusKeyProfile::RotatingMlDsa65),
                is_classical: false,
                generation: Some(0),
                commitment: Some([0x33u8; 64]),
            },
            reader,
        )
        .expect("off-curve unregistered gen-0 allowed");
        assert!(
            check_authority_safety_with_storage(
                &AuthoritySafetyTarget {
                    key_type: AURA,
                    account_id: off_curve_unregistered,
                    profile: Some(ConsensusKeyProfile::RotatingMlDsa65),
                    is_classical: false,
                    generation: Some(1),
                    commitment: Some([0x33u8; 64]),
                },
                reader,
            )
            .is_err(),
            "unregistered off-curve rotating authority with generation > 0 must be rejected"
        );

        // 6. Classical key colliding with registered HashedAccounts entry MUST be rejected!
        assert!(
            check_authority_safety_with_storage(
                &AuthoritySafetyTarget {
                    key_type: GRANDPA,
                    account_id: on_curve_registered,
                    profile: Some(ConsensusKeyProfile::ClassicalEd25519),
                    is_classical: true,
                    generation: None,
                    commitment: None,
                },
                reader,
            )
            .is_err()
        );

        // 7. V1 registered on-curve rotating Sr25519 check.
        let v1_comm = [0x44u8; 32];
        let v1_rec: AccountRecord = codec::Decode::decode(
            &mut &[
                1u8, // version
                1u8, // Scheme::Sr25519 (codec index 1)
            ]
            .into_iter()
            .chain(v1_comm)
            .chain(1u64.to_le_bytes())
            .chain(v1_comm)
            .collect::<Vec<_>>()[..],
        )
        .expect("decode v1 record");
        storage.insert(
            storage_map_blake2_128_concat_key(
                b"HashedAccounts",
                b"Accounts",
                &on_curve_unregistered,
            ),
            v1_rec.encode(),
        );
        // Also verify active-transition recovery: an active generation-0 GRANDPA rotating
        // authority can still be restored after its HashedAccounts generation advances to 2!
        let active_pk = subtensor_pq_consensus::mldsa65::Pair::from_seed([0x88u8; 32])
            .public()
            .as_slice()
            .to_vec();
        let active_rot = subtensor_pq_consensus::RotatingAuthorityId::new(
            on_curve_registered,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            active_pk,
        )
        .expect("active rot");
        let active_comm = active_rot.commitment().expect("active comm");
        let active_gran =
            node_subtensor_runtime::GrandpaId::from_rotating(active_rot).expect("active gran");
        storage.insert(
            storage_value_key(b"Grandpa", b"Authorities"),
            vec![(active_gran, 1u64)].encode(),
        );
        let reader2 = |k: &[u8]| Ok(storage.get(k).cloned());
        check_authority_safety_with_storage(
            &AuthoritySafetyTarget {
                key_type: AURA,
                account_id: on_curve_unregistered,
                profile: Some(ConsensusKeyProfile::RotatingSr25519),
                is_classical: false,
                generation: Some(1),
                commitment: Some(rotating::v1_commitment_to_key_commitment(v1_comm)),
            },
            reader2,
        )
        .expect("registered on-curve v1 rotating allowed");
        check_authority_safety_with_storage(
            &AuthoritySafetyTarget {
                key_type: GRANDPA,
                account_id: on_curve_registered,
                profile: Some(ConsensusKeyProfile::RotatingMlDsa65),
                is_classical: false,
                generation: Some(0),
                commitment: Some(active_comm),
            },
            reader2,
        )
        .expect("active gen-0 rotating authority must be restorable after wallet advances");
        assert!(
            check_authority_safety_with_storage(
                &AuthoritySafetyTarget {
                    key_type: AURA,
                    account_id: on_curve_registered,
                    profile: Some(ConsensusKeyProfile::RotatingMlDsa65),
                    is_classical: false,
                    generation: Some(0),
                    commitment: Some(active_comm),
                },
                reader2,
            )
            .is_err(),
            "role mismatch (GRANDPA active key inserted as AURA) must still be rejected"
        );
    }
}
