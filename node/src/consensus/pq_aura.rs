//! Post-quantum and rotating Aura block verifier and slot-based block authoring engine.
//!
//! Works alongside classical `sc-consensus-aura` and future `sc-consensus-babe` inside
//! [`crate::consensus::hybrid_import_queue`]:
//! - Before `PqAuraActive` is enabled on-chain, classical Aura authors and verifies blocks unchanged.
//! - Once `PqAuraActive` is enabled (from genesis or via live runtime cutover), this engine
//!   authors and verifies blocks sealed with pure ML-DSA-65, Falcon-512, Falcon-1024, or
//!   rotating Sr25519/Ed25519 keys without restarting the node.

use crate::pq_keystore::PqKeystore;
use codec::{Decode, Encode};
use sc_consensus::{
    BlockImport, BlockImportParams, ForkChoiceStrategy, StateAction, StorageChanges, Verifier,
};
use sc_consensus_slots::InherentDataProviderExt;
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_block_builder::BlockBuilder as BlockBuilderApi;
use sp_blockchain::HeaderBackend;
use sp_consensus::{BlockOrigin, Environment, Proposer, SelectChain, SyncOracle};
use sp_consensus_slots::SlotDuration;
use sp_core::crypto::KeyTypeId;
use sp_inherents::{CreateInherentDataProviders, InherentDataProvider};
use sp_keystore::{Error as KeystoreError, Keystore, KeystorePtr};
use sp_runtime::{
    Digest, DigestItem,
    traits::{Block as BlockT, Header as HeaderT, Zero},
};
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtensor_pq_consensus::{
    ConsensusRole, PQ_AURA_ENGINE_ID, PqAuraApi, PqAuraPreDigest, PqAuraSeal, PqGrandpaApi,
    verify_aura_seal,
};

const LOG_TARGET: &str = "pq-aura";

/// Returns `true` when the block header contains a `PQ_AURA_ENGINE_ID` pre-runtime digest.
pub fn is_pq_aura_digest(digest: &Digest) -> bool {
    digest.logs().iter().any(|item| {
        matches!(
            item,
            DigestItem::PreRuntime(engine_id, _) if *engine_id == PQ_AURA_ENGINE_ID
        )
    })
}

/// Extract and decode the [`PqAuraPreDigest`] from a header digest.
pub fn extract_pre_digest(digest: &Digest) -> Result<PqAuraPreDigest, String> {
    let raw = digest
        .logs()
        .iter()
        .find_map(|item| match item {
            DigestItem::PreRuntime(engine_id, data) if *engine_id == PQ_AURA_ENGINE_ID => {
                Some(data.as_slice())
            }
            _ => None,
        })
        .ok_or_else(|| "missing PQ Aura pre-runtime digest".to_string())?;
    PqAuraPreDigest::decode(&mut &raw[..])
        .map_err(|e| format!("failed to decode PQ Aura pre-runtime digest: {e}"))
}

/// Query whether `PqAuraActive` is enabled at `parent_hash`, returning `Ok(false)` on
/// pre-upgrade historical runtimes that did not yet implement `PqAuraApi`.
pub fn is_pq_aura_active_at<B, C>(client: &C, parent_hash: B::Hash) -> Result<bool, String>
where
    B: BlockT,
    C: ProvideRuntimeApi<B>,
    C::Api: PqAuraApi<B> + ApiExt<B>,
{
    let api = client.runtime_api();
    let has_api = api
        .has_api::<dyn PqAuraApi<B>>(parent_hash)
        .map_err(|e| format!("runtime API error checking PqAuraApi support: {e}"))?;
    if !has_api {
        return Ok(false);
    }
    api.is_pq_aura_active(parent_hash)
        .map_err(|e| format!("runtime API error querying is_pq_aura_active: {e}"))
}

