// Allowed since it's actually better to panic during chain setup when there is an error
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Post-quantum and mixed-authority local/dev chain specifications:
//! - `pq-dev`: single stateless `FixedMlDsa65` validator (`//One`) placed directly in `Aura` and
//!   `Grandpa` genesis with ZERO `PqConsensus` registrations.
//! - `pq-rotating-dev`: single rotating quantum validator (`//One`, `RotatingFalcon1024` Aura +
//!   `RotatingMlDsa65` GRANDPA) placed directly in `Aura` and `Grandpa` genesis with ZERO
//!   `PqConsensus` registrations (auto-registers on first block / first generation advance).
//! - `pq-local`: 3-validator heterogeneous mixed authority set demonstrating 1-by-1 coexistence
//!   with ZERO registrations for any validator:
//!   `//Alice` (classical `Sr25519` + `Ed25519`), `//Bob` (stateless `FixedMlDsa65`), and
//!   `//Charlie` (zero-registration `RotatingFalcon1024` + `RotatingMlDsa65`).

use super::*;
use crate::pq_keystore::dev_controller_id;
use subtensor_pq_consensus::{
    ConsensusKeyProfile, ConsensusRole,
    signing::{derive_consensus_session_seed, dev_master_seed},
};

fn pq_aura_id_from_seed(suri: &str, profile: ConsensusKeyProfile) -> AuraId {
    let controller_seed = dev_master_seed(suri);
    let controller_id = dev_controller_id(suri);
    let (_, authority_id, _, _) = derive_consensus_session_seed(
        &controller_seed,
        &controller_id,
        ConsensusRole::Aura,
        profile,
        0,
    )
    .expect("static dev Aura session derivation succeeds");
    AuraId::from(sp_core::sr25519::Public::from_raw(authority_id))
}

fn pq_grandpa_id_from_seed(suri: &str, profile: ConsensusKeyProfile) -> GrandpaId {
    let controller_seed = dev_master_seed(suri);
    let controller_id = dev_controller_id(suri);
    let (_, authority_id, _, _) = derive_consensus_session_seed(
        &controller_seed,
        &controller_id,
        ConsensusRole::Grandpa,
        profile,
        0,
    )
    .expect("static dev GRANDPA session derivation succeeds");
    GrandpaId::from(sp_core::ed25519::Public::from_raw(authority_id))
}

fn common_dev_balances() -> Vec<(AccountId, u128)> {
    vec![
        (
            get_account_id_from_seed::<sr25519::Public>("Alice"),
            1_000_000_000_000_000u128,
        ),
        (
            get_account_id_from_seed::<sr25519::Public>("Bob"),
            1_000_000_000_000_000u128,
        ),
        (
            get_account_id_from_seed::<sr25519::Public>("Charlie"),
            1_000_000_000_000_000u128,
        ),
        (
            get_account_id_from_seed::<sr25519::Public>("Dave"),
            2_000_000_000_000u128,
        ),
        (
            get_account_id_from_seed::<sr25519::Public>("Eve"),
            2_000_000_000_000u128,
        ),
        (
            get_account_id_from_seed::<sr25519::Public>("Ferdie"),
            2_000_000_000_000u128,
        ),
        (
            get_account_id_from_seed::<sr25519::Public>("One"),
            2_000_000_000_000u128,
        ),
        (
            get_account_id_from_seed::<sr25519::Public>("Two"),
            2_000_000_000_000u128,
        ),
        (
            get_account_id_from_seed::<sr25519::Public>("Three"),
            2_000_000_000_000u128,
        ),
    ]
}

fn build_pq_chain_spec(
    name: &str,
    id: &str,
    aura_authorities: Vec<AuraId>,
    grandpa_authorities: Vec<(GrandpaId, u64)>,
) -> Result<ChainSpec, String> {
    let wasm_binary = WASM_BINARY.ok_or_else(|| "Development wasm not available".to_string())?;

    let mut properties = sc_service::Properties::new();
    properties.insert("tokenSymbol".into(), "TAO".into());
    properties.insert("tokenDecimals".into(), 9.into());
    properties.insert("ss58Format".into(), 42.into());

    let genesis = serde_json::json!({
        "balances": { "balances": common_dev_balances() },
        "aura": {
            "authorities": aura_authorities,
        },
        "grandpa": {
            "authorities": grandpa_authorities,
        },
        "sudo": {
            "key": Some(get_account_id_from_seed::<sr25519::Public>("Alice")),
        },
        "evmChainId": {
            "chainId": 42,
        },
    });

    Ok(ChainSpec::builder(wasm_binary, Extensions::default())
        .with_name(name)
        .with_protocol_id(id)
        .with_id(id)
        .with_chain_type(ChainType::Local)
        .with_genesis_config_patch(genesis)
        .with_properties(properties)
        .build())
}

/// Single-validator dev chain using stateless `FixedMlDsa65` (`//One`) for both Aura and GRANDPA
/// with zero `PqConsensus` registrations.
pub fn pq_dev_config() -> Result<ChainSpec, String> {
    let aura_id = pq_aura_id_from_seed("//One", ConsensusKeyProfile::FixedMlDsa65);
    let grandpa_id = pq_grandpa_id_from_seed("//One", ConsensusKeyProfile::FixedMlDsa65);
    build_pq_chain_spec(
        "Bittensor PQ Dev (Stateless ML-DSA-65)",
        "pq_dev",
        vec![aura_id],
        vec![(grandpa_id, 1)],
    )
}

/// Single-validator dev chain using zero-registration rotating quantum keys (`//One`:
/// `RotatingFalcon1024` Aura + `RotatingMlDsa65` GRANDPA).
pub fn pq_rotating_dev_config() -> Result<ChainSpec, String> {
    let aura_id = pq_aura_id_from_seed("//One", ConsensusKeyProfile::RotatingFalcon1024);
    let grandpa_id = pq_grandpa_id_from_seed("//One", ConsensusKeyProfile::RotatingMlDsa65);
    build_pq_chain_spec(
        "Bittensor PQ Rotating Dev",
        "pq_rotating_dev",
        vec![aura_id],
        vec![(grandpa_id, 1)],
    )
}

/// 3-validator heterogeneous mixed localnet (zero registration for every validator):
/// - `//Alice`: classical `Sr25519` Aura + classical `Ed25519` GRANDPA
/// - `//Bob`: stateless `FixedMlDsa65` Aura + stateless `FixedMlDsa65` GRANDPA
/// - `//Charlie`: zero-registration `RotatingFalcon1024` Aura + `RotatingMlDsa65` GRANDPA
pub fn pq_local_config() -> Result<ChainSpec, String> {
    let (alice_aura, alice_grandpa) = authority_keys_from_seed("Alice");

    let bob_aura = pq_aura_id_from_seed("//Bob", ConsensusKeyProfile::FixedMlDsa65);
    let bob_grandpa = pq_grandpa_id_from_seed("//Bob", ConsensusKeyProfile::FixedMlDsa65);

    let charlie_aura = pq_aura_id_from_seed("//Charlie", ConsensusKeyProfile::RotatingFalcon1024);
    let charlie_grandpa =
        pq_grandpa_id_from_seed("//Charlie", ConsensusKeyProfile::RotatingMlDsa65);

    build_pq_chain_spec(
        "Bittensor Mixed Classical + PQ Local",
        "pq_local",
        vec![alice_aura, bob_aura, charlie_aura],
        vec![(alice_grandpa, 1), (bob_grandpa, 1), (charlie_grandpa, 1)],
    )
}
