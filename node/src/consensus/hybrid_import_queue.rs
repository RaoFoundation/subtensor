use crate::client::FullClient;
use crate::conditional_evm_block_import::ConditionalEVMBlockImport;
use crate::service::GrandpaBlockImport;
use fc_consensus::FrontierBlockImport;
use node_subtensor_runtime::{AuraId as AuraAuthorityId, opaque::Block};
use sc_client_api::AuxStore;
use sc_client_api::BlockOf;
use sc_client_api::UsageProvider;
use sc_consensus::BlockCheckParams;
use sc_consensus::BlockImport;
use sc_consensus::BlockImportParams;
use sc_consensus::BoxJustificationImport;
use sc_consensus::ImportResult;
use sc_consensus::Verifier;
use sc_consensus::{BasicQueue, DefaultImportQueue};
use sc_consensus_aura::AuraVerifier;
use sc_consensus_aura::CheckForEquivocation;
use sc_consensus_aura::CompatibilityMode;
use sc_consensus_babe::BabeBlockImport;
use sc_consensus_babe::BabeVerifier;
use sc_consensus_babe::Epoch;
use sc_consensus_epochs::SharedEpochChanges;
use sc_consensus_slots::InherentDataProviderExt;
use sc_telemetry::TelemetryHandle;
use sc_transaction_pool_api::OffchainTransactionPoolFactory;
use sp_api::{
    ApiError, ApiExt, ApiRef, CallApiAt, CallApiAtParams, ConstructRuntimeApi, ProvideRuntimeApi,
};
use sp_block_builder::BlockBuilder as BlockBuilderApi;
use sp_blockchain::{CachedHeaderMetadata, HeaderBackend, HeaderMetadata};
use sp_consensus::SelectChain;
use sp_consensus::error::Error as ConsensusError;
use sp_consensus_aura::AuraApi;
use sp_consensus_babe::AuthorityId as BabeAuthorityId;
use sp_consensus_babe::BABE_ENGINE_ID;
use sp_consensus_babe::BabeApi;
use sp_consensus_babe::BabeConfiguration;
use sp_core::H256;
use sp_inherents::CreateInherentDataProviders;
use sp_runtime::codec::{DecodeAll, Encode};
use sp_runtime::traits::{Block as BlockT, Header as HeaderT, NumberFor};
use sp_runtime::{Digest, DigestItem};
use sp_version::RuntimeVersion;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use substrate_prometheus_endpoint::Registry;
use subtensor_pq_consensus::AuraAuthorityPair;

/// Translate pre-500 `Vec<sp_consensus_aura::sr25519::AuthorityId>` return payloads from
/// `AuraApi_authorities` into hybrid `Vec<AuraAuthorityId>` so unmodified `sc-consensus-aura`
/// authoring and verification seamlessly span pre-500 and post-500 runtimes.
pub(crate) fn upgrade_legacy_aura_authorities(raw: &[u8]) -> Option<Vec<u8>> {
    if Vec::<AuraAuthorityId>::decode_all(&mut &raw[..]).is_ok() {
        return None;
    }
    let legacy = Vec::<sp_consensus_aura::sr25519::AuthorityId>::decode_all(&mut &raw[..]).ok()?;
    let upgraded: Vec<AuraAuthorityId> = legacy.into_iter().map(AuraAuthorityId::from).collect();
    Some(upgraded.encode())
}

/// Thin client adapter that transparently upgrades pre-500 `AuraApi_authorities` return values
/// (32-byte Sr25519 lists) into hybrid [`AuraAuthorityId`] lists, allowing standard
/// `sc_consensus_aura::{start_aura, build_verifier}` to sync historical blocks and author across
/// the spec-500 runtime upgrade boundary without SDK forks.
pub(crate) struct HybridAuraClient<C> {
    inner: Arc<C>,
}

impl<C> HybridAuraClient<C> {
    pub(crate) fn new(inner: Arc<C>) -> Self {
        Self { inner }
    }
}

impl<C> Clone for HybridAuraClient<C> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<C> BlockOf for HybridAuraClient<C> {
    type Type = Block;
}

impl<C: AuxStore> AuxStore for HybridAuraClient<C> {
    fn insert_aux<
        'a,
        'b: 'a,
        'c: 'a,
        I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
        D: IntoIterator<Item = &'a &'b [u8]>,
    >(
        &self,
        insert: I,
        delete: D,
    ) -> sp_blockchain::Result<()> {
        self.inner.insert_aux(insert, delete)
    }

    fn get_aux(&self, key: &[u8]) -> sp_blockchain::Result<Option<Vec<u8>>> {
        self.inner.get_aux(key)
    }
}

impl<C: HeaderBackend<Block>> HeaderBackend<Block> for HybridAuraClient<C> {
    fn header(&self, hash: H256) -> sp_blockchain::Result<Option<<Block as BlockT>::Header>> {
        self.inner.header(hash)
    }

    fn info(&self) -> sp_blockchain::Info<Block> {
        self.inner.info()
    }

    fn status(&self, hash: H256) -> sp_blockchain::Result<sp_blockchain::BlockStatus> {
        self.inner.status(hash)
    }