/// Verify a PQ/rotating Aura pre-header (without trailing seal) and its encoded seal bytes
/// against on-chain parent state: activation flag, slot non-zero & parent-slot monotonicity,
/// slot ownership, pre-digest/seal agreement, and pure PQ / rotating signature verification.
pub fn verify_pq_aura_pre_header_and_seal<B, C>(
    client: &C,
    pre_header: &B::Header,
    seal_bytes: &[u8],
) -> Result<(PqAuraPreDigest, SlotDuration), String>
where
    B: BlockT,
    B::Hash: AsRef<[u8]>,
    C: ProvideRuntimeApi<B> + HeaderBackend<B>,
    C::Api: PqAuraApi<B> + ApiExt<B>,
{
    let parent_hash = *pre_header.parent_hash();
    let seal = PqAuraSeal::decode(&mut &seal_bytes[..])
        .map_err(|e| format!("failed to decode PQ Aura seal: {e}"))?;

    let pre = extract_pre_digest(pre_header.digest())?;
    if pre.authority_id != seal.authority_id
        || pre.generation != seal.generation
        || pre.next_commitment != seal.next_commitment
    {
        return Err("PQ Aura pre-digest does not match seal fields".to_string());
    }
    if pre.slot == 0 {
        return Err("PQ Aura block slot must be non-zero".to_string());
    }

    let parent_header = client
        .header(parent_hash)
        .map_err(|e| format!("failed to load parent header {parent_hash:?}: {e}"))?;
    if let Some(parent_header) = parent_header
        && is_pq_aura_digest(parent_header.digest())
    {
        let parent_pre = extract_pre_digest(parent_header.digest())?;
        if pre.slot <= parent_pre.slot {
            return Err(format!(
                "PQ Aura slot {} is not strictly greater than parent slot {}",
                pre.slot, parent_pre.slot
            ));
        }
    }

    let is_active = is_pq_aura_active_at::<B, C>(client, parent_hash)?;
    if !is_active {
        return Err("received PQ Aura block while PqAuraActive is false on-chain".to_string());
    }

    let api = client.runtime_api();
    let authorities = api
        .pq_aura_authorities(parent_hash)
        .map_err(|e| format!("runtime API error querying pq_aura_authorities: {e}"))?;
    if authorities.is_empty() {
        return Err("PQ Aura authority set is empty".to_string());
    }
    let slot_duration = api
        .slot_duration(parent_hash)
        .map_err(|e| format!("runtime API error querying slot_duration: {e}"))?;

    let auth_len = authorities.len() as u64;
    let expected_idx = usize::try_from(pre.slot.checked_rem(auth_len).unwrap_or(0))
        .map_err(|_| "authority index overflow".to_string())?;
    let expected_record = authorities
        .get(expected_idx)
        .ok_or_else(|| "authority index out of bounds".to_string())?;
    if expected_record.authority_id != pre.authority_id {
        return Err(format!(
            "PQ Aura wrong slot author at slot {}: expected 0x{}, got 0x{}",
            pre.slot,
            hex::encode(expected_record.authority_id),
            hex::encode(pre.authority_id),
        ));
    }

    let pre_hash_raw = pre_header.hash();
    let pre_hash_bytes: [u8; 32] = pre_hash_raw
        .as_ref()
        .try_into()
        .map_err(|_| "block hash is not 32 bytes".to_string())?;
    if !verify_aura_seal(expected_record, &pre_hash_bytes, pre.slot, &seal) {
        return Err(format!(
            "invalid PQ Aura seal (profile={:?}, gen={}) at slot {}",
            seal.profile, seal.generation, pre.slot
        ));
    }

    Ok((pre, slot_duration))
}

