use codec::Encode;
use futures::FutureExt;
use mev_shield_ibe_runtime_api::MevShieldIbeApi;
use sp_api::ProvideRuntimeApi;
use sp_blockchain::HeaderBackend;
use sp_consensus::{Environment, InherentData, Proposer};
use sp_runtime::{
    Digest, DigestItem,
    traits::{Block as BlockT, Header as HeaderT, SaturatedConversion},
};
use std::{
    collections::BTreeSet, future::Future, marker::PhantomData, pin::Pin, sync::Arc, time::Duration,
};
use stp_mev_shield_ibe::{
    BoundedIbeBlockDecryptionKeys, IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID,
    IbeBlockDecryptionKeyPreRuntimeDigestData, IbeBlockDecryptionKeyV1,
    MAX_IBE_BLOCK_KEYS_PER_DIGEST,
};

use super::MevShieldIbeSharePool;

const LOG_TARGET: &str = "mev-shield-ibe";
const MAX_IBE_BLOCK_KEY_PRERUNTIME_DIGEST_BYTES: usize = 128 * 1024;

/// Proposer-factory wrapper that injects threshold-IBE block-key release
/// bundles into the header before the runtime executes `on_initialize`.
pub struct IbePreRuntimeDigestProposerFactory<Inner, Block, Client> {
    inner: Inner,
    share_pool: Option<MevShieldIbeSharePool>,
    client: Arc<Client>,
    _marker: PhantomData<fn() -> Block>,
}

impl<Inner, Block, Client> IbePreRuntimeDigestProposerFactory<Inner, Block, Client> {
    pub fn new(
        inner: Inner,
        share_pool: Option<MevShieldIbeSharePool>,
        client: Arc<Client>,
    ) -> Self {
        Self {
            inner,
            share_pool,
            client,
            _marker: PhantomData,
        }
    }
}

impl<Inner, Block, Client> Environment<Block>
    for IbePreRuntimeDigestProposerFactory<Inner, Block, Client>
where
    Inner: Environment<Block> + Send + 'static,
    Inner::CreateProposer: Send + 'static,
    Inner::Proposer: Send + 'static,
    Inner::Error: Send + 'static,
    Block: BlockT + Send + Sync + 'static,
    <Block as BlockT>::Hash: Copy + Send + Sync + 'static,
    Client: HeaderBackend<Block> + ProvideRuntimeApi<Block> + Send + Sync + 'static,
    Client::Api: MevShieldIbeApi<Block>,
{
    type Proposer = IbePreRuntimeDigestProposer<Inner::Proposer, Block, Client>;
    type CreateProposer = Pin<Box<dyn Future<Output = Result<Self::Proposer, Self::Error>> + Send>>;
    type Error = Inner::Error;

    fn init(&mut self, parent_header: &<Block as BlockT>::Header) -> Self::CreateProposer {
        let parent_hash = parent_header.hash();
        let parent_number = (*parent_header.number()).saturated_into::<u64>();
        let share_pool = self.share_pool.clone();
        let client = self.client.clone();
        let create = self.inner.init(parent_header);

        async move {
            let inner = create.await?;
            Ok(IbePreRuntimeDigestProposer {
                inner,
                share_pool,
                client,
                parent_hash,
                parent_number,
                _marker: PhantomData,
            })
        }
        .boxed()
    }
}

pub struct IbePreRuntimeDigestProposer<Inner, Block: BlockT, Client> {
    inner: Inner,
    share_pool: Option<MevShieldIbeSharePool>,
    client: Arc<Client>,
    parent_hash: <Block as BlockT>::Hash,
    parent_number: u64,
    _marker: PhantomData<fn() -> Block>,
}

impl<Inner, Block, Client> Proposer<Block> for IbePreRuntimeDigestProposer<Inner, Block, Client>
where
    Inner: Proposer<Block>,
    Block: BlockT + Send + Sync + 'static,
    <Block as BlockT>::Hash: Copy,
    Client: HeaderBackend<Block> + ProvideRuntimeApi<Block> + Send + Sync + 'static,
    Client::Api: MevShieldIbeApi<Block>,
{
    type Error = Inner::Error;
    type Proposal = Inner::Proposal;
    type ProofRecording = Inner::ProofRecording;
    type Proof = Inner::Proof;

    fn propose(
        self,
        inherent_data: InherentData,
        mut inherent_digests: Digest,
        max_duration: Duration,
        block_size_limit: Option<usize>,
    ) -> Self::Proposal {
        if let Some(digest) = build_ibe_block_key_preruntime_digest::<Block, Client>(
            self.share_pool,
            self.client,
            self.parent_hash,
            self.parent_number,
        ) {
            inherent_digests.push(digest);
        }

        self.inner.propose(
            inherent_data,
            inherent_digests,
            max_duration,
            block_size_limit,
        )
    }
}