    fn number(&self, hash: H256) -> sp_blockchain::Result<Option<NumberFor<Block>>> {
        self.inner.number(hash)
    }

    fn hash(&self, number: NumberFor<Block>) -> sp_blockchain::Result<Option<H256>> {
        self.inner.hash(number)
    }
}

impl<C: HeaderMetadata<Block, Error = sp_blockchain::Error>> HeaderMetadata<Block>
    for HybridAuraClient<C>
{
    type Error = sp_blockchain::Error;

    fn header_metadata(&self, hash: H256) -> Result<CachedHeaderMetadata<Block>, Self::Error> {
        self.inner.header_metadata(hash)
    }

    fn insert_header_metadata(&self, hash: H256, header_metadata: CachedHeaderMetadata<Block>) {
        self.inner.insert_header_metadata(hash, header_metadata)
    }

    fn remove_header_metadata(&self, hash: H256) {
        self.inner.remove_header_metadata(hash)
    }
}

mod hybrid_aura_api {
    use node_subtensor_runtime::{AuraId as AuraAuthorityId, opaque::Block};
    use sp_api::impl_runtime_apis;
    use sp_runtime::traits::Block as BlockT;

    #[allow(dead_code)]
    struct StubRuntime;

    impl_runtime_apis! {
        impl sp_api::Core<Block> for StubRuntime {
            fn version() -> sp_version::RuntimeVersion {
                unimplemented!()
            }

            fn execute_block(_block: Block) {
                unimplemented!()
            }

            fn initialize_block(_header: &<Block as BlockT>::Header) -> sp_runtime::ExtrinsicInclusionMode {
                unimplemented!()
            }
        }

        impl sp_consensus_aura::AuraApi<Block, AuraAuthorityId> for StubRuntime {
            fn slot_duration() -> sp_consensus_aura::SlotDuration {
                unimplemented!()
            }

            fn authorities() -> Vec<AuraAuthorityId> {
                unimplemented!()
            }
        }

        impl sp_block_builder::BlockBuilder<Block> for StubRuntime {
            fn apply_extrinsic(_extrinsic: <Block as BlockT>::Extrinsic) -> sp_runtime::ApplyExtrinsicResult {
                unimplemented!()
            }

            fn finalize_block() -> <Block as BlockT>::Header {
                unimplemented!()
            }

            fn inherent_extrinsics(_data: sp_inherents::InherentData) -> Vec<<Block as BlockT>::Extrinsic> {
                unimplemented!()
            }

            fn check_inherents(
                _block: Block,
                _data: sp_inherents::InherentData,
            ) -> sp_inherents::CheckInherentsResult {
                unimplemented!()
            }
        }
    }
}

impl<C: CallApiAt<Block>> CallApiAt<Block> for HybridAuraClient<C> {
    type StateBackend = C::StateBackend;

    fn call_api_at(&self, params: CallApiAtParams<Block>) -> Result<Vec<u8>, ApiError> {
        if params.function == "AuraApi_authorities" {
            let has_unified = self
                .inner
                .runtime_version_at(params.at)?
                .api_version(
                    &<dyn node_subtensor_runtime::UnifiedAuraApi<Block> as sp_api::RuntimeApiInfo>::ID,
                )
                .is_some();
            if has_unified {
                return self.inner.call_api_at(CallApiAtParams {
                    function: "UnifiedAuraApi_unified_authorities",
                    ..params
                });
            }
            let raw = self.inner.call_api_at(params)?;
            if let Some(upgraded) = upgrade_legacy_aura_authorities(&raw) {
                return Ok(upgraded);
            }
            return Ok(raw);
        }
        self.inner.call_api_at(params)
    }

    fn runtime_version_at(&self, at_hash: H256) -> Result<RuntimeVersion, ApiError> {
        self.inner.runtime_version_at(at_hash)
    }

    fn state_at(&self, at: H256) -> Result<Self::StateBackend, ApiError> {
        self.inner.state_at(at)
    }

    fn initialize_extensions(
        &self,
        at: H256,
        extensions: &mut sp_externalities::Extensions,
    ) -> Result<(), ApiError> {
        self.inner.initialize_extensions(at, extensions)
    }
}

impl<C: CallApiAt<Block> + Send + Sync + 'static> ProvideRuntimeApi<Block> for HybridAuraClient<C> {
    type Api = <hybrid_aura_api::RuntimeApi as ConstructRuntimeApi<Block, Self>>::RuntimeApi;

    fn runtime_api(&self) -> ApiRef<'_, Self::Api> {
        <hybrid_aura_api::RuntimeApi as ConstructRuntimeApi<Block, Self>>::construct_runtime_api(
            self,
        )
    }
}

/// Resolver used by [`HybridVerifier`] to lazily initialize or refresh BABE handoff state from
/// the parent block of an incoming BABE-digest block.
pub type BabeHandoffResolver = Arc<
    dyn Fn(H256) -> Result<(BabeConfiguration, SharedEpochChanges<Block, Epoch>), String>
        + Send
        + Sync,
>;

