use async_trait::async_trait;
use codec::DecodeAll;
use mev_shield_ibe_runtime_api::{MevShieldExtrinsicClass, MevShieldIbeApi};
use sc_client_api::BlockBackend;
use sc_consensus::{BlockCheckParams, BlockImport, BlockImportParams, ImportResult, StateAction};
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_blockchain::HeaderBackend;
use sp_consensus::Error as ConsensusError;
use sp_core::H256;
use sp_runtime::{
    DigestItem,
    traits::{Block as BlockT, Header as HeaderT},
};
use std::{error::Error as StdError, marker::PhantomData, sync::Arc};
use stp_mev_shield_ibe::{
    IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID, IbeBlockDecryptionKeyPreRuntimeDigestData,
};

pub struct MevShieldBlockImport<I, C, B> {
    inner: I,
    client: Arc<C>,
    _marker: PhantomData<B>,
}

impl<I, C, B> Clone for MevShieldBlockImport<I, C, B>
where
    I: Clone,
{
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            client: self.client.clone(),
            _marker: PhantomData,
        }
    }
}

impl<I, C, B> MevShieldBlockImport<I, C, B> {
    pub fn new(inner: I, client: Arc<C>) -> Self {
        Self {
            inner,
            client,
            _marker: PhantomData,
        }
    }
}

impl<I, C, B> MevShieldBlockImport<I, C, B>
where
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + BlockBackend<B> + Send + Sync + 'static,
    C::Api: MevShieldIbeApi<B>,
    B: BlockT,
    B::Hash: From<H256> + Copy,
{
    fn block_number_u64(header: &B::Header) -> Result<u64, String> {
        (*header.number())
            .try_into()
            .map_err(|_| "block number does not fit u64".to_string())
    }

    /// Deterministically verify that `ordering_block_hash` matches the ancestor block at
    /// `ordering_block_number` along `parent_hash`'s chain (without depending on local
    /// asynchronous GRANDPA finality progress, which breaks initial sync, warp sync,
    /// manual seal, and live GRANDPA gossip races).
    fn verify_ordering_ancestry(
        &self,
        parent_hash: B::Hash,
        parent_number: u64,
        ordering_block_number: u64,
        ordering_block_hash: B::Hash,
    ) -> Result<(), String> {
        if ordering_block_number > parent_number {
            return Err(format!(
                "decryption key ordering block {ordering_block_number} is ahead of parent {parent_number}",
            ));
        }
        if ordering_block_number == parent_number {
            if ordering_block_hash != parent_hash {
                return Err("decryption key ordering hash does not match parent block".into());
            }
            return Ok(());
        }
        let header_number = ordering_block_number
            .try_into()
            .map_err(|_| "ordering block number does not fit header number type".to_string())?;
        if let Some(canonical_hash) = self
            .client
            .hash(header_number)
            .map_err(|e| format!("read canonical hash failed: {e:?}"))?
            && canonical_hash != ordering_block_hash
        {
            // Walk parent ancestry in case of a short non-canonical fork before rejecting.
            let mut cursor = parent_hash;
            let depth = parent_number.saturating_sub(ordering_block_number);
            if depth <= 64 {
                for _ in 0..depth {
                    let Some(header) = self
                        .client
                        .header(cursor)
                        .map_err(|e| format!("read ancestor header failed: {e:?}"))?
                    else {
                        break;
                    };
                    cursor = *header.parent_hash();
                }
                if cursor == ordering_block_hash {
                    return Ok(());
                }
            }
            return Err(format!(
                "decryption key ordering hash for block {ordering_block_number} does not match ancestry",
            ));
        }
        Ok(())
    }

    fn accept_block_key_payload_class(
        &self,
        parent_hash: B::Hash,
        block_number: u64,
        payload: &[u8],
        class: MevShieldExtrinsicClass,
    ) -> Result<(), String> {
        let data = IbeBlockDecryptionKeyPreRuntimeDigestData::decode_all(&mut &payload[..])
            .map_err(|_| "IBE pre-runtime digest payload failed to decode".to_string())?;

        let MevShieldExtrinsicClass::SubmitBlockDecryptionKeyInherent {
            finality_proofs,
            invalid_key_count,
        } = class
        else {
            return Err("IBE pre-runtime digest did not classify as block-key material".into());
        };

        if invalid_key_count > 0 {
            return Err(format!(
                "IBE pre-runtime digest contains {invalid_key_count} invalid key(s)",
            ));
        }

        if finality_proofs.len() != data.keys.len() {
            return Err(format!(
                "IBE pre-runtime digest validation mismatch: {} proof(s) for {} key(s)",
                finality_proofs.len(),
                data.keys.len(),
            ));
        }

        let parent_number = block_number.saturating_sub(1);
        for (key, (target_block, finalized_ordering_block_number, finalized_ordering_block_hash)) in
            data.keys.iter().zip(finality_proofs.iter())
        {
            if *target_block != key.target_block
                || *finalized_ordering_block_number != key.finalized_ordering_block_number
                || *finalized_ordering_block_hash != key.finalized_ordering_block_hash
            {
                return Err("IBE pre-runtime digest proof does not match key".into());
            }

            if key.target_block > block_number {
                return Err(format!(
                    "IBE pre-runtime digest target {} is early for block {block_number}",
                    key.target_block,
                ));
            }

            let expected_ordering = key
                .target_block
                .checked_sub(1)
                .ok_or_else(|| "IBE key target block 0 has no predecessor".to_string())?;
            if key.finalized_ordering_block_number != expected_ordering {
                return Err(format!(
                    "decryption key ordering block {} does not match target-1 {expected_ordering}",
                    key.finalized_ordering_block_number,
                ));
            }

            self.verify_ordering_ancestry(
                parent_hash,
                parent_number,
                key.finalized_ordering_block_number,
                key.finalized_ordering_block_hash.into(),
            )?;
        }

        Ok(())
    }

    fn verify_mev_shield_block(&self, parent_hash: B::Hash, block: &B) -> Result<(), String> {
        let api = self.client.runtime_api();
        // Skip historical pre-upgrade blocks whose runtime does not expose MevShieldIbeApi.
        let has_ibe_api = api
            .has_api::<dyn MevShieldIbeApi<B>>(parent_hash)
            .unwrap_or(false);
        if !has_ibe_api {
            return Ok(());
        }

        let block_number = Self::block_number_u64(block.header())?;

        for log in block.header().digest().logs().iter() {
            let DigestItem::PreRuntime(engine_id, payload) = log else {
                continue;
            };
            if engine_id != &IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID {
                continue;
            }
            let class = api
                .classify_ibe_block_key_preruntime_digest(parent_hash, payload.clone())
                .map_err(|e| {
                    format!("classify_ibe_block_key_preruntime_digest runtime API failed: {e:?}")
                })?;
            self.accept_block_key_payload_class(
                parent_hash,
                block_number,
                payload.as_slice(),
                class,
            )?;
        }

        Ok(())
    }
}