pub fn build_ibe_block_key_preruntime_digest<Block, Client>(
    share_pool: Option<MevShieldIbeSharePool>,
    client: Arc<Client>,
    parent_hash: <Block as BlockT>::Hash,
    parent_number: u64,
) -> Option<DigestItem>
where
    Block: BlockT,
    <Block as BlockT>::Hash: Copy,
    Client: HeaderBackend<Block> + ProvideRuntimeApi<Block>,
    Client::Api: MevShieldIbeApi<Block>,
{
    let keys = collect_ready_ibe_block_keys_for_child::<Block, Client>(
        share_pool,
        client,
        parent_hash,
        parent_number,
    );

    if keys.is_empty() {
        return None;
    }

    let bounded_keys: BoundedIbeBlockDecryptionKeys = match keys.try_into() {
        Ok(k) => k,
        Err(_) => return None,
    };

    let payload = IbeBlockDecryptionKeyPreRuntimeDigestData { keys: bounded_keys }.encode();

    if payload.len() > MAX_IBE_BLOCK_KEY_PRERUNTIME_DIGEST_BYTES {
        log::warn!(
            target: LOG_TARGET,
            "dropping oversized IBE block-key pre-runtime digest: {} bytes",
            payload.len(),
        );
        return None;
    }

    Some(DigestItem::PreRuntime(
        IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID,
        payload,
    ))
}

pub fn collect_ready_ibe_block_keys_for_child<Block, Client>(
    share_pool: Option<MevShieldIbeSharePool>,
    client: Arc<Client>,
    parent_hash: <Block as BlockT>::Hash,
    parent_number: u64,
) -> Vec<IbeBlockDecryptionKeyV1>
where
    Block: BlockT,
    <Block as BlockT>::Hash: Copy,
    Client: HeaderBackend<Block> + ProvideRuntimeApi<Block>,
    Client::Api: MevShieldIbeApi<Block>,
{
    let Some(share_pool) = share_pool else {
        return Vec::new();
    };

    let child_block = parent_number.saturating_add(1);
    let api = client.runtime_api();

    let mut wanted_identities = BTreeSet::new();
    let mut due_identity = None;

    match api.due_ibe_queue_head(parent_hash, child_block) {
        Ok(Some(identity)) => {
            let id = (
                identity.epoch,
                identity.target_block,
                identity.key_id,
                identity.identity_kind,
            );
            due_identity = Some(id);
            wanted_identities.insert(id);
        }
        Ok(None) => {}
        Err(error) => {
            log::warn!(
                target: LOG_TARGET,
                "failed to query due IBE queue head while building pre-runtime digest: {:?}",
                error,
            );
        }
    }

    match api.pending_ibe_identities(parent_hash, 0) {
        Ok(identities) => {
            for identity in identities
                .into_iter()
                .filter(|identity| identity.target_block <= child_block)
            {
                wanted_identities.insert((
                    identity.epoch,
                    identity.target_block,
                    identity.key_id,
                    identity.identity_kind,
                ));
            }
        }
        Err(error) => {
            log::warn!(
                target: LOG_TARGET,
                "failed to query pending IBE identities while building pre-runtime digest: {:?}",
                error,
            );
        }
    }

    if wanted_identities.is_empty() {
        return Vec::new();
    }

    let mut seen = BTreeSet::new();
    let mut keys: Vec<_> = share_pool
        .try_combine_ready_keys()
        .into_iter()
        .filter(|key| key.target_block <= child_block)
        .filter(|key| {
            wanted_identities.contains(&(
                key.epoch,
                key.target_block,
                key.key_id,
                key.identity_kind,
            ))
        })
        .filter(|key| seen.insert((key.epoch, key.target_block, key.key_id, key.identity_kind)))
        .filter(|key| {
            match api.has_ibe_identity_key(
                parent_hash,
                key.epoch,
                key.target_block,
                key.key_id,
                key.identity_kind,
            ) {
                Ok(already_present) => !already_present,
                Err(error) => {
                    log::warn!(
                        target: LOG_TARGET,
                        "failed to query parent IBE identity-key state: {:?}",
                        error,
                    );
                    false
                }
            }
        })
        .collect();

    keys.sort_by_key(|key| {
        let id = (key.epoch, key.target_block, key.key_id, key.identity_kind);
        let due_rank = match due_identity {
            Some(due) if due == id => 0u8,
            _ => 1u8,
        };
        (
            due_rank,
            key.target_block,
            key.epoch,
            key.key_id,
            key.identity_kind,
        )
    });

    let max_keys = usize::try_from(MAX_IBE_BLOCK_KEYS_PER_DIGEST).unwrap_or(32);
    if keys.len() > max_keys {
        keys.truncate(max_keys);
    }

    if !keys.is_empty() {
        log::debug!(
            target: LOG_TARGET,
            "prepared {} due/past-due self-verifying IBE block key(s) for pre-runtime digest at child block {}",
            keys.len(),
            child_block,
        );
    }

    keys
}