type ConditionalBabeBlockImport = ConditionalEVMBlockImport<
    Block,
    BabeBlockImport<Block, FullClient, GrandpaBlockImport>,
    FrontierBlockImport<Block, BabeBlockImport<Block, FullClient, GrandpaBlockImport>, FullClient>,
>;

#[derive(Clone)]
struct InitializedBabeHandoff {
    block_import: ConditionalBabeBlockImport,
    config: BabeConfiguration,
    epoch_changes: SharedEpochChanges<Block, Epoch>,
}

struct BabeHandoffCache<T> {
    /// Pinned only once a BABE block is finalized on the canonical chain, ensuring unfinalized
    /// competing Aura forks cannot pin a non-canonical authority set based on import order.
    pinned: Option<T>,
    /// Next compact branch identifier assigned to a distinct SCALE-encoded `BabeConfiguration`.
    next_branch_id: u64,
    /// Maps SCALE-encoded `BabeConfiguration` to its compact branch identifier.
    config_ids: HashMap<Vec<u8>, u64>,
    /// Branch-scoped candidates keyed by compact branch identifier.
    candidates: HashMap<u64, T>,
    /// Unfinalized imported BABE blocks mapped to their compact branch identifier so child BABE
    /// blocks stay bound to their parent branch's epoch state until finality settles the handoff.
    imported_blocks: HashMap<H256, u64>,
    /// Height-indexed unfinalized BABE blocks so advancing finality drains each height at most
    /// once in amortized O(1) time instead of rescanning the unfinalized backlog.
    blocks_by_height: BTreeMap<NumberFor<Block>, Vec<(H256, u64)>>,
    /// Highest `finalized_number` already drained from `blocks_by_height`.
    last_checked_finalized: Option<NumberFor<Block>>,
}

impl<T> Default for BabeHandoffCache<T> {
    fn default() -> Self {
        Self {
            pinned: None,
            next_branch_id: 0,
            config_ids: HashMap::new(),
            candidates: HashMap::new(),
            imported_blocks: HashMap::new(),
            blocks_by_height: BTreeMap::new(),
            last_checked_finalized: None,
        }
    }
}

impl<T: Clone> BabeHandoffCache<T> {
    fn pin_branch(&mut self, branch_id: u64) -> bool {
        if let Some(active) = self.candidates.remove(&branch_id) {
            self.pinned = Some(active);
            self.config_ids.clear();
            self.candidates.clear();
            self.imported_blocks.clear();
            self.blocks_by_height.clear();
            return true;
        }
        false
    }

    fn insert_candidate(&mut self, config_key: Vec<u8>, value: T) -> u64 {
        if let Some(&existing_id) = self.config_ids.get(&config_key) {
            self.candidates.entry(existing_id).or_insert(value);
            return existing_id;
        }
        let branch_id = self.next_branch_id;
        self.next_branch_id = self.next_branch_id.saturating_add(1);
        self.config_ids.insert(config_key, branch_id);
        self.candidates.insert(branch_id, value);
        branch_id
    }

    fn get_candidate(&self, config_key: &[u8]) -> Option<T> {
        let branch_id = self.config_ids.get(config_key)?;
        self.candidates.get(branch_id).cloned()
    }

    /// Drain tracked BABE heights at or below `finalized_number` when finality advances,
    /// promoting any canonical finalized BABE block to `pinned` and pruning stale forks.
    /// Returns immediately in O(1) when `finalized_number` has not advanced or no tracked
    /// height is finalized yet.
    fn advance_finality<F>(&mut self, finalized_number: NumberFor<Block>, mut canonical_hash: F)
    where
        F: FnMut(NumberFor<Block>) -> Option<H256>,
    {
        if self.pinned.is_some()
            || self
                .last_checked_finalized
                .is_some_and(|checked| finalized_number <= checked)
        {
            return;
        }
        self.last_checked_finalized = Some(finalized_number);

        let Some(&lowest_height) = self.blocks_by_height.keys().next() else {
            return;
        };
        if lowest_height > finalized_number {
            return;
        }

        let remaining = match finalized_number.checked_add(1) {
            Some(next) => self.blocks_by_height.split_off(&next),
            None => BTreeMap::new(),
        };
        let finalized_heights = std::mem::replace(&mut self.blocks_by_height, remaining);
        for (height, entries) in finalized_heights {
            let canonical = canonical_hash(height);
            for (hash, branch_id) in entries {
                self.imported_blocks.remove(&hash);
                if canonical == Some(hash) && self.pin_branch(branch_id) {
                    return;
                }
            }
        }
    }

    fn resolve_existing(&self, parent_hash: H256) -> Option<T> {
        if let Some(pinned) = self.pinned.as_ref() {
            return Some(pinned.clone());
        }
        let branch_id = self.imported_blocks.get(&parent_hash)?;
        self.candidates.get(branch_id).cloned()
    }

