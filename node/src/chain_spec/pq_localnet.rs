// Allowed since it's actually better to panic during chain setup when there is an error
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Post-quantum and mixed-authority local/dev chain specifications:
//! - `pq-dev`: single stateless `FixedMlDsa65` validator (`//One`) placed directly in `Aura` and
//!   `Grandpa` genesis with ZERO `PqConsensus` registrations.
//! - `pq-rotating-dev`: single rotating quantum validator (`//One`, `RotatingFalcon1024` Aura +
//!   `RotatingMlDsa65` GRANDPA) registered in `PqConsensus::GenesisConfig`.
//! - `pq-local`: 3-validator heterogeneous mixed authority set demonstrating 1-by-1 coexistence:
//!   `//Alice` (classical `Sr25519` + `Ed25519`), `//Bob` (stateless `FixedMlDsa65`, zero
//!   registration), and `//Charlie` (registered `RotatingFalcon1024` + `RotatingMlDsa65`).

use super::*;
use subtensor_pq_consensus::{
    ConsensusKeyProfile, ConsensusKeyRegistration, ConsensusRole,
    signing::{
        derive_aura_registration, derive_descriptor, derive_grandpa_registration, dev_master_seed,
    },
};

fn pq_aura_id_from_seed(suri: &str, profile: ConsensusKeyProfile) -> AuraId {
    let seed = dev_master_seed(suri);
    let desc = derive_descriptor(&seed, ConsensusRole::Aura, profile)
        .expect("static dev Aura descriptor derivation succeeds");
    AuraId::from(sp_core::sr25519::Public::from_raw(desc.authority_id()))
}

fn pq_grandpa_id_from_seed(suri: &str, profile: ConsensusKeyProfile) -> GrandpaId {
    let seed = dev_master_seed(suri);
    let desc = derive_descriptor(&seed, ConsensusRole::Grandpa, profile)
        .expect("static dev GRANDPA descriptor derivation succeeds");
    GrandpaId::from(sp_core::ed25519::Public::from_raw(desc.authority_id()))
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
    registrations: Vec<ConsensusKeyRegistration>,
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
        "pqConsensus": {
            "registrations": registrations,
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
        Vec::new(),
    )
}

/// Single-validator dev chain using registered rotating quantum keys (`//One`: `RotatingFalcon1024`
/// Aura + `RotatingMlDsa65` GRANDPA).
pub fn pq_rotating_dev_config() -> Result<ChainSpec, String> {
    let seed = dev_master_seed("//One");
    let aura_reg = derive_aura_registration(&seed, ConsensusKeyProfile::RotatingFalcon1024)
        .expect("dev rotating Aura registration");
    let grandpa_reg = derive_grandpa_registration(&seed, ConsensusKeyProfile::RotatingMlDsa65)
        .expect("dev rotating GRANDPA registration");
    let aura_id = pq_aura_id_from_seed("//One", ConsensusKeyProfile::RotatingFalcon1024);
    let grandpa_id = pq_grandpa_id_from_seed("//One", ConsensusKeyProfile::RotatingMlDsa65);
    build_pq_chain_spec(
        "Bittensor PQ Rotating Dev",
        "pq_rotating_dev",
        vec![aura_id],
        vec![(grandpa_id, 1)],
        vec![aura_reg, grandpa_reg],
    )
}

/// 3-validator heterogeneous mixed localnet:
/// - `//Alice`: classical `Sr25519` Aura + classical `Ed25519` GRANDPA (zero PQ registration)
/// - `//Bob`: stateless `FixedMlDsa65` Aura + stateless `FixedMlDsa65` GRANDPA (zero PQ registration)
/// - `//Charlie`: registered `RotatingFalcon1024` Aura + registered `RotatingMlDsa65` GRANDPA
pub fn pq_local_config() -> Result<ChainSpec, String> {
    let (alice_aura, alice_grandpa) = authority_keys_from_seed("Alice");

    let bob_aura = pq_aura_id_from_seed("//Bob", ConsensusKeyProfile::FixedMlDsa65);
    let bob_grandpa = pq_grandpa_id_from_seed("//Bob", ConsensusKeyProfile::FixedMlDsa65);

    let charlie_seed = dev_master_seed("//Charlie");
    let charlie_aura_reg =
        derive_aura_registration(&charlie_seed, ConsensusKeyProfile::RotatingFalcon1024)
            .expect("Charlie rotating Aura registration");
    let charlie_grandpa_reg =
        derive_grandpa_registration(&charlie_seed, ConsensusKeyProfile::RotatingMlDsa65)
            .expect("Charlie rotating GRANDPA registration");
    let charlie_aura = pq_aura_id_from_seed("//Charlie", ConsensusKeyProfile::RotatingFalcon1024);
    let charlie_grandpa =
        pq_grandpa_id_from_seed("//Charlie", ConsensusKeyProfile::RotatingMlDsa65);

    build_pq_chain_spec(
        "Bittensor Mixed Classical + PQ Local",
        "pq_local",
        vec![alice_aura, bob_aura, charlie_aura],
        vec![(alice_grandpa, 1), (bob_grandpa, 1), (charlie_grandpa, 1)],
        vec![charlie_aura_reg, charlie_grandpa_reg],
    )
}
