// Allowed since it's actually better to panic during chain setup when there is an error
#![allow(clippy::expect_used, clippy::unwrap_used)]

pub mod devnet;
pub mod finney;
pub mod localnet;
pub mod testnet;

use node_subtensor_runtime::{Block, WASM_BINARY};
use sc_chain_spec_derive::ChainSpecExtension;
use sc_service::ChainType;
use sp_consensus_aura::sr25519::AuthorityId as LegacyAuraId;
use sp_consensus_grandpa::AuthorityId as GrandpaId;
pub type AuraId = subtensor_pq_consensus::PqAuthorityId;
use sp_core::crypto::Ss58Codec;
use sp_core::{ByteArray, H256, Pair, Public, sr25519};
use sp_runtime::AccountId32;
use sp_runtime::traits::{IdentifyAccount, Verify};
use std::collections::HashSet;
use std::env;
use std::str::FromStr;
use subtensor_runtime_common::{AccountId, Signature};

// The URL for the telemetry server.
// const STAGING_TELEMETRY_URL: &str = "wss://telemetry.polkadot.io/submit/";

/// Node `ChainSpec` extensions.
#[derive(Default, Clone, Serialize, Deserialize, ChainSpecExtension)]
#[serde(rename_all = "camelCase")]
pub struct Extensions {
    /// Block numbers with known hashes.
    pub fork_blocks: sc_client_api::ForkBlocks<Block>,
    /// Known bad block hashes.
    pub bad_blocks: sc_client_api::BadBlocks<Block>,
    /// A trusted finalized checkpoint for bootstrapping warp sync.
    pub grandpa_warp_sync_checkpoint: GrandpaWarpSyncCheckpointExtension,
}

/// A trusted GRANDPA authority checkpoint used to verify warp proofs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrandpaWarpSyncCheckpoint {
    pub finalized_block_header: String,
    pub grandpa_authority_set: String,
}

/// The scheduled-change format predates PQ consensus. For a forced handoff a
/// trusted operator can instead checkpoint an ordinary block signed by the recovered voters.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedGrandpaCheckpoint {
    #[serde(flatten)]
    pub checkpoint: GrandpaWarpSyncCheckpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finalized_justification: Option<String>,
}

pub type GrandpaWarpSyncCheckpointExtension = Option<TrustedGrandpaCheckpoint>;

/// Specialized `ChainSpec`. This is a specialization of the general Substrate ChainSpec type.
pub type ChainSpec = sc_service::GenericChainSpec<Extensions>;

/// Generate a crypto pair from seed.
pub fn get_from_seed<TPublic: Public>(seed: &str) -> <TPublic::Pair as Pair>::Public {
    TPublic::Pair::from_string(&format!("//{seed}"), None)
        .expect("static values are valid; qed")
        .public()
}

type AccountPublic = <Signature as Verify>::Signer;

/// Generate an account ID from seed.
pub fn get_account_id_from_seed<TPublic: Public>(seed: &str) -> AccountId
where
    AccountPublic: From<<TPublic::Pair as Pair>::Public>,
{
    AccountPublic::from(get_from_seed::<TPublic>(seed)).into_account()
}

/// Generate an Aura authority key.
pub fn authority_keys_from_seed(s: &str) -> (AuraId, GrandpaId) {
    let aura = get_from_seed::<LegacyAuraId>(s).to_raw_vec();
    let grandpa = sp_core::ed25519::Pair::from_string(&format!("//{s}"), None)
        .expect("static values are valid; qed")
        .public()
        .to_raw();
    (
        AuraId::Legacy(aura.try_into().unwrap()),
        GrandpaId::Legacy(grandpa),
    )
}

/// Disposable role-specific SURIs for the ML-DSA-44 development authorities.
pub fn pq_authority_suris(s: &str) -> (String, String) {
    development_authority_suris(s, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)
}

fn development_authority_suris(
    s: &str,
    scheme: subtensor_pq_consensus::ConsensusSchemeId,
) -> (String, String) {
    let base = format!("//{s}");
    let label = crate::pq_author_rpc::scheme_label(scheme);
    let suri = |role| {
        crate::pq_author_rpc::derive_role_suri(&base, label, role)
            .expect("valid development authority URI")
    };
    (suri("aura").to_string(), suri("grandpa").to_string())
}