    fn record_imported<F>(
        &mut self,
        block_hash: H256,
        block_number: NumberFor<Block>,
        config_key: &[u8],
        finalized_number: NumberFor<Block>,
        mut canonical_hash: F,
    ) where
        F: FnMut(NumberFor<Block>) -> Option<H256>,
    {
        if self.pinned.is_some() {
            return;
        }
        let Some(&branch_id) = self.config_ids.get(config_key) else {
            return;
        };
        if block_number <= finalized_number {
            if canonical_hash(block_number) == Some(block_hash) {
                self.pin_branch(branch_id);
            }
            return;
        }
        if self.imported_blocks.insert(block_hash, branch_id).is_none() {
            self.blocks_by_height
                .entry(block_number)
                .or_default()
                .push((block_hash, branch_id));
        }
    }
}

/// Shared branch-scoped lazy BABE handoff state used by both [`HybridBlockImport`] and
/// [`HybridVerifier`].
///
/// Nodes starting while non-Sr25519 Aura authorities are active still boot cleanly, evaluate
/// BABE handoff eligibility against each incoming block's parent branch, and keep competing
/// unfinalized handoff branches isolated until finality settles the canonical BABE chain.
#[derive(Clone)]
struct BabeHandoffState {
    client: Arc<FullClient>,
    grandpa_block_import: GrandpaBlockImport,
    skip_history_backfill: bool,
    cache: Arc<Mutex<BabeHandoffCache<InitializedBabeHandoff>>>,
}

const BABE_EPOCH_CHANGES_KEY: &[u8] = b"babe_epoch_changes";
const BABE_EPOCH_CHANGES_VERSION_KEY: &[u8] = b"babe_epoch_changes_version";
const BABE_EPOCH_CHANGES_CURRENT_VERSION: u32 = 3;

fn persist_babe_epoch_changes(
    client: &FullClient,
    epoch_changes: &SharedEpochChanges<Block, sc_consensus_babe::Epoch>,
) {
    let encoded = epoch_changes.shared_data().encode();
    let version = BABE_EPOCH_CHANGES_CURRENT_VERSION.encode();
    if let Err(err) = client.insert_aux(
        &[
            (BABE_EPOCH_CHANGES_KEY, encoded.as_slice()),
            (BABE_EPOCH_CHANGES_VERSION_KEY, version.as_slice()),
        ],
        &[],
    ) {
        log::warn!("Failed to persist canonical BABE epoch changes: {err}");
    }
}

impl BabeHandoffState {
    fn new(
        client: Arc<FullClient>,
        grandpa_block_import: GrandpaBlockImport,
        skip_history_backfill: bool,
    ) -> Self {
        Self {
            client,
            grandpa_block_import,
            skip_history_backfill,
            cache: Arc::new(Mutex::new(BabeHandoffCache::default())),
        }
    }

    fn resolve_for_parent(&self, parent_hash: H256) -> Result<InitializedBabeHandoff, String> {
        let finalized_number = self.client.info().finalized_number;
        {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let was_pinned = guard.pinned.is_some();
            guard.advance_finality(finalized_number, |n| self.client.hash(n).ok().flatten());
            if !was_pinned && let Some(pinned) = guard.pinned.as_ref() {
                persist_babe_epoch_changes(&self.client, &pinned.epoch_changes);
            }
            if let Some(existing) = guard.resolve_existing(parent_hash) {
                return Ok(existing);
            }
        }

        let Some(babe_config) = expected_babe_configuration_at(&self.client, parent_hash)
            .map_err(|err| format!("Failed to query BABE handoff configuration: {err}"))?
        else {
            return Err(String::from(
                "BABE handoff requires Sr25519 Aura authorities; non-Sr25519 authority present",
            ));
        };

        let key = babe_config.encode();
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_pinned = guard.pinned.is_some();
        guard.advance_finality(finalized_number, |n| self.client.hash(n).ok().flatten());
        if !was_pinned && let Some(pinned) = guard.pinned.as_ref() {
            persist_babe_epoch_changes(&self.client, &pinned.epoch_changes);
        }
        if let Some(existing) = guard.resolve_existing(parent_hash) {
            return Ok(existing);
        }
        if let Some(existing) = guard.get_candidate(&key) {
            return Ok(existing);
        }

        let (babe_import, babe_link) = sc_consensus_babe::block_import(
            babe_config.clone(),
            self.grandpa_block_import.clone(),
            self.client.clone(),
        )
        .map_err(|err| format!("Failed to initialize BABE block import: {err}"))?;
        let block_import = ConditionalEVMBlockImport::new(
            babe_import.clone(),
            FrontierBlockImport::new(babe_import, self.client.clone()),
            self.skip_history_backfill,
        );
        let initialized = InitializedBabeHandoff {
            block_import,
            config: babe_config,
            epoch_changes: babe_link.epoch_changes().clone(),
        };
        guard.insert_candidate(key, initialized.clone());
        Ok(initialized)
    }