/// Enforce PQ Aura seal authentication, slot ownership, and parent-slot monotonicity on any
/// `BlockImportParams<B>` reaching the shared block-import boundary (remote or locally authored).
pub fn verify_pq_aura_block_import<B, C>(
    client: &C,
    block: &BlockImportParams<B>,
) -> Result<(), String>
where
    B: BlockT,
    B::Hash: AsRef<[u8]>,
    C: ProvideRuntimeApi<B> + HeaderBackend<B>,
    C::Api: PqAuraApi<B> + ApiExt<B>,
{
    if block.header.number().is_zero() {
        return Ok(());
    }

    let post_seals: Vec<&[u8]> = block
        .post_digests
        .iter()
        .filter_map(|item| match item {
            DigestItem::Seal(engine_id, bytes) if *engine_id == PQ_AURA_ENGINE_ID => {
                Some(bytes.as_slice())
            }
            _ => None,
        })
        .collect();

    if post_seals.len() > 1 {
        return Err("PQ Aura block carries multiple PQAU seals in post_digests".to_string());
    }

    if let Some(&seal_bytes) = post_seals.first() {
        verify_pq_aura_pre_header_and_seal::<B, C>(client, &block.header, seal_bytes)?;
        return Ok(());
    }

    // Fallback for callers that did not yet split the trailing seal into `post_digests`.
    let mut pre_header = block.header.clone();
    let seal_item = pre_header.digest_mut().pop().ok_or_else(|| {
        "PQ Aura block missing trailing seal digest at import boundary".to_string()
    })?;
    let seal_bytes = match seal_item {
        DigestItem::Seal(engine_id, bytes) if engine_id == PQ_AURA_ENGINE_ID => bytes,
        _ => {
            return Err(
                "PQ Aura block missing PQAU seal in post_digests and trailing header digest"
                    .to_string(),
            );
        }
    };
    verify_pq_aura_pre_header_and_seal::<B, C>(client, &pre_header, &seal_bytes)?;
    Ok(())
}

/// Block verifier for PQ and rotating Aura blocks (`PQ_AURA_ENGINE_ID`).
pub struct PqAuraVerifier<C, CIDP, B> {
    client: Arc<C>,
    create_inherent_data_providers: CIDP,
    _phantom: PhantomData<fn() -> B>,
}

impl<C, CIDP, B> PqAuraVerifier<C, CIDP, B> {
    /// Create a new [`PqAuraVerifier`].
    pub fn new(client: Arc<C>, create_inherent_data_providers: CIDP) -> Self {
        Self {
            client,
            create_inherent_data_providers,
            _phantom: PhantomData,
        }
    }
}

#[async_trait::async_trait]
impl<B, C, CIDP> Verifier<B> for PqAuraVerifier<C, CIDP, B>
where
    B: BlockT,
    B::Hash: AsRef<[u8]>,
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + Send + Sync + 'static,
    C::Api: BlockBuilderApi<B> + PqAuraApi<B> + ApiExt<B>,
    CIDP: CreateInherentDataProviders<B, ()> + Send + Sync + Clone,
    CIDP::InherentDataProviders: InherentDataProviderExt + Send + Sync,
{
    async fn verify(
        &self,
        mut block: BlockImportParams<B>,
    ) -> Result<BlockImportParams<B>, String> {
        let post_hash = block.header.hash();
        let parent_hash = *block.header.parent_hash();

        // 1. Pop trailing PQ Aura seal.
        let seal_item = block
            .header
            .digest_mut()
            .pop()
            .ok_or_else(|| "PQ Aura block missing trailing seal digest".to_string())?;
        let seal_bytes = match &seal_item {
            DigestItem::Seal(engine_id, bytes) if *engine_id == PQ_AURA_ENGINE_ID => {
                bytes.as_slice()
            }
            _ => {
                return Err("PQ Aura block trailing digest is not a PQAU seal".to_string());
            }
        };

        // 2-5. Verify activation, pre-digest agreement, parent-slot monotonicity, slot owner, and seal.
        let (pre, slot_duration) =
            verify_pq_aura_pre_header_and_seal::<B, C>(&*self.client, &block.header, seal_bytes)?;

        // 6. Enforce wall-clock slot bound and verify inherents when block body is imported.
        let idp = self
            .create_inherent_data_providers
            .create_inherent_data_providers(parent_hash, ())
            .await
            .map_err(|e| format!("failed to build inherent data providers: {e}"))?;
        let now_slot = u64::from(idp.slot());
        if pre.slot > now_slot.saturating_add(1) {
            return Err(format!(
                "PQ Aura block slot {} is too far in the future (current slot {}, duration {}ms)",
                pre.slot,
                now_slot,
                slot_duration.as_millis()
            ));
        }

        if !block.with_state()
            && let Some(body) = block.body.clone()
        {
            let inherent_data = idp
                .create_inherent_data()
                .await
                .map_err(|e| format!("failed to create inherent data: {e}"))?;
            let check_block = B::new(block.header.clone(), body);
            let check_res = self
                .client
                .runtime_api()
                .check_inherents(parent_hash, check_block, inherent_data)
                .map_err(|e| format!("check_inherents runtime API failed: {e}"))?;
            if !check_res.ok() {
                return Err(format!(
                    "PQ Aura block failed inherent checks at slot {}",
                    pre.slot
                ));
            }
        }

        block.post_digests.push(seal_item);
        block.post_hash = Some(post_hash);
        if block.fork_choice.is_none() {
            block.fork_choice = Some(ForkChoiceStrategy::LongestChain);
        }
        Ok(block)
    }
}

