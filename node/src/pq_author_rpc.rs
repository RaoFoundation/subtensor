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
use zeroize::Zeroizing;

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
) -> Result<Zeroizing<String>, jsonrpsee::types::ErrorObject<'static>> {
    if suri.trim().is_empty() {
        return Err(error(
            "secret URI cannot be empty; omit suri to generate random keys",
        ));
    }
    let parsed = SecretUri::from_str(suri).map_err(|_| error("invalid secret URI"))?;
    if parsed.phrase.expose_secret().starts_with("0x") && parsed.password.is_some() {
        return Err(error(
            "raw hex seed URIs do not support ///password suffixes",
        ));
    }
    Ok(Zeroizing::new(match suri.split_once("///") {
        Some((base, pass)) => format!("{base}//{label}//{role}///{pass}"),
        None => format!("{suri}//{label}//{role}"),
    }))
}

fn parse_account(
    account: &str,
) -> Result<sp_runtime::AccountId32, jsonrpsee::types::ErrorObject<'static>> {
    use sp_core::crypto::Ss58Codec;
    let trimmed = account.trim();
    if trimmed.is_empty() {
        return Err(error("payout account is required"));
    }
    if let Some(hex_str) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        let bytes = hex::decode(hex_str).map_err(|_| error("invalid hex payout account"))?;
        let raw: [u8; 32] = bytes
            .try_into()
            .map_err(|_| error("hex payout account must be 32 bytes"))?;
        return Ok(sp_runtime::AccountId32::new(raw));
    }
    sp_runtime::AccountId32::from_ss58check(trimmed)
        .map_err(|_| error("invalid SS58 payout account"))
}