    fn record_imported(
        &self,
        block_hash: H256,
        block_number: NumberFor<Block>,
        active: &InitializedBabeHandoff,
    ) {
        let info = self.client.info();
        let finalized_number = info.finalized_number;
        let best_hash = info.best_hash;
        let key = active.config.encode();
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_pinned = guard.pinned.is_some();
        guard.advance_finality(finalized_number, |n| self.client.hash(n).ok().flatten());
        guard.record_imported(block_hash, block_number, &key, finalized_number, |n| {
            self.client.hash(n).ok().flatten()
        });
        // Ensure a losing/competing handoff branch never leaves its epoch tree overwriting
        // canonical epoch history on disk under `babe_epoch_changes`.
        if let Some(pinned) = guard.pinned.as_ref() {
            if !was_pinned || pinned.config.encode() != key {
                persist_babe_epoch_changes(&self.client, &pinned.epoch_changes);
            }
        } else if let Some(best_branch) = guard.resolve_existing(best_hash)
            && best_branch.config.encode() != key
        {
            persist_babe_epoch_changes(&self.client, &best_branch.epoch_changes);
        }
    }
}

/// Derive a [`BabeConfiguration`] from an Aura authority list, returning `None` if any authority
/// is not classical Sr25519.
pub(crate) fn babe_configuration_from_aura_authorities(
    authorities: Vec<AuraAuthorityId>,
    slot_duration: u64,
) -> Option<BabeConfiguration> {
    let babe_authorities = authorities
        .into_iter()
        .map(|a| a.as_sr25519().map(|sr| (BabeAuthorityId::from(sr), 1)))
        .collect::<Option<Vec<_>>>()?;
    let epoch_config = node_subtensor_runtime::BABE_GENESIS_EPOCH_CONFIG;
    Some(BabeConfiguration {
        slot_duration,
        epoch_length: node_subtensor_runtime::EPOCH_DURATION_IN_SLOTS,
        c: epoch_config.c,
        authorities: babe_authorities,
        randomness: Default::default(),
        allowed_slots: epoch_config.allowed_slots,
    })
}

/// Resolve the expected BABE configuration at the handoff `parent_hash` (falling back to best or
/// genesis state only when `parent_hash` state is unavailable, such as during warp sync).
/// Returns `Ok(None)` when the active Aura authority set contains any non-Sr25519 key.
pub(crate) fn expected_babe_configuration_at<C>(
    client: &Arc<C>,
    parent_hash: H256,
) -> sp_blockchain::Result<Option<BabeConfiguration>>
where
    C: AuxStore
        + CallApiAt<Block>
        + ProvideRuntimeApi<Block>
        + UsageProvider<Block>
        + Send
        + Sync
        + 'static,
    C::Api: BabeApi<Block> + ApiExt<Block>,
{
    let at_hash = if client.state_at(parent_hash).is_ok() {
        parent_hash
    } else if client.usage_info().chain.finalized_state.is_some() {
        client.usage_info().chain.best_hash
    } else {
        client.usage_info().chain.genesis_hash
    };

    let babe_api = client.runtime_api();
    match babe_api.api_version::<dyn BabeApi<Block>>(at_hash) {
        Ok(Some(1)) =>
        {
            #[allow(deprecated)]
            if let Ok(cfg) = babe_api.configuration_before_version_2(at_hash) {
                let cfg: BabeConfiguration = cfg.into();
                if !cfg.authorities.is_empty() {
                    return Ok(Some(cfg));
                }
            }
        }
        Ok(Some(2)) => {
            if let Ok(cfg) = babe_api.configuration(at_hash)
                && !cfg.authorities.is_empty()
            {
                return Ok(Some(cfg));
            }
        }
        _ => {}
    }

    let compat_client = HybridAuraClient::new(client.clone());
    let runtime_api = compat_client.runtime_api();
    let authorities = runtime_api.authorities(at_hash)?;
    let slot_duration = runtime_api.slot_duration(at_hash)?.as_millis();
    let config = babe_configuration_from_aura_authorities(authorities, slot_duration);
    if config.is_none() {
        log::debug!(
            "Non-Sr25519 Aura authority active at {at_hash:?}; BABE handoff disabled for this authority set"
        );
    }
    Ok(config)
}

/// `BlockImport` implementation that supports importing both Aura and Babe blocks.
#[derive(Clone)]
pub struct HybridBlockImport {
    inner_aura: ConditionalEVMBlockImport<
        Block,
        GrandpaBlockImport,
        FrontierBlockImport<Block, GrandpaBlockImport, FullClient>,
    >,
    babe_handoff: BabeHandoffState,
    client: Arc<FullClient>,
}

impl HybridBlockImport {
    pub fn new(
        client: Arc<FullClient>,
        grandpa_block_import: GrandpaBlockImport,
        skip_history_backfill: bool,
    ) -> Self {
        let inner_aura = ConditionalEVMBlockImport::new(
            grandpa_block_import.clone(),
            FrontierBlockImport::new(grandpa_block_import.clone(), client.clone()),
            skip_history_backfill,
        );
        let babe_handoff =
            BabeHandoffState::new(client.clone(), grandpa_block_import, skip_history_backfill);

        HybridBlockImport {
            inner_aura,
            babe_handoff,
            client,
        }
    }

    pub fn babe_handoff_resolver(&self) -> BabeHandoffResolver {
        let handoff = self.babe_handoff.clone();
        Arc::new(move |parent_hash| {
            handoff
                .resolve_for_parent(parent_hash)
                .map(|initialized| (initialized.config, initialized.epoch_changes))
        })
    }
}

