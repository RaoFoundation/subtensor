//! Unified mixed classical + post-quantum / rotating Aura block verifier and authoring engine.
//!
//! Operates per-slot directly over `Aura::Authorities`:
//! - Unregistered on-curve `Sr25519` slots use standard `sc-consensus-aura` (`AURA` digest/seal).
//! - Unregistered off-curve fixed quantum slots (`ML-DSA-65`, `Falcon-512`, `Falcon-1024`) and
//!   registered rotating slots (`RotatingSr25519`, `RotatingEd25519`, `RotatingMlDsa65`,
//!   `RotatingFalcon512`, `RotatingFalcon1024`) use pure `PQAU` pre-digests and seals.
//! - Classical and PQ/rotating validators coexist seamlessly in the same active authority set,
//!   enabling 1-validator-at-a-time swaps via `AdminUtils::swap_authorities`.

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
use sp_consensus_aura::AURA_ENGINE_ID;
use sp_consensus_slots::{Slot, SlotDuration};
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
    AuraAuthorityEntry, ConsensusRole, PQ_AURA_ENGINE_ID, PqAuraApi, PqAuraPreDigest, PqAuraSeal,
    PqGrandpaApi, key_commitment, rejects_legacy_public_keys, verify_aura_seal_entry,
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

/// Returns `true` when the block header contains a classical `AURA_ENGINE_ID` pre-runtime digest.
pub fn is_classical_aura_digest(digest: &Digest) -> bool {
    digest.logs().iter().any(|item| {
        matches!(
            item,
            DigestItem::PreRuntime(engine_id, _) if *engine_id == AURA_ENGINE_ID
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

/// Extract the classical `AURA_ENGINE_ID` slot from a header digest, if present.
pub fn extract_classical_aura_slot(digest: &Digest) -> Option<u64> {
    digest.logs().iter().find_map(|item| match item {
        DigestItem::PreRuntime(engine_id, data) if *engine_id == AURA_ENGINE_ID => {
            Slot::decode(&mut &data[..]).ok().map(|s| *s)
        }
        _ => None,
    })
}

/// Extract the slot from either a `PQAU` or classical `AURA` pre-runtime digest so parent-slot
/// monotonicity holds seamlessly across mixed classical and PQ/rotating consecutive blocks.
pub fn extract_any_aura_slot(digest: &Digest) -> Option<u64> {
    extract_pre_digest(digest)
        .ok()
        .map(|pre| pre.slot)
        .or_else(|| extract_classical_aura_slot(digest))
}

/// Verify that a classical `AURA` block is legally authored by a classical `Sr25519` slot owner
/// at `parent_hash` (rejecting classical seals on any slot owned by a registered rotating or
/// off-curve fixed PQ authority). Preserves pre-upgrade historical sync via `has_api`.
pub fn ensure_classical_aura_slot_allowed<B, C>(
    client: &C,
    parent_hash: B::Hash,
    header_digest: &Digest,
) -> Result<(), String>
where
    B: BlockT,
    C: ProvideRuntimeApi<B>,
    C::Api: PqAuraApi<B> + ApiExt<B>,
{
    let Some(slot) = extract_classical_aura_slot(header_digest) else {
        return Ok(());
    };
    let api = client.runtime_api();
    let has_api = api
        .has_api::<dyn PqAuraApi<B>>(parent_hash)
        .map_err(|e| format!("runtime API error checking PqAuraApi support: {e}"))?;
    if !has_api {
        return Ok(());
    }
    let authorities = api
        .aura_authorities(parent_hash)
        .map_err(|e| format!("runtime API error querying aura_authorities: {e}"))?;
    if authorities.is_empty() {
        return Ok(());
    }
    let idx = usize::try_from(slot.checked_rem(authorities.len() as u64).unwrap_or(0))
        .map_err(|_| "authority index overflow".to_string())?;
    if let Some(entry) = authorities.get(idx)
        && !entry.is_classical()
    {
        return Err(format!(
            "rejected classical AURA block at slot {slot}: slot owner 0x{} requires PQ/rotating seal",
            hex::encode(entry.authority_id())
        ));
    }
    Ok(())
}

/// Verify a PQ/rotating Aura pre-header (without trailing seal) and its encoded seal bytes
/// against on-chain parent state: runtime API support, parent-slot monotonicity across both
/// classical and PQ parents, slot ownership, pre-digest/seal agreement, and pure PQ / rotating
/// signature verification.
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
    if is_classical_aura_digest(pre_header.digest()) {
        return Err("block carries both classical AURA and PQAU pre-runtime digests".to_string());
    }

    let seal = PqAuraSeal::decode(&mut &seal_bytes[..])
        .map_err(|e| format!("failed to decode PQ Aura seal: {e}"))?;

    let pre = extract_pre_digest(pre_header.digest())?;
    if pre.authority_id != seal.authority_id
        || pre.profile != seal.profile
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
        && !parent_header.number().is_zero()
        && let Some(parent_slot) = extract_any_aura_slot(parent_header.digest())
        && pre.slot <= parent_slot
    {
        return Err(format!(
            "PQ Aura slot {} is not strictly greater than parent slot {}",
            pre.slot, parent_slot
        ));
    }

    let api = client.runtime_api();
    let has_api = api
        .has_api::<dyn PqAuraApi<B>>(parent_hash)
        .map_err(|e| format!("runtime API error checking PqAuraApi support: {e}"))?;
    if !has_api {
        return Err("received PQ Aura block on pre-upgrade runtime without PqAuraApi".to_string());
    }

    let authorities = api
        .aura_authorities(parent_hash)
        .map_err(|e| format!("runtime API error querying aura_authorities: {e}"))?;
    if authorities.is_empty() {
        return Err("Aura authority set is empty".to_string());
    }
    let slot_duration = api
        .slot_duration(parent_hash)
        .map_err(|e| format!("runtime API error querying slot_duration: {e}"))?;

    let auth_len = authorities.len() as u64;
    let expected_idx = usize::try_from(pre.slot.checked_rem(auth_len).unwrap_or(0))
        .map_err(|_| "authority index overflow".to_string())?;
    let expected_entry = authorities
        .get(expected_idx)
        .ok_or_else(|| "authority index out of bounds".to_string())?;
    if expected_entry.is_classical() {
        return Err(format!(
            "rejected PQ Aura block at slot {}: slot owner 0x{} is classical Sr25519",
            pre.slot,
            hex::encode(expected_entry.authority_id()),
        ));
    }
    if expected_entry.authority_id() != pre.authority_id {
        return Err(format!(
            "PQ Aura wrong slot author at slot {}: expected 0x{}, got 0x{}",
            pre.slot,
            hex::encode(expected_entry.authority_id()),
            hex::encode(pre.authority_id),
        ));
    }

    // Enforce exact `pre.initial_commitment` presence/binding before verifying the signature:
    // ONLY an unregistered rotating authority on generation 0 may carry `initial_commitment`,
    // and it MUST equal `key_commitment(Aura, seal.profile, seal.revealed_public_key)`.
    match expected_entry {
        AuraAuthorityEntry::UnregisteredOffCurve { .. } if seal.profile.is_rotating() => {
            let Some(pre_comm0) = pre.initial_commitment else {
                return Err(
                    "unregistered rotating PQ Aura pre-digest missing initial_commitment"
                        .to_string(),
                );
            };
            let Some(ref revealed_pk) = seal.revealed_public_key else {
                return Err(
                    "unregistered rotating PQ Aura seal missing revealed_public_key".to_string(),
                );
            };
            let computed = key_commitment(seal.profile, revealed_pk.as_slice())
                .map_err(|e| format!("invalid PQ Aura revealed public key: {e}"))?;
            if pre_comm0 != computed {
                return Err(
                    "PQ Aura pre-digest initial_commitment does not match revealed_public_key"
                        .to_string(),
                );
            }
        }
        _ => {
            if pre.initial_commitment.is_some() {
                return Err(
                    "unexpected initial_commitment in PQ Aura pre-digest for non-bootstrap block"
                        .to_string(),
                );
            }
        }
    }

    let pre_hash_raw = pre_header.hash();
    let pre_hash_bytes: [u8; 32] = pre_hash_raw
        .as_ref()
        .try_into()
        .map_err(|_| "block hash is not 32 bytes".to_string())?;
    if !verify_aura_seal_entry(expected_entry, &pre_hash_bytes, pre.slot, &seal) {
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
        // Skip seal and inherent execution checks when importing state directly (warp/state sync)
        // or backfilling already-finalized historical blocks (`StateAction::Skip`), matching
        // Substrate's `sc_consensus_aura::AuraVerifier::verify`.
        if block.with_state() || block.state_action.skip_execution_checks() {
            block.fork_choice = Some(ForkChoiceStrategy::Custom(block.with_state()));
            return Ok(block);
        }

        let post_hash = block.header.hash();
        let parent_hash = *block.header.parent_hash();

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

        let (pre, slot_duration) =
            verify_pq_aura_pre_header_and_seal::<B, C>(&*self.client, &block.header, seal_bytes)?;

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
/// Runs concurrently alongside classical `sc-consensus-aura`: skips any slot owned by a classical
/// `Sr25519` authority and automatically authors pure `PQAU` blocks for slots owned by a locally
/// held stateless fixed PQ or registered rotating authority.
pub async fn run_pq_aura_authoring<B, C, SC, I, PF, SO, CIDP, E>(
    params: PqAuraAuthoringParams<C, SC, I, PF, SO, CIDP>,
) where
    B: BlockT,
    B::Hash: AsRef<[u8]>,
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + Send + Sync + 'static,
    C::Api: PqAuraApi<B> + ApiExt<B>,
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

        if !force_authoring && (sync_oracle.is_major_syncing() || sync_oracle.is_offline()) {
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

        let has_api = client
            .runtime_api()
            .has_api::<dyn PqAuraApi<B>>(best_hash)
            .unwrap_or(false);
        if !has_api {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }

        let authorities = match client.runtime_api().aura_authorities(best_hash) {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
            Err(e) => {
                log::warn!(target: LOG_TARGET, "Failed to fetch aura_authorities: {e:?}");
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };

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
        if !best_header.number().is_zero()
            && let Some(parent_slot) = extract_any_aura_slot(best_header.digest())
            && current_slot <= parent_slot
        {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }

        let auth_len = authorities.len() as u64;
        let slot_idx = match usize::try_from(current_slot.checked_rem(auth_len).unwrap_or(0)) {
            Ok(idx) => idx,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
        };
        let Some(entry) = authorities.get(slot_idx) else {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        };

        // Classical Sr25519 slots are authored by `sc-consensus-aura`.
        if entry.is_classical() {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }

        let auth_id = entry.authority_id();
        if !pq_keystore.has_key(ConsensusRole::Aura, &auth_id) {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            continue;
        }
        last_authored_slot = Some(current_slot);

        let generation = entry.generation();
        let is_unregistered = matches!(entry, AuraAuthorityEntry::UnregisteredOffCurve { .. });

        let pre_digest = match pq_keystore.build_aura_pre_digest(
            &auth_id,
            generation,
            current_slot,
            is_unregistered,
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
            &auth_id,
            generation,
            &pre_hash_bytes,
            current_slot,
            is_unregistered,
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
                    "Authored PQ Aura block at slot {} (profile={:?}, gen={}, unregistered={}, result={:?})",
                    current_slot,
                    seal.profile,
                    generation,
                    is_unregistered,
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

/// Keystore wrapper passed to legacy `sc-consensus-aura` and `sc-consensus-grandpa`:
/// - For `AURA`: allows classical `Sr25519` keys to continue authoring their own slots in mixed
///   authority sets while hiding/refusing any authority ID that is registered or off-curve PQ.
/// - For `GRANDPA`: hides classical `GRANDPA` keys from legacy `sc-consensus-grandpa` once
///   unified mixed/PQ GRANDPA is active at `finalized_hash` (the unified GRANDPA voter receives
///   the unwrapped classical keystore so legacy `Ed25519` validators keep voting seamlessly in
///   mixed rounds!).
pub struct PqGatedClassicalKeystore<B, C> {
    inner: KeystorePtr,
    client: Arc<C>,
    _phantom: PhantomData<fn() -> B>,
}

impl<B, C> PqGatedClassicalKeystore<B, C>
where
    B: BlockT,
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + Send + Sync + 'static,
    C::Api: PqAuraApi<B> + PqGrandpaApi<B> + ApiExt<B>,
{
    /// Wrap `inner` with per-key Aura gating and unified GRANDPA cutover gating.
    pub fn wrap(inner: KeystorePtr, client: Arc<C>) -> KeystorePtr {
        Arc::new(Self {
            inner,
            client,
            _phantom: PhantomData,
        })
    }

    fn aura_id_is_pq_gated(&self, raw_id: &[u8; 32]) -> bool {
        if rejects_legacy_public_keys(raw_id) {
            return true;
        }
        let best = self.client.info().best_hash;
        let api = self.client.runtime_api();
        if !api.has_api::<dyn PqAuraApi<B>>(best).unwrap_or(false) {
            return false;
        }
        api.is_pq_or_rotating_aura_authority(best, *raw_id)
            .unwrap_or(false)
    }

    fn unified_grandpa_is_active(&self) -> bool {
        let finalized = self.client.info().finalized_hash;
        let api = self.client.runtime_api();
        if !api
            .has_api::<dyn PqGrandpaApi<B>>(finalized)
            .unwrap_or(false)
        {
            return false;
        }
        api.is_unified_grandpa_active(finalized).unwrap_or(false)
    }
}

impl<B, C> Keystore for PqGatedClassicalKeystore<B, C>
where
    B: BlockT,
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + Send + Sync + 'static,
    C::Api: PqAuraApi<B> + PqGrandpaApi<B> + ApiExt<B>,
{
    fn sr25519_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::sr25519::Public> {
        let keys = self.inner.sr25519_public_keys(key_type);
        if key_type == sp_runtime::key_types::AURA {
            return keys
                .into_iter()
                .filter(|pk| !self.aura_id_is_pq_gated(&pk.0))
                .collect();
        }
        keys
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
        if id == sp_runtime::key_types::AURA && self.aura_id_is_pq_gated(&public.0) {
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
        if key_type == sp_runtime::key_types::GRANDPA && self.unified_grandpa_is_active() {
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
        if id == sp_runtime::key_types::GRANDPA && self.unified_grandpa_is_active() {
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
        if key_type == sp_runtime::key_types::GRANDPA && self.unified_grandpa_is_active() {
            return Ok(Vec::new());
        }
        let keys = self.inner.keys(key_type)?;
        if key_type == sp_runtime::key_types::AURA {
            return Ok(keys
                .into_iter()
                .filter(|pk| {
                    <[u8; 32]>::try_from(pk.as_slice())
                        .ok()
                        .is_none_or(|raw| !self.aura_id_is_pq_gated(&raw))
                })
                .collect());
        }
        Ok(keys)
    }

    fn has_keys(&self, public_keys: &[(Vec<u8>, KeyTypeId)]) -> bool {
        for (pk, kt) in public_keys {
            if *kt == sp_runtime::key_types::GRANDPA && self.unified_grandpa_is_active() {
                return false;
            }
            if *kt == sp_runtime::key_types::AURA
                && let Ok(raw) = <[u8; 32]>::try_from(pk.as_slice())
                && self.aura_id_is_pq_gated(&raw)
            {
                return false;
            }
        }
        self.inner.has_keys(public_keys)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;
    use subtensor_pq_consensus::{
        AuthorityRecord, PQ_AND_ROTATING_PROFILES, descriptor_account_id,
        descriptor_initial_commitment,
        signing::{
            build_aura_pre_digest, dev_off_curve_master_seed, resolve_wallet_identity,
            sign_aura_seal,
        },
    };

    #[test]
    fn mixed_digest_extraction_and_seal_agreement_work_across_all_profiles() {
        let empty = Digest::default();
        assert!(!is_pq_aura_digest(&empty));
        assert!(!is_classical_aura_digest(&empty));
        assert!(extract_any_aura_slot(&empty).is_none());

        let classical = Digest {
            logs: vec![DigestItem::PreRuntime(
                AURA_ENGINE_ID,
                Slot::from(41u64).encode(),
            )],
        };
        assert!(is_classical_aura_digest(&classical));
        assert!(!is_pq_aura_digest(&classical));
        assert_eq!(extract_any_aura_slot(&classical), Some(41));

        for profile in PQ_AND_ROTATING_PROFILES {
            let master = dev_off_curve_master_seed("//TestAura", profile).unwrap();
            let (_, descriptor, pk0) = resolve_wallet_identity(&master, profile).unwrap();
            let auth_id = descriptor_account_id(&descriptor);
            let pre = build_aura_pre_digest(&master, profile, 0, 42, true).unwrap();
            assert_eq!(pre.initial_commitment.is_some(), profile.is_rotating());
            let digest = Digest {
                logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre.encode())],
            };
            assert!(is_pq_aura_digest(&digest));
            assert_eq!(extract_any_aura_slot(&digest), Some(42));
            assert_eq!(extract_pre_digest(&digest).unwrap(), pre);

            let pre_hash = [0x5Au8; 32];
            // Every fixed AND rotating profile verifies at gen 0 through UnregisteredOffCurve!
            let unreg_seal =
                sign_aura_seal(&master, profile, 0, &pre_hash, 42, true, &[0x99; 32]).unwrap();
            assert!(verify_aura_seal_entry(
                &AuraAuthorityEntry::UnregisteredOffCurve {
                    authority_id: auth_id,
                },
                &pre_hash,
                42,
                &unreg_seal
            ));
            let record = AuthorityRecord {
                authority_id: auth_id,
                descriptor,
                generation: 0,
                current_commitment: descriptor_initial_commitment(&descriptor),
                active_public_key: if profile.is_fixed_quantum() {
                    Some(pk0)
                } else {
                    None
                },
                next_commitment: None,
            };
            let seal =
                sign_aura_seal(&master, profile, 0, &pre_hash, 42, false, &[0x99; 32]).unwrap();
            assert!(verify_aura_seal_entry(
                &AuraAuthorityEntry::Registered(record),
                &pre_hash,
                42,
                &seal
            ));
        }
    }
}