/// Parameters for running the PQ/rotating Aura block authoring loop.
pub struct PqAuraAuthoringParams<C, SC, I, PF, SO, CIDP> {
    /// Slot duration in milliseconds.
    pub slot_duration: SlotDuration,
    /// Full Substrate client.
    pub client: Arc<C>,
    /// Chain selection strategy.
    pub select_chain: SC,
    /// Block import pipeline.
    pub block_import: I,
    /// Block proposer factory (includes `pallet-shield` ML-KEM integration).
    pub proposer_factory: PF,
    /// Network sync oracle.
    pub sync_oracle: SO,
    /// Inherent data provider factory.
    pub create_inherent_data_providers: CIDP,
    /// Author even when offline / without peers (`--force-authoring`).
    pub force_authoring: bool,
    /// Node PQ/rotating consensus keystore.
    pub pq_keystore: Arc<PqKeystore>,
}

/// Run the PQ/rotating Aura authoring worker.
///
/// Idles harmlessly while `PqAuraApi::is_pq_aura_active` is `false`, and automatically begins
/// authoring pure PQ / rotating Aura blocks on the very first slot after activation.
pub async fn run_pq_aura_authoring<B, C, SC, I, PF, SO, CIDP, E>(
    params: PqAuraAuthoringParams<C, SC, I, PF, SO, CIDP>,
) where
    B: BlockT,
    B::Hash: AsRef<[u8]>,
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + Send + Sync + 'static,
    C::Api: PqAuraApi<B>,
    SC: SelectChain<B> + 'static,
    I: BlockImport<B> + Send + Sync + 'static,
    I::Error: std::fmt::Debug,
    PF: Environment<B, Error = E> + Send + Sync + 'static,
    PF::Proposer: Proposer<B, Error = E>,
    E: std::fmt::Debug + Send + 'static,
    SO: SyncOracle + Send + Sync + 'static,
    CIDP: CreateInherentDataProviders<B, ()> + Send + Sync + 'static,
    CIDP::InherentDataProviders: InherentDataProviderExt + Send,
{
    let PqAuraAuthoringParams {
        slot_duration,
        client,
        select_chain,
        block_import,
        mut proposer_factory,
        sync_oracle,
        create_inherent_data_providers,
        force_authoring,
        pq_keystore,
    } = params;

    let slot_ms = slot_duration.as_millis().max(1);
    let mut last_authored_slot: Option<u64> = None;

    loop {
        let now_ms = current_unix_millis();
        let wall_slot = now_ms.checked_div(slot_ms).unwrap_or(0);
        let next_slot_ms = wall_slot.saturating_add(1).saturating_mul(slot_ms);
        let wait_ms = next_slot_ms.saturating_sub(now_ms).max(50);

        if last_authored_slot == Some(wall_slot) {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }

        if !force_authoring && sync_oracle.is_major_syncing() {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }

        let best_header = match select_chain.best_chain().await {
            Ok(h) => h,
            Err(e) => {
                log::warn!(target: LOG_TARGET, "Failed to select best chain: {e:?}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };
        let best_hash = best_header.hash();

        let is_active = match client.runtime_api().is_pq_aura_active(best_hash) {
            Ok(active) => active,
            Err(e) => {
                log::debug!(target: LOG_TARGET, "is_pq_aura_active query failed: {e:?}");
                false
            }
        };
        if !is_active {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }

        let authorities = match client.runtime_api().pq_aura_authorities(best_hash) {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
            Err(e) => {
                log::warn!(target: LOG_TARGET, "Failed to fetch pq_aura_authorities: {e:?}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };

        // Derive the authoring slot directly from the timestamp inherent provider so the
        // pre-runtime digest slot always matches `OnTimestampSet` even across slot boundaries.
        let idp = match create_inherent_data_providers
            .create_inherent_data_providers(best_hash, ())
            .await
        {
            Ok(idp) => idp,
            Err(e) => {
                log::error!(target: LOG_TARGET, "Failed to create inherent providers: {e}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };
        let current_slot = u64::from(idp.slot());
        if current_slot == 0 || last_authored_slot == Some(current_slot) {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }
        if is_pq_aura_digest(best_header.digest())
            && let Ok(parent_pre) = extract_pre_digest(best_header.digest())
            && current_slot <= parent_pre.slot
        {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }
        last_authored_slot = Some(current_slot);

        let auth_len = authorities.len() as u64;
        let slot_idx = match usize::try_from(current_slot.checked_rem(auth_len).unwrap_or(0)) {
            Ok(idx) => idx,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };
        let Some(record) = authorities.get(slot_idx) else {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        };

        if !pq_keystore.has_key(ConsensusRole::Aura, &record.authority_id) {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }

        let pre_digest = match pq_keystore.build_aura_pre_digest(
            &record.authority_id,
            record.generation,
            current_slot,
        ) {
            Ok(pre) => pre,
            Err(e) => {
                log::error!(target: LOG_TARGET, "Failed to build PQ Aura pre-digest: {e}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };

        let inherent_data = match idp.create_inherent_data().await {
            Ok(data) => data,
            Err(e) => {
                log::error!(target: LOG_TARGET, "Failed to create inherent data: {e}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };

        let proposer = match proposer_factory.init(&best_header).await {
            Ok(p) => p,
            Err(e) => {
                log::error!(target: LOG_TARGET, "Failed to initialize proposer: {e:?}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };

        let digest = Digest {
            logs: vec![DigestItem::PreRuntime(
                PQ_AURA_ENGINE_ID,
                pre_digest.encode(),
            )],
        };
        let propose_ms = slot_ms.saturating_mul(2).checked_div(3).unwrap_or(slot_ms);
        let proposal = match proposer
            .propose(
                inherent_data,
                digest,
                Duration::from_millis(propose_ms.max(500)),
                None,
            )
            .await
        {
            Ok(p) => p,
            Err(e) => {
                log::error!(target: LOG_TARGET, "Failed to propose PQ Aura block: {e:?}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };

        let (header, body) = proposal.block.deconstruct();
        let pre_hash_raw = header.hash();
        let pre_hash_bytes: [u8; 32] = match pre_hash_raw.as_ref().try_into() {
            Ok(bytes) => bytes,
            Err(_) => {
                log::error!(target: LOG_TARGET, "Header hash is not 32 bytes");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };

        let seal = match pq_keystore.sign_aura_seal(
            &record.authority_id,
            record.generation,
            &pre_hash_bytes,
            current_slot,
        ) {
            Ok(s) => s,
            Err(e) => {
                log::error!(target: LOG_TARGET, "Failed to sign PQ Aura seal: {e}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };

        let mut import_params = BlockImportParams::new(BlockOrigin::Own, header);
        import_params.body = Some(body);
        import_params.state_action =
            StateAction::ApplyChanges(StorageChanges::Changes(proposal.storage_changes));
        import_params
            .post_digests
            .push(DigestItem::Seal(PQ_AURA_ENGINE_ID, seal.encode()));
        import_params.fork_choice = Some(ForkChoiceStrategy::LongestChain);

        match block_import.import_block(import_params).await {
            Ok(result) => {
                log::info!(
                    target: LOG_TARGET,
                    "Authored PQ Aura block at slot {} (profile={:?}, gen={}, result={:?})",
                    current_slot,
                    record.descriptor.profile,
                    record.generation,
                    result,
                );
            }
            Err(e) => {
                log::warn!(target: LOG_TARGET, "Failed to import PQ Aura block: {e:?}");
            }
        }
    }
}

fn current_unix_millis() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Keystore wrapper passed to classical `sc-consensus-aura` and `sc-consensus-grandpa` so
/// classical block authoring and finality voting yield cleanly the instant `PqAuraActive` /
/// `PqGrandpaActive` become `true` on-chain (preventing duplicate/conflicting proposals or votes).
pub struct PqGatedClassicalKeystore<B, C> {
    inner: KeystorePtr,
    client: Arc<C>,
    _phantom: PhantomData<fn() -> B>,
}

impl<B, C> PqGatedClassicalKeystore<B, C>
where
    B: BlockT,
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + Send + Sync + 'static,
    C::Api: PqAuraApi<B> + PqGrandpaApi<B>,
{
    /// Wrap `inner` so classical `AURA` and `GRANDPA` keys are hidden whenever their PQ
    /// replacements are active on-chain.
    pub fn wrap(inner: KeystorePtr, client: Arc<C>) -> KeystorePtr {
        Arc::new(Self {
            inner,
            client,
            _phantom: PhantomData,
        })
    }

    fn pq_aura_is_active(&self) -> bool {
        let best = self.client.info().best_hash;
        self.client
            .runtime_api()
            .is_pq_aura_active(best)
            .unwrap_or(false)
    }

    fn pq_grandpa_is_active(&self) -> bool {
        let finalized = self.client.info().finalized_hash;
        self.client
            .runtime_api()
            .is_pq_grandpa_active(finalized)
            .unwrap_or(false)
    }

    fn is_key_type_gated(&self, key_type: KeyTypeId) -> bool {
        (key_type == sp_runtime::key_types::AURA && self.pq_aura_is_active())
            || (key_type == sp_runtime::key_types::GRANDPA && self.pq_grandpa_is_active())
    }
}

impl<B, C> Keystore for PqGatedClassicalKeystore<B, C>
where
    B: BlockT,
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + Send + Sync + 'static,
    C::Api: PqAuraApi<B> + PqGrandpaApi<B>,
{
    fn sr25519_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::sr25519::Public> {
        if self.is_key_type_gated(key_type) {
            return Vec::new();
        }
        self.inner.sr25519_public_keys(key_type)
    }

    fn sr25519_generate_new(
        &self,
        id: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::sr25519::Public, KeystoreError> {
        self.inner.sr25519_generate_new(id, seed)
    }

    fn sr25519_sign(
        &self,
        id: KeyTypeId,
        public: &sp_core::sr25519::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::sr25519::Signature>, KeystoreError> {
        if self.is_key_type_gated(id) {
            return Ok(None);
        }
        self.inner.sr25519_sign(id, public, msg)
    }

    fn sr25519_vrf_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::sr25519::Public,
        data: &sp_core::sr25519::vrf::VrfSignData,
    ) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, KeystoreError> {
        self.inner.sr25519_vrf_sign(key_type, public, data)
    }

    fn sr25519_vrf_pre_output(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::sr25519::Public,
        input: &sp_core::sr25519::vrf::VrfInput,
    ) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, KeystoreError> {
        self.inner.sr25519_vrf_pre_output(key_type, public, input)
    }

    fn ed25519_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::ed25519::Public> {
        if self.is_key_type_gated(key_type) {
            return Vec::new();
        }
        self.inner.ed25519_public_keys(key_type)
    }

    fn ed25519_generate_new(
        &self,
        id: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::ed25519::Public, KeystoreError> {
        self.inner.ed25519_generate_new(id, seed)
    }

    fn ed25519_sign(
        &self,
        id: KeyTypeId,
        public: &sp_core::ed25519::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::ed25519::Signature>, KeystoreError> {
        if self.is_key_type_gated(id) {
            return Ok(None);
        }
        self.inner.ed25519_sign(id, public, msg)
    }

    fn ecdsa_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
        self.inner.ecdsa_public_keys(key_type)
    }

    fn ecdsa_generate_new(
        &self,
        id: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::ecdsa::Public, KeystoreError> {
        self.inner.ecdsa_generate_new(id, seed)
    }

    fn ecdsa_sign(
        &self,
        id: KeyTypeId,
        public: &sp_core::ecdsa::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::ecdsa::Signature>, KeystoreError> {
        self.inner.ecdsa_sign(id, public, msg)
    }

    fn ecdsa_sign_prehashed(
        &self,
        id: KeyTypeId,
        public: &sp_core::ecdsa::Public,
        msg: &[u8; 32],
    ) -> Result<Option<sp_core::ecdsa::Signature>, KeystoreError> {
        self.inner.ecdsa_sign_prehashed(id, public, msg)
    }

    fn insert(&self, key_type: KeyTypeId, suri: &str, public: &[u8]) -> Result<(), ()> {
        self.inner.insert(key_type, suri, public)
    }

    fn keys(&self, key_type: KeyTypeId) -> Result<Vec<Vec<u8>>, KeystoreError> {
        if self.is_key_type_gated(key_type) {
            return Ok(Vec::new());
        }
        self.inner.keys(key_type)
    }

    fn has_keys(&self, public_keys: &[(Vec<u8>, KeyTypeId)]) -> bool {
        if !public_keys.is_empty()
            && public_keys
                .iter()
                .any(|(_, kt)| self.is_key_type_gated(*kt))
        {
            return false;
        }
        self.inner.has_keys(public_keys)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;
    use subtensor_pq_consensus::{
        AuthorityRecord, ConsensusKeyProfile,
        signing::{build_aura_pre_digest, derive_aura_authority_input, sign_aura_seal},
    };

    const ALL_PROFILES: [ConsensusKeyProfile; 8] = [
        ConsensusKeyProfile::RotatingSr25519,
        ConsensusKeyProfile::RotatingEd25519,
        ConsensusKeyProfile::RotatingMlDsa65,
        ConsensusKeyProfile::FixedMlDsa65,
        ConsensusKeyProfile::RotatingFalcon512,
        ConsensusKeyProfile::FixedFalcon512,
        ConsensusKeyProfile::RotatingFalcon1024,
        ConsensusKeyProfile::FixedFalcon1024,
    ];

    #[test]
    fn pre_digest_detection_and_seal_agreement_work_for_all_eight_profiles() {
        let empty = Digest::default();
        assert!(!is_pq_aura_digest(&empty));
        assert!(extract_pre_digest(&empty).is_err());

        for (i, profile) in ALL_PROFILES.iter().copied().enumerate() {
            let seed = [(i as u8) + 10; 32];
            let input = derive_aura_authority_input(&seed, profile).unwrap();
            let record = AuthorityRecord {
                authority_id: input.descriptor.authority_id(),
                descriptor: input.descriptor,
                generation: 0,
                current_commitment: input.descriptor.initial_commitment,
                active_public_key: input.public_key,
                next_commitment: None,
            };

            let slot = 100 + i as u64;
            let pre = build_aura_pre_digest(&seed, profile, 0, slot).unwrap();
            let digest = Digest {
                logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre.encode())],
            };
            assert!(is_pq_aura_digest(&digest));
            let decoded = extract_pre_digest(&digest).unwrap();
            assert_eq!(decoded, pre);

            let pre_hash = [0x42u8; 32];
            let seal = sign_aura_seal(&seed, profile, 0, &pre_hash, slot, &[7u8; 32]).unwrap();
            assert_eq!(seal.authority_id, pre.authority_id);
            assert_eq!(seal.generation, pre.generation);
            assert_eq!(seal.next_commitment, pre.next_commitment);
            assert!(verify_aura_seal(&record, &pre_hash, slot, &seal));

            // Wrong slot or wrong pre_hash must fail verification.
            assert!(!verify_aura_seal(&record, &pre_hash, slot + 1, &seal));
            assert!(!verify_aura_seal(&record, &[0x43u8; 32], slot, &seal));
        }
    }
}