#[async_trait::async_trait]
impl BlockImport<Block> for HybridBlockImport {
    type Error = ConsensusError;

    async fn check_block(
        &self,
        block: BlockCheckParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        // The Babe and Aura `BlockImport` implementations both defer to the inner
        // client's `check_block` implementation defined here:
        // https://github.com/RaoFoundation/polkadot-sdk/blob/d13f915d8a1f55af53fd51fdb4544c47badddc7e/substrate/client/service/src/client/client.rs#L1748.
        self.client.check_block(block).await.map_err(Into::into)
    }

    async fn import_block(
        &self,
        block: BlockImportParams<Block>,
    ) -> Result<ImportResult, Self::Error> {
        if is_babe_digest(block.header.digest()) {
            let block_hash = block.post_hash();
            let block_number = *block.post_header().number();
            let initialized = self
                .babe_handoff
                .resolve_for_parent(*block.header.parent_hash())
                .map_err(ConsensusError::ClientImport)?;
            let res = initialized
                .block_import
                .import_block(block)
                .await
                .map_err(ConsensusError::from)?;
            if matches!(res, ImportResult::Imported(_)) {
                self.babe_handoff
                    .record_imported(block_hash, block_number, &initialized);
            }
            Ok(res)
        } else {
            self.inner_aura
                .import_block(block)
                .await
                .map_err(Into::into)
        }
    }
}

/// `Verifier` implementation that supports verifying both Aura (pre-500 Sr25519 and post-500
/// hybrid 11-key-type) and Babe blocks.
struct HybridVerifier<C, CIDP, SC> {
    inner_aura: AuraVerifier<HybridAuraClient<C>, AuraAuthorityPair, CIDP, NumberFor<Block>>,
    client: Arc<C>,
    select_chain: SC,
    create_inherent_data_providers: CIDP,
    telemetry: Option<TelemetryHandle>,
    offchain_tx_pool_factory: OffchainTransactionPoolFactory<Block>,
    babe_handoff: BabeHandoffResolver,
    babe_verifiers: Mutex<HashMap<Vec<u8>, Arc<BabeVerifier<Block, C, SC, CIDP>>>>,
}

impl<C, CIDP, SC> HybridVerifier<C, CIDP, SC>
where
    CIDP: CreateInherentDataProviders<Block, ()> + Send + Sync + Clone,
    CIDP::InherentDataProviders: InherentDataProviderExt + Send + Sync,
    C: ProvideRuntimeApi<Block>
        + CallApiAt<Block>
        + Send
        + Sync
        + sc_client_api::backend::AuxStore
        + 'static,
    C::Api: BlockBuilderApi<Block>
        + BabeApi<Block>
        + AuraApi<Block, sp_consensus_aura::sr25519::AuthorityId>
        + ApiExt<Block>,
    C: HeaderBackend<Block> + HeaderMetadata<Block, Error = sp_blockchain::Error>,
    SC: SelectChain<Block> + Clone + 'static,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Arc<C>,
        create_inherent_data_providers: CIDP,
        telemetry: Option<TelemetryHandle>,
        check_for_equivocation: CheckForEquivocation,
        compatibility_mode: sc_consensus_aura::CompatibilityMode<NumberFor<Block>>,
        select_chain: SC,
        babe_handoff: BabeHandoffResolver,
        offchain_tx_pool_factory: OffchainTransactionPoolFactory<Block>,
    ) -> Self {
        let aura_client = Arc::new(HybridAuraClient::new(client.clone()));
        let aura_params =
            sc_consensus_aura::BuildVerifierParams::<HybridAuraClient<C>, CIDP, NumberFor<Block>> {
                client: aura_client,
                create_inherent_data_providers: create_inherent_data_providers.clone(),
                telemetry: telemetry.clone(),
                check_for_equivocation,
                compatibility_mode,
            };
        let inner_aura = sc_consensus_aura::build_verifier::<
            AuraAuthorityPair,
            HybridAuraClient<C>,
            CIDP,
            NumberFor<Block>,
        >(aura_params);

        HybridVerifier {
            inner_aura,
            client,
            select_chain,
            create_inherent_data_providers,
            telemetry,
            offchain_tx_pool_factory,
            babe_handoff,
            babe_verifiers: Mutex::new(HashMap::new()),
        }
    }
}