#[async_trait]
impl<I, C, B> BlockImport<B> for MevShieldBlockImport<I, C, B>
where
    I: BlockImport<B> + Send + Sync,
    I::Error: StdError + Send + From<ConsensusError> + 'static,
    C: ProvideRuntimeApi<B> + HeaderBackend<B> + BlockBackend<B> + Send + Sync + 'static,
    C::Api: MevShieldIbeApi<B>,
    B: BlockT,
    B::Hash: From<H256> + Copy,
{
    type Error = I::Error;

    async fn check_block(&self, block: BlockCheckParams<B>) -> Result<ImportResult, Self::Error> {
        self.inner.check_block(block).await
    }

    async fn import_block(
        &self,
        params: BlockImportParams<B>,
    ) -> Result<ImportResult, Self::Error> {
        let should_execute = matches!(
            params.state_action,
            StateAction::Execute | StateAction::ExecuteIfPossible
        );
        if should_execute && let Some(body) = params.body.as_ref() {
            let block = B::new(params.header.clone(), body.clone());
            let parent_hash = *block.header().parent_hash();
            if self.client.header(parent_hash).ok().flatten().is_some() {
                self.verify_mev_shield_block(parent_hash, &block)
                    .map_err(|reason| ConsensusError::ClientImport(reason).into())?;
            }
        }
        self.inner.import_block(params).await
    }
}
