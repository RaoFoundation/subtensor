//! Service and ServiceFactory implementation. Specialized wrapper over substrate service.

mod grandpa_warp_sync;
mod warp_sync_checkpoint;

use crate::consensus::ConsensusMechanism;
use crate::consensus::pq_aura::{
    PqAuraAuthoringParams, PqGatedClassicalKeystore, run_pq_aura_authoring,
};
use crate::consensus::pq_grandpa::{
    PqGatedGrandpaClient, PqGrandpaVoterParams, SharedWarpSyncHistory, is_pq_grandpa_active_at,
    pq_grandpa_peers_set_config, run_pq_grandpa_voter,
};
use crate::pq_keystore::{
    self, AuthoritySafetyChecker, PQ_KEYSTORE_DIR_NAME, PqKeystore, UnifiedRpcKeystore,
};
use futures::{FutureExt, StreamExt as _, channel::mpsc};
use node_subtensor_runtime::{RuntimeApi, TransactionConverter, opaque::Block};
use sc_chain_spec::ChainType;
use sc_client_api::{Backend as BackendT, BlockBackend, BlockchainEvents};
use sc_consensus::{
    BasicQueue, BlockCheckParams, BlockImport, BlockImportParams, BoxBlockImport, ImportResult,
};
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
use sp_blockchain::HeaderBackend as _;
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
    PqGatedGrandpaClient<FullClient>,
    FullSelectChain,
>;
type GrandpaLinkHalf =
    sc_consensus_grandpa::LinkHalf<Block, PqGatedGrandpaClient<FullClient>, FullSelectChain>;