#[async_trait::async_trait]
impl<C, CIDP, SC> Verifier<Block> for HybridVerifier<C, CIDP, SC>
where
    C: ProvideRuntimeApi<Block>
        + CallApiAt<Block>
        + Send
        + Sync
        + sc_client_api::backend::AuxStore
        + 'static,
    C::Api: BlockBuilderApi<Block>
        + BabeApi<Block>
        + AuraApi<Block, sp_consensus_aura::sr25519::AuthorityId>
        + ApiExt<Block>,
    C: HeaderBackend<Block> + HeaderMetadata<Block, Error = sp_blockchain::Error>,
    CIDP: CreateInherentDataProviders<Block, ()> + Send + Sync + Clone,
    CIDP::InherentDataProviders: InherentDataProviderExt + Send + Sync,
    SC: SelectChain<Block> + Clone + 'static,
{
    async fn verify(
        &self,
        block: BlockImportParams<Block>,
    ) -> Result<BlockImportParams<Block>, String> {
        let number: NumberFor<Block> = *block.post_header().number();
        log::debug!("Verifying block: {number:?}");
        if is_babe_digest(block.header.digest()) {
            let (babe_config, epoch_changes) = (self.babe_handoff)(*block.header.parent_hash())?;
            let key = babe_config.encode();
            let verifier = {
                let mut verifiers = self
                    .babe_verifiers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                verifiers
                    .entry(key)
                    .or_insert_with(|| {
                        Arc::new(BabeVerifier::new(
                            self.client.clone(),
                            self.select_chain.clone(),
                            self.create_inherent_data_providers.clone(),
                            babe_config,
                            epoch_changes,
                            self.telemetry.clone(),
                            self.offchain_tx_pool_factory.clone(),
                        ))
                    })
                    .clone()
            };
            verifier.verify(block).await
        } else {
            self.inner_aura.verify(block).await
        }
    }
}

/// Parameters for our [`import_queue`].
pub struct HybridImportQueueParams<'a, I, C, S, CIDP, SC> {
    /// The block import to use.
    pub block_import: I,
    /// The justification import.
    pub justification_import: Option<BoxJustificationImport<Block>>,
    /// The client to interact with the chain.
    pub client: Arc<C>,
    /// Something that can create the inherent data providers.
    pub create_inherent_data_providers: CIDP,
    /// The spawner to spawn background tasks.
    pub spawner: &'a S,
    /// The prometheus registry.
    pub registry: Option<&'a Registry>,
    /// Should we check for equivocation?
    pub check_for_equivocation: CheckForEquivocation,
    /// Telemetry instance used to report telemetry metrics.
    pub telemetry: Option<TelemetryHandle>,
    /// Compatibility mode that should be used.
    ///
    /// If in doubt, use `Default::default()`.
    pub compatibility_mode: CompatibilityMode<NumberFor<Block>>,
    /// SelectChain strategy to use.
    pub select_chain: SC,
    /// Lazy BABE handoff resolver queried from the handoff parent block when a BABE-digest block
    /// arrives.
    pub babe_handoff: BabeHandoffResolver,
    /// The offchain transaction pool factory.
    pub offchain_tx_pool_factory: OffchainTransactionPoolFactory<Block>,
}

/// Start a hybrid import queue that supports importing both Aura and Babe blocks.
pub fn import_queue<I, C, S, CIDP, SC>(
    params: HybridImportQueueParams<I, C, S, CIDP, SC>,
) -> Result<DefaultImportQueue<Block>, sp_consensus::Error>
where
    C::Api: BlockBuilderApi<Block>
        + BabeApi<Block>
        + AuraApi<Block, sp_consensus_aura::sr25519::AuthorityId>
        + ApiExt<Block>,
    C: 'static
        + ProvideRuntimeApi<Block>
        + CallApiAt<Block>
        + BlockOf
        + Send
        + Sync
        + AuxStore
        + UsageProvider<Block>
        + HeaderBackend<Block>
        + HeaderMetadata<Block, Error = sp_blockchain::Error>,
    I: BlockImport<Block, Error = ConsensusError> + Send + Sync + 'static,
    S: sp_core::traits::SpawnEssentialNamed,
    CIDP: CreateInherentDataProviders<Block, ()> + Sync + Send + Clone + 'static,
    CIDP::InherentDataProviders: InherentDataProviderExt + Send + Sync,
    SC: SelectChain<Block> + Clone + 'static,
{
    let verifier = HybridVerifier::<C, CIDP, SC>::new(
        params.client,
        params.create_inherent_data_providers,
        params.telemetry,
        params.check_for_equivocation,
        params.compatibility_mode,
        params.select_chain,
        params.babe_handoff,
        params.offchain_tx_pool_factory,
    );

    Ok(BasicQueue::new(
        verifier,
        Box::new(params.block_import),
        params.justification_import,
        params.spawner,
        params.registry,
    ))
}

