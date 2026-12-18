use sc_client_api::{AuxStore, UsageProvider};
use sp_api::ProvideRuntimeApi;
use sp_consensus_aura::{
    AuraApi, Slot, SlotDuration, digests::CompatibleDigestItem,
    sr25519::AuthorityId as LegacyAuraAuthorityId,
};
use sp_inherents::InherentData;
use sp_runtime::{Digest, DigestItem, traits::Block as BlockT};
use sp_timestamp::TimestampInherentData;
use std::{marker::PhantomData, sync::Arc};

/// Aura slot pre-digests do not contain an authority signature. Keeping this
/// provider authority-generic avoids imposing the stock fixed-size Aura type.
pub(crate) struct AuraDataProvider<B, C> {
    slot_duration: SlotDuration,
    _phantom: PhantomData<(B, C)>,
}

impl<B, C> AuraDataProvider<B, C> {
    #[allow(clippy::expect_used)]
    fn slot_digest(&self, data: &InherentData) -> Result<Digest, sp_inherents::Error> {
        let timestamp = data
            .timestamp_inherent_data()?
            .expect("the timestamp inherent is present");
        let slot = Slot::from_timestamp(timestamp, self.slot_duration);
        Ok(Digest {
            logs: vec![<DigestItem as CompatibleDigestItem<
                sp_core::sr25519::Signature,
            >>::aura_pre_digest(slot)],
        })
    }
}

impl<B, C> AuraDataProvider<B, C>
where
    B: BlockT,
    C: AuxStore + ProvideRuntimeApi<B> + UsageProvider<B>,
    C::Api: AuraApi<B, LegacyAuraAuthorityId>,
{
    #[allow(clippy::expect_used)]
    pub fn new(client: Arc<C>) -> Self {
        Self {
            slot_duration: sc_consensus_aura::slot_duration(&*client)
                .expect("the Aura runtime API provides slot duration"),
            _phantom: PhantomData,
        }
    }
}

impl<B: BlockT, C: Send + Sync> fc_rpc::pending::ConsensusDataProvider<B>
    for AuraDataProvider<B, C>
{
    fn create_digest(
        &self,
        _parent: &B::Header,
        data: &InherentData,
    ) -> Result<Digest, sp_inherents::Error> {
        self.slot_digest(data)
    }
}

impl<B, C> sc_consensus_manual_seal::ConsensusDataProvider<B> for AuraDataProvider<B, C>
where
    B: BlockT,
    C: Send + Sync,
{
    type Proof = ();

    fn create_digest(
        &self,
        _parent: &B::Header,
        data: &InherentData,
    ) -> Result<Digest, sc_consensus_manual_seal::Error> {
        self.slot_digest(data).map_err(Into::into)
    }

    fn append_block_import(
        &self,
        _parent: &B::Header,
        _params: &mut sc_consensus::BlockImportParams<B>,
        _data: &InherentData,
        _proof: (),
    ) -> Result<(), sc_consensus_manual_seal::Error> {
        Ok(())
    }
}