fn warp_sync_provider(
    genesis_hash: H256,
    chain_type: sc_chain_spec::ChainType,
    client: Arc<FullClient>,
    backend: Arc<FullBackend>,
    authority_set: sc_consensus_grandpa::SharedAuthoritySet<H256, NumberFor<Block>>,
    trusted_checkpoint: Option<sc_consensus_grandpa::AuthoritySetHardFork<Block>>,
    warp_history: SharedWarpSyncHistory,
) -> WarpSyncConfig<Block> {
    let warp_sync_config = grandpa_warp_sync::config(genesis_hash, chain_type);
    log::warn!("{}", warp_sync_config.log_message());
    let initial_set_id = warp_sync_config.one_time_initial_set_id(trusted_checkpoint.is_some());
    let inner = sc_consensus_grandpa::warp_proof::NetworkProvider::new(
        backend,
        authority_set,
        warp_sync_config.into_hard_forks(trusted_checkpoint),
    );
    let provider: Arc<dyn WarpSyncProvider<Block>> = match initial_set_id {
        Some(initial_set_id) => Arc::new(
            crate::consensus::pq_grandpa::UnifiedWarpSyncProvider::new_with_history(
                grandpa_warp_sync::InitialSetIdProvider::new(inner, initial_set_id),
                client,
                warp_history,
            ),
        ),
        None => Arc::new(
            crate::consensus::pq_grandpa::UnifiedWarpSyncProvider::new_with_history(
                inner,
                client,
                warp_history,
            ),
        ),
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
            SharedWarpSyncHistory,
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
            SharedWarpSyncHistory,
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

    let gated_grandpa_client = Arc::new(PqGatedGrandpaClient::new(client.clone()));
    let (grandpa_block_import, grandpa_link) = sc_consensus_grandpa::block_import(
        gated_grandpa_client,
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

    let warp_history = SharedWarpSyncHistory::new();
    let (import_queue, block_import) = build_import_queue(
        client.clone(),
        backend.clone(),
        config,
        eth_config,
        &task_manager,
        telemetry.as_ref().map(|x| x.handle()),
        grandpa_block_import,
        transaction_pool.clone(),
        warp_history.clone(),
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
            warp_history,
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
    _warp_history: SharedWarpSyncHistory,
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
        other:
            (
                mut telemetry,
                block_import,
                grandpa_link,
                frontier_backend,
                storage_override,
                warp_history,
            ),
    } = new_partial(&config, &eth_config, build_import_queue)?;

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
    let enable_grandpa = !config.disable_grandpa && sealing.is_none();
    let pq_grandpa_already_active =
        is_pq_grandpa_active_at(&client, client.info().finalized_hash).unwrap_or(false);

    let (grandpa_protocol_config, grandpa_notification_service) =
        sc_consensus_grandpa::grandpa_peers_set_config::<_, NB>(
            grandpa_protocol_name.clone(),
            metrics.clone(),
            peer_store_handle.clone(),
        );
    let (pq_grandpa_protocol_config, pq_grandpa_notification_service) =
        pq_grandpa_peers_set_config::<Block, NB>(metrics.clone(), peer_store_handle);

    let pq_keystore = init_pq_keystore(&config)?;

    let warp_sync_config = if sealing.is_some() {
        None
    } else {
        if enable_grandpa {
            // Only register legacy `/grandpa/1` when the legacy voter will actually run;
            // dropping an unused `NotificationService` causes litep2p to terminate its
            // notification protocol with `EssentialTaskClosed` and drop peer connections.
            if !pq_grandpa_already_active {
                net_config.add_notification_protocol(grandpa_protocol_config);
            }
            net_config.add_notification_protocol(pq_grandpa_protocol_config);
        }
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
            client.clone(),
            backend.clone(),
            grandpa_link.shared_authority_set().clone(),
            trusted_checkpoint,
            warp_history,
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
        let public_keys = keystore_container
            .keystore()
            .sr25519_public_keys(pallet_drand::KEY_TYPE);

        if public_keys.is_empty() {
            match sp_keystore::Keystore::sr25519_generate_new(
                &*keystore_container.keystore(),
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
                keystore: Some(keystore_container.keystore()),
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
            keystore_container.keystore(),
            select_chain.clone(),
        )?;
        rpc_methods.push(pq_keystore::rpc_methods(pq_keystore.clone())?);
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
        keystore: UnifiedRpcKeystore::wrap_with_safety_check(
            keystore_container.keystore(),
            pq_keystore.clone(),
            build_authority_safety_check(client.clone()),
        ),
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
        let shared_block_import = ArcBlockImport(Arc::new(block_import));

        let create_inherent_data_providers = {
            let shield_keystore = shield_keystore.clone();
            move |_, ()| {
                let keystore = shield_keystore.clone();
                async move { CM::create_inherent_data_providers(slot_duration, keystore) }
            }
        };

        let pq_proposer_factory = sc_basic_authorship::ProposerFactory::new(
            task_manager.spawn_handle(),
            client.clone(),
            transaction_pool.clone(),
            None,
            telemetry.as_ref().map(|x| x.handle()),
            shield_keystore.clone(),
        );
        let pq_create_inherent_data_providers = {
            let shield_keystore = shield_keystore.clone();
            move |_, ()| {
                let keystore = shield_keystore.clone();
                async move { CM::create_inherent_data_providers(slot_duration, keystore) }
            }
        };

        // Per-key Aura gating: classical Sr25519 validators keep authoring their own slots
        // in mixed authority sets while PQ/rotating slots are handled by `pq-aura`.
        let gated_classical_keystore =
            PqGatedClassicalKeystore::wrap(keystore_container.keystore(), client.clone());

        consensus_mechanism.start_authoring(
            &mut task_manager,
            crate::consensus::StartAuthoringParams {
                slot_duration,
                client: client.clone(),
                select_chain: select_chain.clone(),
                block_import: shared_block_import.clone(),
                proposer_factory,
                sync_oracle: sync_service.clone(),
                justification_sync_link: sync_service.clone(),
                create_inherent_data_providers,
                force_authoring,
                backoff_authoring_blocks,
                keystore: gated_classical_keystore,
                block_proposal_slot_portion: SlotProportion::new(2f32 / 3f32),
                max_block_proposal_slot_portion: None,
                telemetry: telemetry.as_ref().map(|x| x.handle()),
            },
        )?;

        let pq_aura_task = run_pq_aura_authoring(PqAuraAuthoringParams {
            slot_duration,
            client: client.clone(),
            select_chain: select_chain.clone(),
            block_import: shared_block_import,
            proposer_factory: pq_proposer_factory,
            sync_oracle: sync_service.clone(),
            create_inherent_data_providers: pq_create_inherent_data_providers,
            force_authoring,
            pq_keystore: pq_keystore.clone(),
        });
        task_manager.spawn_essential_handle().spawn(
            "pq-aura",
            Some("block-authoring"),
            pq_aura_task,
        );
    }

    if enable_grandpa {
        // Spawn the unified mixed/PQ GRANDPA finality voter on `/bittensor/pq-grandpa/1`.
        // Idles silently while `UnifiedGrandpaActive` is false on-chain. Receives BOTH
        // `pq_keystore` and the unwrapped `classical_keystore` so untouched legacy Ed25519
        // validators participate seamlessly alongside stateless fixed PQ and rotating validators
        // in mixed authority sets.
        let pq_grandpa_voter =
            run_pq_grandpa_voter::<FullClient, FullBackend>(PqGrandpaVoterParams {
                client: client.clone(),
                pq_keystore: pq_keystore.clone(),
                classical_keystore: keystore_container.keystore(),
                notification_service: pq_grandpa_notification_service,
                is_authority: role.is_authority(),
                round_interval: Duration::from_millis(1000),
            });
        task_manager
            .spawn_essential_handle()
            .spawn("pq-grandpa-voter", None, pq_grandpa_voter);

        // Only run the legacy classical GRANDPA voter while all active authorities remain
        // classical (`UnifiedGrandpaActive == false`). Once the first non-classical GRANDPA
        // authority is enacted and finalized, `PqGatedGrandpaClient` synchronously blocks any
        // legacy finalization and this task retires cleanly while `pq-grandpa-voter` takes over.
        // Wrap `grandpa_notification_service` in `KeepAliveNotificationService` so cancelling the
        // legacy voter on live cutover hands the channel to a passive drain task instead of
        // closing the litep2p notification protocol.
        if pq_grandpa_already_active {
            log::info!(
                target: LOG_TARGET,
                "Unified mixed/PQ GRANDPA is active at finalized head; legacy classical GRANDPA voter disabled"
            );
        } else {
            let keystore = if role.is_authority() {
                Some(PqGatedClassicalKeystore::wrap(
                    keystore_container.keystore(),
                    client.clone(),
                ))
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

            let keepalive_grandpa_service = KeepAliveNotificationService::wrap(
                grandpa_notification_service,
                &task_manager.spawn_handle(),
            );

            let grandpa_voter =
                sc_consensus_grandpa::run_grandpa_voter(sc_consensus_grandpa::GrandpaParams {
                    config: grandpa_config,
                    link: grandpa_link,
                    network,
                    sync: sync_service,
                    notification_service: keepalive_grandpa_service,
                    voting_rule: sc_consensus_grandpa::VotingRulesBuilder::default().build(),
                    prometheus_registry,
                    shared_voter_state: sc_consensus_grandpa::SharedVoterState::empty(),
                    telemetry: telemetry.as_ref().map(|x| x.handle()),
                    offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(transaction_pool),
                })?;

            let cutover_client = client.clone();
            let mut finality_stream = client.finality_notification_stream();
            let retire_on_pq_cutover = async move {
                while let Some(notification) = finality_stream.next().await {
                    if is_pq_grandpa_active_at(&cutover_client, notification.hash).unwrap_or(false)
                    {
                        log::info!(
                            target: LOG_TARGET,
                            "Unified mixed/PQ GRANDPA enactment block #{} ({:?}) finalized; retiring legacy classical GRANDPA voter",
                            notification.header.number,
                            notification.hash,
                        );
                        return;
                    }
                }
                futures::future::pending::<()>().await;
            };
            let gated_grandpa_voter = async move {
                let voter = Box::pin(grandpa_voter);
                let retire = Box::pin(retire_on_pq_cutover);
                let _ = futures::future::select(voter, retire).await;
            };

            task_manager
                .spawn_handle()
                .spawn_blocking("grandpa-voter", None, gated_grandpa_voter);
        }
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

    let aura_data_provider =
        sc_consensus_manual_seal::consensus::aura::AuraConsensusDataProvider::new(client.clone());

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

#[derive(Clone)]
struct ArcBlockImport(Arc<BoxBlockImport<Block>>);

#[async_trait::async_trait]
impl BlockImport<Block> for ArcBlockImport {
    type Error = sp_consensus::Error;

    async fn check_block(
        &self,
        block: BlockCheckParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        self.0.check_block(block).await
    }

    async fn import_block(
        &self,
        block: BlockImportParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        self.0.import_block(block).await
    }
}

/// Wrapper around a [`sc_network::NotificationService`] that transfers the underlying service
/// to a passive background drain task on `Drop` instead of closing the protocol channel.
///
/// Prevents litep2p from treating legacy GRANDPA voter retirement during a live PQ GRANDPA
/// cutover as `EssentialTaskClosed` and tearing down peer connections.
#[derive(Debug)]
struct KeepAliveNotificationService {
    inner: Option<Box<dyn sc_network::NotificationService>>,
    handoff: Option<futures::channel::oneshot::Sender<Box<dyn sc_network::NotificationService>>>,
    protocol: sc_network::ProtocolName,
}

impl KeepAliveNotificationService {
    fn wrap(
        inner: Box<dyn sc_network::NotificationService>,
        spawn_handle: &sc_service::SpawnTaskHandle,
    ) -> Box<dyn sc_network::NotificationService> {
        use sc_network::service::traits::{NotificationEvent, ValidationResult};
        let protocol = inner.protocol().clone();
        let (tx, rx) =
            futures::channel::oneshot::channel::<Box<dyn sc_network::NotificationService>>();
        spawn_handle.spawn("retired-grandpa-protocol-drain", None, async move {
            let Ok(mut service) = rx.await else {
                return;
            };
            while let Some(event) = service.next_event().await {
                if let NotificationEvent::ValidateInboundSubstream { result_tx, .. } = event {
                    let _ = result_tx.send(ValidationResult::Reject);
                }
            }
        });
        Box::new(Self {
            inner: Some(inner),
            handoff: Some(tx),
            protocol,
        })
    }
}

impl Drop for KeepAliveNotificationService {
    fn drop(&mut self) {
        if let (Some(inner), Some(tx)) = (self.inner.take(), self.handoff.take()) {
            let _ = tx.send(inner);
        }
    }
}

#[async_trait::async_trait]
impl sc_network::NotificationService for KeepAliveNotificationService {
    async fn open_substream(&mut self, peer: sc_network::PeerId) -> Result<(), ()> {
        match self.inner.as_mut() {
            Some(inner) => inner.open_substream(peer).await,
            None => Err(()),
        }
    }

    async fn close_substream(&mut self, peer: sc_network::PeerId) -> Result<(), ()> {
        match self.inner.as_mut() {
            Some(inner) => inner.close_substream(peer).await,
            None => Err(()),
        }
    }

    fn send_sync_notification(&mut self, peer: &sc_network::PeerId, notification: Vec<u8>) {
        if let Some(inner) = self.inner.as_mut() {
            inner.send_sync_notification(peer, notification);
        }
    }

    async fn send_async_notification(
        &mut self,
        peer: &sc_network::PeerId,
        notification: Vec<u8>,
    ) -> Result<(), sc_network::error::Error> {
        match self.inner.as_mut() {
            Some(inner) => inner.send_async_notification(peer, notification).await,
            None => Err(sc_network::error::Error::ChannelClosed),
        }
    }

    async fn set_handshake(&mut self, handshake: Vec<u8>) -> Result<(), ()> {
        match self.inner.as_mut() {
            Some(inner) => inner.set_handshake(handshake).await,
            None => Err(()),
        }
    }

    fn try_set_handshake(&mut self, handshake: Vec<u8>) -> Result<(), ()> {
        match self.inner.as_mut() {
            Some(inner) => inner.try_set_handshake(handshake),
            None => Err(()),
        }
    }

    async fn next_event(&mut self) -> Option<sc_network::service::traits::NotificationEvent> {
        match self.inner.as_mut() {
            Some(inner) => inner.next_event().await,
            None => None,
        }
    }

    fn clone(&mut self) -> Result<Box<dyn sc_network::NotificationService>, ()> {
        match self.inner.as_mut() {
            Some(inner) => inner.clone(),
            None => Err(()),
        }
    }

    fn protocol(&self) -> &sc_network::ProtocolName {
        &self.protocol
    }

    fn message_sink(&self, peer: &sc_network::PeerId) -> Option<Box<dyn sc_network::MessageSink>> {
        self.inner
            .as_ref()
            .and_then(|inner| inner.message_sink(peer))
    }
}

fn build_authority_safety_check(client: Arc<FullClient>) -> AuthoritySafetyChecker {
    use sc_client_api::StorageProvider;
    use sp_core::{
        hashing::{blake2_128, twox_128},
        storage::StorageKey,
    };

    fn map_key(pallet: &[u8], storage: &[u8], account: &[u8; 32]) -> StorageKey {
        let mut raw = Vec::with_capacity(80);
        raw.extend_from_slice(&twox_128(pallet));
        raw.extend_from_slice(&twox_128(storage));
        raw.extend_from_slice(&blake2_128(account));
        raw.extend_from_slice(account);
        StorageKey(raw)
    }

    Arc::new(move |authority_id| {
        let at = client.info().finalized_hash;

        let mut sudo_key = Vec::with_capacity(32);
        sudo_key.extend_from_slice(&twox_128(b"Sudo"));
        sudo_key.extend_from_slice(&twox_128(b"Key"));
        if let Some(data) = client
            .storage(at, &StorageKey(sudo_key))
            .map_err(|e| format!("failed to query Sudo::Key at finalized head: {e}"))?
            && data.0.as_slice() == authority_id.as_slice()
        {
            return Err(
                "authority_id matches live Sudo::Key; Sudo keys must never be imported into a \
                 validator host's pq-keystore"
                    .to_string(),
            );
        }

        if client
            .storage(at, &map_key(b"System", b"Account", authority_id))
            .map_err(|e| format!("failed to query System::Account at finalized head: {e}"))?
            .is_some()
        {
            return Err(
                "authority_id is already a funded or active System::Account; use a dedicated \
                 unfunded consensus session credential"
                    .to_string(),
            );
        }

        if client
            .storage(at, &map_key(b"HashedAccounts", b"Accounts", authority_id))
            .map_err(|e| {
                format!("failed to query HashedAccounts::Accounts at finalized head: {e}")
            })?
            .is_some()
        {
            return Err(
                "authority_id is already registered in HashedAccounts::Accounts as a spending \
                 wallet; derive a separate consensus session credential"
                    .to_string(),
            );
        }

        if client
            .storage(
                at,
                &map_key(b"HashedAccounts", b"MlDsaAccounts", authority_id),
            )
            .map_err(|e| {
                format!("failed to query HashedAccounts::MlDsaAccounts at finalized head: {e}")
            })?
            .is_some()
        {
            return Err(
                "authority_id is already registered in HashedAccounts::MlDsaAccounts as a spending \
                 wallet; derive a separate consensus session credential"
                    .to_string(),
            );
        }

        Ok(())
    })
}

fn init_pq_keystore(config: &Configuration) -> Result<Arc<PqKeystore>, ServiceError> {
    let keystore = match &config.keystore {
        sc_service::config::KeystoreConfig::Path { path, .. } => {
            let pq_dir = path
                .parent()
                .unwrap_or(path.as_path())
                .join(PQ_KEYSTORE_DIR_NAME);
            PqKeystore::open(pq_dir).map_err(ServiceError::Other)?
        }
        sc_service::config::KeystoreConfig::InMemory => PqKeystore::new_in_memory(),
    };

    // Auto-seed dev PQ authorities for local/dev testing (`--dev`, `--alice`, `--bob`, `--charlie`).
    if let Some(dev_seed) = config.dev_key_seed.as_deref() {
        use subtensor_pq_consensus::ConsensusKeyProfile;
        let chain_id = config.chain_spec.id();
        let dev_authority = match (chain_id, dev_seed) {
            ("pq_dev", "//Alice" | "//One") => Some((
                "//One",
                (
                    ConsensusKeyProfile::FixedMlDsa65,
                    ConsensusKeyProfile::FixedMlDsa65,
                ),
            )),
            ("pq_rotating_dev", "//Alice" | "//One") => Some((
                "//One",
                (
                    ConsensusKeyProfile::RotatingFalcon1024,
                    ConsensusKeyProfile::RotatingMlDsa65,
                ),
            )),
            ("pq_local", "//Bob") => Some((
                "//Bob",
                (
                    ConsensusKeyProfile::FixedMlDsa65,
                    ConsensusKeyProfile::FixedMlDsa65,
                ),
            )),
            ("pq_local", "//Charlie") => Some((
                "//Charlie",
                (
                    ConsensusKeyProfile::RotatingFalcon1024,
                    ConsensusKeyProfile::RotatingMlDsa65,
                ),
            )),
            (_, "//One") => Some((
                "//One",
                (
                    ConsensusKeyProfile::FixedMlDsa65,
                    ConsensusKeyProfile::FixedMlDsa65,
                ),
            )),
            (_, "//Two") => Some((
                "//Two",
                (
                    ConsensusKeyProfile::FixedFalcon1024,
                    ConsensusKeyProfile::FixedFalcon1024,
                ),
            )),
            (_, "//Three") => Some((
                "//Three",
                (
                    ConsensusKeyProfile::RotatingSr25519,
                    ConsensusKeyProfile::RotatingEd25519,
                ),
            )),
            _ => None,
        };
        if let Some((suri, (aura_profile, grandpa_profile))) = dev_authority
            && let Err(e) = keystore.seed_dev_authority(suri, aura_profile, grandpa_profile)
        {
            log::warn!(
                target: LOG_TARGET,
                "Failed to seed dev PQ authority {suri}: {e}"
            );
        }
    }

    Ok(Arc::new(keystore))
}
