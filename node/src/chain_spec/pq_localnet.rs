//! Post-quantum and rotating consensus localnet/devnet chain specifications.
//!
//! Leaves the existing `dev`, `local`, `finney`, `devnet`, and `test_finney` chain specs
//! completely untouched so historical genesis hashes and tests never change.

#![allow(clippy::unwrap_used)]

use super::*;
use subtensor_pq_consensus::{
    ConsensusKeyProfile,
    signing::{derive_aura_authority_input, derive_grandpa_authority_input, dev_master_seed},
};

/// Single-authority fixed-quantum (`ML-DSA-65`) development chain spec (`--chain pq-dev`).
pub fn pq_dev_config() -> Result<ChainSpec, String> {
    build_pq_chain_spec(
        "Bittensor PQ Dev",
        "bittensor-pq-dev",
        "pq_dev",
        ChainType::Development,
        vec![(
            "//One",
            ConsensusKeyProfile::FixedMlDsa65,
            ConsensusKeyProfile::FixedMlDsa65,
        )],
    )
}

/// Single-authority quantum-rotating (`RotatingFalcon1024` Aura + `RotatingMlDsa65` GRANDPA)
/// development chain spec (`--chain pq-rotating-dev`).
pub fn pq_rotating_dev_config() -> Result<ChainSpec, String> {
    build_pq_chain_spec(
        "Bittensor PQ Rotating Dev",
        "bittensor-pq-rot-dev",
        "pq_rotating_dev",
        ChainType::Development,
        vec![(
            "//One",
            ConsensusKeyProfile::RotatingFalcon1024,
            ConsensusKeyProfile::RotatingMlDsa65,
        )],
    )
}

/// Three-authority heterogeneous local testnet (`--chain pq-local`) combining all three
/// Bittensor validator key families in one consensus set:
/// - `//One`: Quantum rotating (`RotatingMlDsa65` Aura + `RotatingMlDsa65` GRANDPA)
/// - `//Two`: Fixed quantum (`FixedFalcon1024` Aura + `FixedFalcon1024` GRANDPA)
/// - `//Three`: Rotating classical (`RotatingSr25519` Aura + `RotatingEd25519` GRANDPA)
pub fn pq_local_config() -> Result<ChainSpec, String> {
    build_pq_chain_spec(
        "Bittensor PQ Local",
        "bittensor-pq-local",
        "pq_local",
        ChainType::Local,
        vec![
            (
                "//One",
                ConsensusKeyProfile::RotatingMlDsa65,
                ConsensusKeyProfile::RotatingMlDsa65,
            ),
            (
                "//Two",
                ConsensusKeyProfile::FixedFalcon1024,
                ConsensusKeyProfile::FixedFalcon1024,
            ),
            (
                "//Three",
                ConsensusKeyProfile::RotatingSr25519,
                ConsensusKeyProfile::RotatingEd25519,
            ),
        ],
    )
}

fn build_pq_chain_spec(
    name: &str,
    protocol_id: &str,
    id: &str,
    chain_type: ChainType,
    authorities: Vec<(&str, ConsensusKeyProfile, ConsensusKeyProfile)>,
) -> Result<ChainSpec, String> {
    let wasm_binary = WASM_BINARY.ok_or_else(|| "Development wasm not available".to_string())?;

    let mut properties = sc_service::Properties::new();
    properties.insert("tokenSymbol".into(), "TAO".into());
    properties.insert("tokenDecimals".into(), 9.into());
    properties.insert("ss58Format".into(), 42.into());

    let mut pq_aura = Vec::with_capacity(authorities.len());
    let mut pq_grandpa = Vec::with_capacity(authorities.len());
    for (suri, aura_profile, grandpa_profile) in authorities {
        let seed = dev_master_seed(suri);
        pq_aura.push(
            derive_aura_authority_input(&seed, aura_profile).map_err(|e| {
                format!("failed to derive PQ Aura genesis authority for {suri}: {e}")
            })?,
        );
        pq_grandpa.push(
            derive_grandpa_authority_input(&seed, grandpa_profile, 1).map_err(|e| {
                format!("failed to derive PQ GRANDPA genesis authority for {suri}: {e}")
            })?,
        );
    }

    let balances = vec![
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
    ];

    let genesis_patch = serde_json::json!({
        "balances": { "balances": balances },
        "aura": { "authorities": [] },
        "grandpa": { "authorities": [] },
        "pqConsensus": {
            "activatePqAura": true,
            "activatePqGrandpa": true,
            "auraAuthorities": pq_aura,
            "grandpaAuthorities": pq_grandpa,
        },
        "sudo": {
            "key": Some(get_account_id_from_seed::<sr25519::Public>("Alice"))
        },
        "evmChainId": {
            "chainId": 42,
        },
    });

    Ok(ChainSpec::builder(wasm_binary, Extensions::default())
        .with_name(name)
        .with_protocol_id(protocol_id)
        .with_id(id)
        .with_chain_type(chain_type)
        .with_genesis_config_patch(genesis_patch)
        .with_properties(properties)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_local_genesis_authorities_cover_all_three_key_families() {
        let specs = [
            (
                "//One",
                ConsensusKeyProfile::RotatingMlDsa65,
                ConsensusKeyProfile::RotatingMlDsa65,
            ),
            (
                "//Two",
                ConsensusKeyProfile::FixedFalcon1024,
                ConsensusKeyProfile::FixedFalcon1024,
            ),
            (
                "//Three",
                ConsensusKeyProfile::RotatingSr25519,
                ConsensusKeyProfile::RotatingEd25519,
            ),
        ];
        let mut aura_ids = HashSet::new();
        let mut gp_ids = HashSet::new();
        for (suri, aura_p, gp_p) in specs {
            let seed = dev_master_seed(suri);
            let aura = derive_aura_authority_input(&seed, aura_p).unwrap();
            let gp = derive_grandpa_authority_input(&seed, gp_p, 1).unwrap();
            assert!(aura.descriptor.is_valid());
            assert!(gp.descriptor.is_valid());
            assert!(aura_ids.insert(aura.descriptor.authority_id()));
            assert!(gp_ids.insert(gp.descriptor.authority_id()));
            assert_ne!(aura.descriptor.authority_id(), gp.descriptor.authority_id());
        }
        assert_eq!(aura_ids.len(), 3);
        assert_eq!(gp_ids.len(), 3);
    }
}
