//! PQ authority generation for Substrate's unsafe author key-management RPC.
//!
//! The stock author methods use the shared PQ keystore for key insertion and checks.
//! PQ keys must be explicitly generated/inserted and registered rather than relying
//! on empty session keys. Authority generation must never silently install zero or
//! legacy keys.

use jsonrpsee::{Extensions, proc_macros::rpc};
use sc_rpc_api::check_if_safe;
use sp_core::Bytes;
use sp_core::crypto::{ExposeSecret, SecretUri};
use std::str::FromStr;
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

pub(crate) fn scheme_label(scheme: ConsensusSchemeId) -> &'static str {
    match scheme {
        ConsensusSchemeId::MlDsa44 => "ml-dsa-44",
        ConsensusSchemeId::MlDsa65 => "ml-dsa-65",
        ConsensusSchemeId::MlDsa87 => "ml-dsa-87",
        ConsensusSchemeId::SlhDsaShake128s => "slh-dsa-shake-128s",
    }
}

pub(crate) fn derive_role_suri(
    suri: &str,
    label: &str,
    role: &str,
) -> Result<String, jsonrpsee::types::ErrorObject<'static>> {
    let parsed = SecretUri::from_str(suri).map_err(|_| error("invalid secret URI"))?;
    if parsed.phrase.expose_secret().starts_with("0x") && parsed.password.is_some() {
        return Err(error(
            "raw hex seed URIs do not support ///password suffixes",
        ));
    }
    Ok(match suri.split_once("///") {
        Some((base, pass)) => format!("{base}//{label}//{role}///{pass}"),
        None => format!("{suri}//{label}//{role}"),
    })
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

    fn generate_keys_inner(
        &self,
        suri: Option<&str>,
        scheme: Option<&str>,
    ) -> jsonrpsee::core::RpcResult<Bytes> {
        let scheme = scheme_id(scheme)?;
        let label = scheme_label(scheme);
        let aura_suri = suri
            .map(|suri| derive_role_suri(suri, label, "aura"))
            .transpose()?;
        let grandpa_suri = suri
            .map(|suri| derive_role_suri(suri, label, "grandpa"))
            .transpose()?;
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
        if aura == grandpa {
            return Err(error("derived Aura and GRANDPA keys must be distinct"));
        }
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
        self.generate_keys_inner(suri.as_deref(), scheme.as_deref())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::pq_keystore::PqKeystore;
    use codec::DecodeAll;
    use sc_keystore::LocalKeystore;
    use sp_core::crypto::Pair as _;
    use subtensor_pq_consensus::{POP_CONTEXT, PqAuthorityId};

    const TEST_MNEMONIC: &str =
        "bottom drive obey lake curtain smoke basket hold race lonely fit walk";

    #[test]
    fn mnemonic_with_password_inserts_role_junctions_before_password() {
        let aura_suri =
            derive_role_suri(&format!("{TEST_MNEMONIC}///my-pass"), "ml-dsa-44", "aura").unwrap();
        let grandpa_suri = derive_role_suri(
            &format!("{TEST_MNEMONIC}///my-pass"),
            "ml-dsa-44",
            "grandpa",
        )
        .unwrap();
        assert_eq!(
            aura_suri,
            format!("{TEST_MNEMONIC}//ml-dsa-44//aura///my-pass")
        );
        assert_eq!(
            grandpa_suri,
            format!("{TEST_MNEMONIC}//ml-dsa-44//grandpa///my-pass")
        );

        let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let rpc = PqAuthor::new(keystore);
        let bytes = rpc
            .generate_keys_inner(
                Some(&format!("{TEST_MNEMONIC}///my-pass")),
                Some("ml-dsa-44"),
            )
            .unwrap();
        let (aura, grandpa, aura_pop, grandpa_pop): (
            PqAuthorityId,
            PqAuthorityId,
            Vec<u8>,
            Vec<u8>,
        ) = DecodeAll::decode_all(&mut bytes.as_ref()).unwrap();

        assert_ne!(aura, grandpa);
        // Verify exact match with standard SURI derivation (junctions before ///password).
        let (sr_pair, raw_seed) =
            sp_core::sr25519::Pair::from_string_with_seed(&aura_suri, None).unwrap();
        let expected_secret = raw_seed.map_or_else(|| sr_pair.to_raw_vec(), |s| s.to_vec());
        let expected_pub = ConsensusSchemeId::MlDsa44
            .public_from_seed(&expected_secret)
            .unwrap();
        assert_eq!(aura.raw_public_bytes(), expected_pub.as_slice());
        assert!(ConsensusSchemeId::MlDsa44.verify(
            aura.raw_public_bytes(),
            aura.raw_public_bytes(),
            POP_CONTEXT,
            &aura_pop,
        ));
        assert!(ConsensusSchemeId::MlDsa44.verify(
            grandpa.raw_public_bytes(),
            grandpa.raw_public_bytes(),
            POP_CONTEXT,
            &grandpa_pop,
        ));
    }

    #[test]
    fn raw_hex_seed_derives_distinct_keys_for_all_four_schemes() {
        let hex_seed = format!("0x{}", hex::encode([0x42u8; 32]));
        for (name, scheme) in [
            ("slh-dsa-shake-128s", ConsensusSchemeId::SlhDsaShake128s),
            ("ml-dsa-44", ConsensusSchemeId::MlDsa44),
            ("ml-dsa-65", ConsensusSchemeId::MlDsa65),
            ("ml-dsa-87", ConsensusSchemeId::MlDsa87),
        ] {
            let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
            let rpc = PqAuthor::new(keystore);
            let bytes = rpc
                .generate_keys_inner(Some(&hex_seed), Some(name))
                .unwrap();
            let (aura, grandpa, aura_pop, grandpa_pop): (
                PqAuthorityId,
                PqAuthorityId,
                Vec<u8>,
                Vec<u8>,
            ) = DecodeAll::decode_all(&mut bytes.as_ref()).unwrap();
            assert_eq!(aura.scheme(), Some(scheme));
            assert_eq!(grandpa.scheme(), Some(scheme));
            assert_ne!(aura, grandpa);
            assert!(scheme.verify(
                aura.raw_public_bytes(),
                aura.raw_public_bytes(),
                POP_CONTEXT,
                &aura_pop,
            ));
            assert!(scheme.verify(
                grandpa.raw_public_bytes(),
                grandpa.raw_public_bytes(),
                POP_CONTEXT,
                &grandpa_pop,
            ));
        }
    }

    #[test]
    fn rejects_raw_hex_seed_with_password_suffix() {
        let hex_seed_with_pw = format!("0x{}///secret-pass", hex::encode([0x11u8; 32]));
        let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let rpc = PqAuthor::new(keystore);
        assert!(
            rpc.generate_keys_inner(Some(&hex_seed_with_pw), Some("ml-dsa-44"))
                .is_err()
        );
        let hex_seed_with_path_and_pw =
            format!("0x{}//sub///secret-pass", hex::encode([0x11u8; 32]));
        assert!(
            rpc.generate_keys_inner(Some(&hex_seed_with_path_and_pw), Some("ml-dsa-44"))
                .is_err()
        );
    }

    #[test]
    fn malformed_suri_error_does_not_echo_secret_material() {
        let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let rpc = PqAuthor::new(keystore);
        let secret_marker = "supersecret-validator-phrase-46";
        let malformed = format!("{secret_marker}///unterminated/bad//\\x00");
        let err = rpc
            .generate_keys_inner(Some(&malformed), Some("ml-dsa-44"))
            .unwrap_err();
        let rendered = format!("{err:?}");
        assert!(
            !rendered.contains(secret_marker),
            "RPC parse error must never echo secret URI material: {rendered}"
        );
    }
}
