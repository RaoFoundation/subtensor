//! PQ authority generation for Substrate's unsafe author key-management RPC.
//!
//! The stock author methods use the shared PQ keystore for key insertion and checks.
//! This deliberately omits `author_rotateKeys`: PQ keys must be explicitly inserted and
//! registered. Authority generation must never silently install zero or legacy keys.

use jsonrpsee::{Extensions, proc_macros::rpc};
use sc_rpc_api::check_if_safe;
use sp_core::Bytes;
use std::sync::Arc;
use subtensor_pq_consensus::ConsensusSchemeId;

fn scheme_id(
    name: Option<&str>,
) -> Result<ConsensusSchemeId, jsonrpsee::types::ErrorObject<'static>> {
    match name.unwrap_or("ml-dsa-44") {
        "ml-dsa-44" => Ok(ConsensusSchemeId::MlDsa44),
        "ml-dsa-65" => Ok(ConsensusSchemeId::MlDsa65),
        "ml-dsa-87" => Ok(ConsensusSchemeId::MlDsa87),
        "slh-dsa-shake-128s" => Ok(ConsensusSchemeId::SlhDsaShake128s),
        _ => Err(error("unsupported PQ consensus scheme")),
    }
}

#[rpc(server, namespace = "author")]
pub trait PqAuthorApi {
    #[method(name = "generatePqConsensusKeys", with_extensions)]
    fn generate_pq_consensus_keys(
        &self,
        suri: Option<String>,
        scheme: Option<String>,
    ) -> jsonrpsee::core::RpcResult<Bytes>;
}

pub struct PqAuthor {
    keystore: Arc<crate::pq_keystore::PqKeystore>,
}

impl PqAuthor {
    pub fn new(keystore: Arc<crate::pq_keystore::PqKeystore>) -> Self {
        Self { keystore }
    }
}

fn error(message: impl std::fmt::Display) -> jsonrpsee::types::ErrorObject<'static> {
    jsonrpsee::types::ErrorObject::owned(-32000, message.to_string(), None::<()>)
}

impl PqAuthorApiServer for PqAuthor {
    fn generate_pq_consensus_keys(
        &self,
        ext: &Extensions,
        suri: Option<String>,
        scheme: Option<String>,
    ) -> jsonrpsee::core::RpcResult<Bytes> {
        check_if_safe(ext)?;
        let scheme = scheme_id(scheme.as_deref())?;
        let label = match scheme {
            ConsensusSchemeId::MlDsa44 => "ml-dsa-44",
            ConsensusSchemeId::MlDsa65 => "ml-dsa-65",
            ConsensusSchemeId::MlDsa87 => "ml-dsa-87",
            ConsensusSchemeId::SlhDsaShake128s => "slh-dsa-shake-128s",
        };
        let aura_suri = suri.as_ref().map(|suri| format!("{suri}//{label}//aura"));
        let grandpa_suri = suri
            .as_ref()
            .map(|suri| format!("{suri}//{label}//grandpa"));
        let aura = self
            .keystore
            .generate_ml(
                sp_application_crypto::key_types::AURA,
                scheme,
                aura_suri.as_deref(),
            )
            .map_err(|source| error(format!("generate Aura key: {source}")))?;
        let grandpa = self
            .keystore
            .generate_ml(
                sp_application_crypto::key_types::GRANDPA,
                scheme,
                grandpa_suri.as_deref(),
            )
            .map_err(error)?;
        let aura_pop = self
            .keystore
            .ml_proof_of_possession(sp_application_crypto::key_types::AURA, &aura)
            .map_err(error)?
            .ok_or_else(|| error("generated Aura key is unavailable"))?;
        let grandpa_pop = self
            .keystore
            .ml_proof_of_possession(sp_application_crypto::key_types::GRANDPA, &grandpa)
            .map_err(error)?
            .ok_or_else(|| error("generated GRANDPA key is unavailable"))?;
        Ok(codec::Encode::encode(&(aura, grandpa, aura_pop, grandpa_pop)).into())
    }
}