fn is_babe_digest(digest: &Digest) -> bool {
    digest
        .logs()
        .iter()
        .any(|d| matches!(d, DigestItem::PreRuntime(engine_id, _) if engine_id == &BABE_ENGINE_ID))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use sp_core::sr25519;
    use subtensor_pq_consensus::mldsa65;

    #[test]
    fn upgrades_legacy_32byte_aura_authorities_and_passes_through_hybrid() {
        let sr1 = sr25519::Public::from_raw([1u8; 32]);
        let sr2 = sr25519::Public::from_raw([2u8; 32]);
        let legacy: Vec<sp_consensus_aura::sr25519::AuthorityId> = vec![sr1.into(), sr2.into()];
        let legacy_encoded = legacy.encode();

        let upgraded = upgrade_legacy_aura_authorities(&legacy_encoded)
            .expect("legacy 32-byte authorities must be upgraded");
        let decoded = Vec::<AuraAuthorityId>::decode_all(&mut upgraded.as_slice())
            .expect("upgraded payload must decode as Vec<AuraAuthorityId>");
        assert_eq!(
            decoded,
            vec![
                AuraAuthorityId::from_sr25519(sr1),
                AuraAuthorityId::from_sr25519(sr2),
            ]
        );

        // Already-hybrid lists (both Sr25519 and ML-DSA-65) pass through untouched.
        let pq = mldsa65::Pair::from_seed([9u8; 32]).public();
        let hybrid = vec![
            AuraAuthorityId::from_sr25519(sr1),
            AuraAuthorityId::from_mldsa65(pq),
        ];
        assert!(upgrade_legacy_aura_authorities(&hybrid.encode()).is_none());
    }

    #[test]
    fn babe_handoff_config_tracks_sr25519_eligibility_dynamically() {
        let sr1 = sr25519::Public::from_raw([1u8; 32]);
        let sr2 = sr25519::Public::from_raw([2u8; 32]);
        let pq = mldsa65::Pair::from_seed([9u8; 32]).public();

        // Any non-Sr25519 Aura authority disables BABE handoff for that authority set.
        assert!(
            babe_configuration_from_aura_authorities(
                vec![
                    AuraAuthorityId::from_sr25519(sr1),
                    AuraAuthorityId::from_mldsa65(pq),
                ],
                12_000,
            )
            .is_none()
        );

        // Rotating back to an all-Sr25519 set re-enables BABE handoff cleanly.
        let cfg = babe_configuration_from_aura_authorities(
            vec![
                AuraAuthorityId::from_sr25519(sr1),
                AuraAuthorityId::from_sr25519(sr2),
            ],
            12_000,
        )
        .expect("all-Sr25519 authority set must yield a BABE configuration");
        assert_eq!(cfg.slot_duration, 12_000);
        assert_eq!(
            cfg.authorities,
            vec![
                (BabeAuthorityId::from(sr1), 1),
                (BabeAuthorityId::from(sr2), 1),
            ]
        );
    }

    #[test]
    fn babe_handoff_cache_stays_branch_scoped_until_finality() {
        let mut cache = BabeHandoffCache::<&'static str>::default();
        let key_a = vec![1u8];
        let key_b = vec![2u8];
        cache.insert_candidate(key_a.clone(), "branch_a");
        cache.insert_candidate(key_b.clone(), "branch_b");

        let aura_parent_a = H256::repeat_byte(0x10);
        let aura_parent_b = H256::repeat_byte(0x20);
        let stale_fork = H256::repeat_byte(0x99);
        let babe_a1 = H256::repeat_byte(0xa1);
        let babe_b1 = H256::repeat_byte(0xb1);

        // Importing unfinalized BABE blocks must NOT pin globally and must NOT rescan while
        // local finality remains stationary.
        let mut lookups = 0usize;
        cache.record_imported(stale_fork, 99, &key_a, 98, |_| {
            lookups += 1;
            None
        });
        cache.record_imported(babe_a1, 100, &key_a, 98, |_| {
            lookups += 1;
            None
        });
        cache.advance_finality(98, |_| {
            lookups += 1;
            None
        });
        cache.advance_finality(98, |_| {
            lookups += 1;
            None
        });
        assert_eq!(
            lookups, 0,
            "stationary or below-lowest-height finality must not query canonical hashes"
        );
        assert!(cache.pinned.is_none());

        // Children of babe_a1 follow branch A, while competing Aura parent B remains unpinned.
        assert_eq!(cache.resolve_existing(babe_a1), Some("branch_a"));
        assert_eq!(cache.resolve_existing(aura_parent_a), None);
        assert_eq!(cache.resolve_existing(aura_parent_b), None);

        // Advancing finality past height 99 with a different canonical hash prunes stale_fork.
        cache.advance_finality(99, |n| {
            lookups += 1;
            (n == 99).then_some(H256::repeat_byte(0xee))
        });
        assert_eq!(lookups, 1);
        assert!(cache.pinned.is_none());
        assert_eq!(cache.resolve_existing(stale_fork), None);
        assert_eq!(cache.resolve_existing(babe_a1), Some("branch_a"));

        // Importing a competing BABE block on branch B keeps both branches isolated.
        cache.record_imported(babe_b1, 100, &key_b, 99, |_| {
            lookups += 1;
            None
        });
        assert_eq!(cache.resolve_existing(babe_a1), Some("branch_a"));
        assert_eq!(cache.resolve_existing(babe_b1), Some("branch_b"));

        // Once branch B finalizes at block 100, branch B pins and competing state is pruned.
        cache.advance_finality(100, |n| {
            lookups += 1;
            (n == 100).then_some(babe_b1)
        });
        assert_eq!(lookups, 2);
        assert_eq!(cache.pinned, Some("branch_b"));
        assert!(cache.config_ids.is_empty());
        assert!(cache.candidates.is_empty());
        assert!(cache.imported_blocks.is_empty());
        assert!(cache.blocks_by_height.is_empty());
        assert_eq!(cache.resolve_existing(babe_a1), Some("branch_b"));
        assert_eq!(cache.resolve_existing(aura_parent_b), Some("branch_b"));
    }
}