#[rpc(server, namespace = "author")]
pub trait PqAuthorApi {
    #[method(name = "generatePqConsensusKeys", with_extensions)]
    fn generate_pq_consensus_keys(
        &self,
        suri: Option<String>,
        scheme: Option<String>,
        account: String,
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
        account: &str,
    ) -> jsonrpsee::core::RpcResult<Bytes> {
        let scheme = scheme_id(scheme)?;
        let account = parse_account(account)?;
        let account_encoded = codec::Encode::encode(&account);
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
                aura_suri.as_ref().map(|s| s.as_str()),
            )
            .map_err(|source| error(format!("generate Aura key: {source}")))?;
        let grandpa = self
            .keystore
            .generate_ml(
                sp_application_crypto::key_types::GRANDPA,
                scheme,
                grandpa_suri.as_ref().map(|s| s.as_str()),
            )
            .map_err(error)?;
        if aura == grandpa {
            return Err(error("derived Aura and GRANDPA keys must be distinct"));
        }
        let aura_pop = self
            .keystore
            .ml_proof_of_possession(
                sp_application_crypto::key_types::AURA,
                &aura,
                &account_encoded,
            )
            .map_err(error)?
            .ok_or_else(|| error("generated Aura key is unavailable"))?;
        let grandpa_pop = self
            .keystore
            .ml_proof_of_possession(
                sp_application_crypto::key_types::GRANDPA,
                &grandpa,
                &account_encoded,
            )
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
        account: String,
    ) -> jsonrpsee::core::RpcResult<Bytes> {
        check_if_safe(ext)?;
        self.generate_keys_inner(suri.as_deref(), scheme.as_deref(), &account)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::pq_keystore::PqKeystore;
    use codec::{DecodeAll, Encode};
    use sc_keystore::LocalKeystore;
    use sp_core::crypto::{Pair as _, Ss58Codec};
    use subtensor_pq_consensus::{POP_ACCOUNT_CONTEXT, PqAuthorityId, pop_message};

    const TEST_MNEMONIC: &str =
        "bottom drive obey lake curtain smoke basket hold race lonely fit walk";

    fn test_account() -> (sp_runtime::AccountId32, String) {
        let account = sp_runtime::AccountId32::new([0x2au8; 32]);
        let ss58 = account.to_ss58check();
        (account, ss58)
    }

    #[test]
    fn mnemonic_with_password_inserts_role_junctions_before_password() {
        let (account, account_ss58) = test_account();
        let aura_suri =
            derive_role_suri(&format!("{TEST_MNEMONIC}///my-pass"), "ml-dsa-44", "aura").unwrap();
        let grandpa_suri = derive_role_suri(
            &format!("{TEST_MNEMONIC}///my-pass"),
            "ml-dsa-44",
            "grandpa",
        )
        .unwrap();
        assert_eq!(
            aura_suri.as_str(),
            format!("{TEST_MNEMONIC}//ml-dsa-44//aura///my-pass")
        );
        assert_eq!(
            grandpa_suri.as_str(),
            format!("{TEST_MNEMONIC}//ml-dsa-44//grandpa///my-pass")
        );

        let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let rpc = PqAuthor::new(keystore);
        let bytes = rpc
            .generate_keys_inner(
                Some(&format!("{TEST_MNEMONIC}///my-pass")),
                Some("ml-dsa-44"),
                &account_ss58,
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
        let account_encoded = account.encode();
        assert!(ConsensusSchemeId::MlDsa44.verify(
            aura.raw_public_bytes(),
            &pop_message(&account_encoded, aura.raw_public_bytes()),
            POP_ACCOUNT_CONTEXT,
            &aura_pop,
        ));
        assert!(ConsensusSchemeId::MlDsa44.verify(
            grandpa.raw_public_bytes(),
            &pop_message(&account_encoded, grandpa.raw_public_bytes()),
            POP_ACCOUNT_CONTEXT,
            &grandpa_pop,
        ));
        // Wrong payout account must NOT verify.
        let other = sp_runtime::AccountId32::new([0x99u8; 32]).encode();
        assert!(!ConsensusSchemeId::MlDsa44.verify(
            aura.raw_public_bytes(),
            &pop_message(&other, aura.raw_public_bytes()),
            POP_ACCOUNT_CONTEXT,
            &aura_pop,
        ));
    }

    #[test]
    fn raw_hex_seed_derives_distinct_keys_for_all_four_schemes() {
        let (account, account_ss58) = test_account();
        let account_encoded = account.encode();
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
                .generate_keys_inner(Some(&hex_seed), Some(name), &account_ss58)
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
                &pop_message(&account_encoded, aura.raw_public_bytes()),
                POP_ACCOUNT_CONTEXT,
                &aura_pop,
            ));
            assert!(scheme.verify(
                grandpa.raw_public_bytes(),
                &pop_message(&account_encoded, grandpa.raw_public_bytes()),
                POP_ACCOUNT_CONTEXT,
                &grandpa_pop,
            ));
        }
    }

    #[test]
    fn rejects_raw_hex_seed_with_password_suffix() {
        let (_, account_ss58) = test_account();
        let hex_seed_with_pw = format!("0x{}///secret-pass", hex::encode([0x11u8; 32]));
        let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let rpc = PqAuthor::new(keystore);
        assert!(
            rpc.generate_keys_inner(Some(&hex_seed_with_pw), Some("ml-dsa-44"), &account_ss58)
                .is_err()
        );
        let hex_seed_with_path_and_pw =
            format!("0x{}//sub///secret-pass", hex::encode([0x11u8; 32]));
        assert!(
            rpc.generate_keys_inner(
                Some(&hex_seed_with_path_and_pw),
                Some("ml-dsa-44"),
                &account_ss58,
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_empty_suri_and_invalid_account() {
        let (_, account_ss58) = test_account();
        let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let rpc = PqAuthor::new(keystore);
        assert!(
            rpc.generate_keys_inner(Some(""), Some("ml-dsa-44"), &account_ss58)
                .is_err()
        );
        assert!(
            rpc.generate_keys_inner(Some("   "), Some("ml-dsa-44"), &account_ss58)
                .is_err()
        );
        assert!(
            rpc.generate_keys_inner(None, Some("ml-dsa-44"), "")
                .is_err()
        );
        assert!(
            rpc.generate_keys_inner(None, Some("ml-dsa-44"), "not-an-account")
                .is_err()
        );
    }

    #[test]
    fn supports_soft_junction_suri_and_hex_account() {
        let account = sp_runtime::AccountId32::new([0x3bu8; 32]);
        let account_hex = format!("0x{}", hex::encode([0x3bu8; 32]));
        let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let rpc = PqAuthor::new(keystore);
        let bytes = rpc
            .generate_keys_inner(
                Some(&format!("{TEST_MNEMONIC}/soft/1")),
                Some("ml-dsa-44"),
                &account_hex,
            )
            .unwrap();
        let (aura, grandpa, aura_pop, grandpa_pop): (
            PqAuthorityId,
            PqAuthorityId,
            Vec<u8>,
            Vec<u8>,
        ) = DecodeAll::decode_all(&mut bytes.as_ref()).unwrap();
        assert_ne!(aura, grandpa);
        let encoded = account.encode();
        assert!(ConsensusSchemeId::MlDsa44.verify(
            aura.raw_public_bytes(),
            &pop_message(&encoded, aura.raw_public_bytes()),
            POP_ACCOUNT_CONTEXT,
            &aura_pop,
        ));
        assert!(ConsensusSchemeId::MlDsa44.verify(
            grandpa.raw_public_bytes(),
            &pop_message(&encoded, grandpa.raw_public_bytes()),
            POP_ACCOUNT_CONTEXT,
            &grandpa_pop,
        ));
    }

    #[test]
    fn malformed_suri_error_does_not_echo_secret_material() {
        let (_, account_ss58) = test_account();
        let keystore = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let rpc = PqAuthor::new(keystore);
        let secret_marker = "supersecret-validator-phrase-46";
        let malformed = format!("{secret_marker}///unterminated/bad//\\x00");
        let err = rpc
            .generate_keys_inner(Some(&malformed), Some("ml-dsa-44"), &account_ss58)
            .unwrap_err();
        let rendered = format!("{err:?}");
        assert!(
            !rendered.contains(secret_marker),
            "RPC parse error must never echo secret URI material: {rendered}"
        );
    }

    #[test]
    fn rejects_raw_hex_seed_on_password_protected_keystore() {
        let (_, account_ss58) = test_account();
        let dir = tempfile::tempdir().unwrap();
        let password = Some(sp_core::crypto::SecretString::from(
            "node-keystore-pw".to_owned(),
        ));
        let keystore = Arc::new(PqKeystore::new(Arc::new(
            LocalKeystore::open(dir.path(), password).unwrap(),
        )));
        let rpc = PqAuthor::new(keystore);
        let hex_seed = format!("0x{}", hex::encode([0x42u8; 32]));
        let err = rpc
            .generate_keys_inner(Some(&hex_seed), Some("ml-dsa-44"), &account_ss58)
            .unwrap_err();
        assert!(
            err.message().contains("keystore password"),
            "unexpected error: {err:?}"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