/// Disposable role-specific development keys derived by the same path as the node keystore.
pub fn pq_authority_keys_from_seed(
    s: &str,
    scheme: subtensor_pq_consensus::ConsensusSchemeId,
) -> (AuraId, GrandpaId) {
    let (aura_suri, grandpa_suri) = match scheme {
        subtensor_pq_consensus::ConsensusSchemeId::MlDsa44 => pq_authority_suris(s),
        scheme => development_authority_suris(s, scheme),
    };
    let public = |suri: &str| {
        let secret = crate::pq_keystore::PqKeystore::derive_pq_secret(scheme, suri, None)
            .expect("valid disposable consensus seed");
        scheme
            .public_from_seed(&secret)
            .expect("valid consensus key length")
    };
    let aura = public(&aura_suri);
    let grandpa = public(&grandpa_suri);
    (
        AuraId::new(scheme, aura).expect("PQ public key matches scheme"),
        GrandpaId::new(scheme, grandpa).expect("PQ public key matches scheme"),
    )
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    #[test]
    fn ml_development_keys_are_distinct_and_scheme_tagged() {
        let (aura, grandpa) = super::pq_authority_keys_from_seed(
            "One",
            subtensor_pq_consensus::ConsensusSchemeId::MlDsa44,
        );
        // Canonical enum SCALE: variant (1) + scheme (1) + Compact(1312) (2) + pubkey (1312).
        assert_eq!(aura.to_raw_vec().len(), 1_316);
        assert_eq!(aura.to_raw_vec(), codec::Encode::encode(&aura));
        assert_eq!(grandpa.as_ref().len(), 1_312);
        assert_ne!(aura.as_ref(), grandpa.as_ref());
        assert_eq!(aura.scheme(), grandpa.scheme());
        assert_ne!(aura, super::authority_keys_from_seed("One").0);
        assert_ne!(grandpa, super::authority_keys_from_seed("One").1);
    }

    #[test]
    fn local_presets_roundtrip_raw_genesis_json() {
        // Lint and test jobs build with SKIP_WASM_BUILD, so no runtime blob is embedded.
        if super::WASM_BINARY.is_none() {
            return;
        }
        // `build-spec --chain {local,slh-local,ml-local} --raw` calls this runtime API
        // path; decoding the resulting JSON exercises the same raw-spec loader.
        for spec in [
            super::localnet::localnet_config(false).unwrap(),
            super::localnet::slh_localnet_config(false).unwrap(),
            super::localnet::slh_localnet_config(true).unwrap(),
        ] {
            let raw = spec.as_json(true).unwrap();
            let parsed = serde_json::from_str::<serde_json::Value>(&raw).unwrap();
            let code_key = format!("0x{}", hex::encode(sp_core::storage::well_known_keys::CODE));
            assert!(
                parsed
                    .get("genesis")
                    .and_then(|genesis| genesis.get("raw"))
                    .and_then(|raw| raw.get("top"))
                    .and_then(|top| top.get(&code_key))
                    .and_then(serde_json::Value::as_str)
                    .unwrap()
                    .starts_with("0x")
            );
            let raw_bytes = raw.as_bytes().to_vec();
            let reloaded = super::ChainSpec::from_json_bytes(raw_bytes.clone()).unwrap();
            assert_eq!(reloaded.as_json(true).unwrap(), raw);
        }
    }
}

pub fn authority_keys_from_ss58(s_aura: &str, s_grandpa: &str) -> (AuraId, GrandpaId) {
    (
        get_aura_from_ss58_addr(s_aura),
        get_grandpa_from_ss58_addr(s_grandpa),
    )
}

pub fn get_aura_from_ss58_addr(s: &str) -> AuraId {
    AuraId::Legacy(
        <sp_core::sr25519::Public as Ss58Codec>::from_ss58check(s)
            .unwrap()
            .into(),
    )
}

pub fn get_grandpa_from_ss58_addr(s: &str) -> GrandpaId {
    GrandpaId::Legacy(
        <sp_core::ed25519::Public as Ss58Codec>::from_ss58check(s)
            .unwrap()
            .into(),
    )
}

// Includes for nakamoto genesis
use serde::{Deserialize, Serialize};
use serde_json as json;
use std::{fs::File, path::PathBuf};

// Configure storage from nakamoto data
#[derive(Deserialize, Debug)]
struct ColdkeyHotkeys {
    stakes: std::collections::HashMap<String, std::collections::HashMap<String, (u64, u16)>>,
    balances: std::collections::HashMap<String, u64>,
}
