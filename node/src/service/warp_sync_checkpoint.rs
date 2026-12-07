use crate::chain_spec::{GrandpaWarpSyncCheckpoint, GrandpaWarpSyncCheckpointExtension};
use crate::client::FullClient;
use jsonrpsee::RpcModule;
use jsonrpsee::types::ErrorObjectOwned;
use node_subtensor_runtime::{
    GrandpaId,
    opaque::{Block, Header},
};
use sc_client_api::{BlockBackend, HeaderBackend};
use sc_consensus_grandpa::{AuthoritySetChanges, AuthoritySetHardFork, SharedAuthoritySet};
use sc_service::error::Error as ServiceError;
use serde::Serialize;
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_consensus_grandpa::{AuthorityList, GRANDPA_ENGINE_ID, GrandpaApi, SetId};
use sp_runtime::codec::{DecodeAll, Encode};
use sp_runtime::traits::Header as _;
use std::sync::Arc;

const FINALIZED_BLOCK_HEADER: &str = "finalizedBlockHeader";
const GRANDPA_AUTHORITY_SET: &str = "grandpaAuthoritySet";

/// Read and validate a historical GRANDPA signing checkpoint from the chain-spec extension.
pub(super) fn trusted_checkpoint(
    chain_spec: &dyn sc_chain_spec::ChainSpec,
) -> Result<Option<AuthoritySetHardFork<Block, GrandpaId>>, ServiceError> {
    let Some(checkpoint) =
        sc_chain_spec::get_extension::<GrandpaWarpSyncCheckpointExtension>(chain_spec.extensions())
    else {
        return Ok(None);
    };
    let Some(checkpoint) = checkpoint else {
        return Ok(None);
    };

    let header = decode_finalized_header(checkpoint)?;
    validate_transition_header(&header)?;
    let (set_id, authorities) = decode_authority_set(checkpoint)?;
    validate_authorities(&authorities)?;

    Ok(Some(AuthoritySetHardFork {
        set_id,
        block: (header.hash(), *header.number()),
        authorities,
        last_finalized: None,
    }))
}

struct WarpSyncCheckpointRpcContext {
    chain_spec: Box<dyn sc_chain_spec::ChainSpec>,
    client: Arc<FullClient>,
    authority_set: SharedAuthoritySet<sp_core::H256, u32, GrandpaId>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeneratedGrandpaWarpSyncCheckpoint {
    chain_spec_id: String,
    genesis_hash: sp_core::H256,
    grandpa_warp_sync_checkpoint: GrandpaWarpSyncCheckpoint,
}

/// Expose a GRANDPA-only generator for a historical signing checkpoint.
pub(super) fn rpc_methods(
    chain_spec: Box<dyn sc_chain_spec::ChainSpec>,
    client: Arc<FullClient>,
    authority_set: SharedAuthoritySet<sp_core::H256, u32, GrandpaId>,
) -> Result<jsonrpsee::Methods, ServiceError> {
    let mut module = RpcModule::new(WarpSyncCheckpointRpcContext {
        chain_spec,
        client,
        authority_set,
    });
    module
        .register_method("grandpa_genWarpSyncCheckpoint", |_, context, _| {
            generate_warp_sync_checkpoint(context).map_err(internal_rpc_error)
        })
        .map_err(|error| ServiceError::Other(error.to_string()))?;
    Ok(module.into())
}

fn generate_warp_sync_checkpoint(
    context: &WarpSyncCheckpointRpcContext,
) -> Result<GeneratedGrandpaWarpSyncCheckpoint, ServiceError> {
    let changes = authority_change_records(&context.authority_set.authority_set_changes())?;
    let (set_id, block_number) = changes.iter().last().copied().ok_or_else(|| {
        ServiceError::Other("GRANDPA has no finalized authority transition".into())
    })?;

    let transition_hash = context
        .client
        .block_hash(block_number)
        .map_err(|error| ServiceError::Other(error.to_string()))?
        .ok_or_else(|| {
            ServiceError::Other(format!(
                "authority transition block #{block_number} is missing from the local database"
            ))
        })?;
    let header = context
        .client
        .header(transition_hash)
        .map_err(|error| ServiceError::Other(error.to_string()))?
        .ok_or_else(|| {
            ServiceError::Other(format!(
                "authority transition header {transition_hash:?} is missing from the local database"
            ))
        })?;
    if sc_consensus_grandpa::find_scheduled_change_generic::<Block, GrandpaId>(&header).is_none() {
        return Err(ServiceError::Other(format!(
            "authority transition at #{block_number} is not a scheduled GRANDPA change"
        )));
    }
    let has_grandpa_justification = context
        .client
        .justifications(transition_hash)
        .map_err(|error| ServiceError::Other(error.to_string()))?
        .and_then(|justifications| justifications.into_justification(GRANDPA_ENGINE_ID))
        .is_some();
    if !has_grandpa_justification {
        return Err(ServiceError::Other(format!(
            "authority transition at #{block_number} has no retained GRANDPA justification"
        )));
    }

    let authorities =
        fetch_grandpa_authorities_maybe_legacy(&context.client, *header.parent_hash())?;
    validate_authorities(&authorities)?;

    let current_set_id = context.authority_set.set_id();
    if set_id.checked_add(1) != Some(current_set_id) {
        return Err(ServiceError::Other(format!(
            "latest recorded GRANDPA transition ends set {set_id}, but the current set is {current_set_id}"
        )));
    }

    use sp_consensus_grandpa::GrandpaAuthorityId as _;
    let encoded_authority_set = if let Some(legacy_authorities) = authorities
        .iter()
        .map(|(id, weight)| id.as_legacy_ed25519().map(|ed| (ed, *weight)))
        .collect::<Option<Vec<_>>>()
    {
        // Emit legacy untagged Ed25519 format whenever every authority converts losslessly so
        // pre-upgrade nodes can bootstrap from the checkpoint while upgraded nodes decode both.
        (set_id, legacy_authorities).encode()
    } else {
        (set_id, authorities).encode()
    };

    let checkpoint = GrandpaWarpSyncCheckpoint {
        finalized_block_header: format!("0x{}", hex::encode(header.encode())),
        grandpa_authority_set: format!("0x{}", hex::encode(encoded_authority_set)),
    };

    Ok(GeneratedGrandpaWarpSyncCheckpoint {
        chain_spec_id: context.chain_spec.id().into(),
        genesis_hash: context.client.info().genesis_hash,
        grandpa_warp_sync_checkpoint: checkpoint,
    })
}

fn authority_change_records(
    changes: &AuthoritySetChanges<u32>,
) -> Result<Vec<(SetId, u32)>, ServiceError> {
    // `AuthoritySetChanges` is a SCALE newtype around this vector, but its public iterator
    // deliberately rejects histories whose first retained set is non-zero. Finney legitimately
    // begins at a corrected non-zero set ID, so decode the complete retained record here.
    Vec::<(SetId, u32)>::decode_all(&mut changes.encode().as_slice())
        .map_err(|error| ServiceError::Other(error.to_string()))
}

fn fetch_grandpa_authorities_maybe_legacy(
    client: &FullClient,
    at: sp_core::H256,
) -> Result<AuthorityList<GrandpaId>, ServiceError> {
    let api = client.runtime_api();
    let has_v4 = api
        .has_api_with::<dyn GrandpaApi<Block, GrandpaId>, _>(at, |v| v >= 4)
        .map_err(|error| ServiceError::Other(error.to_string()))?;
    if has_v4 {
        return api
            .grandpa_authorities_v4(at)
            .map_err(|error| ServiceError::Other(error.to_string()));
    }
    let legacy = api
        .grandpa_authorities(at)
        .map_err(|error| ServiceError::Other(error.to_string()))?;
    Ok(legacy
        .into_iter()
        .map(|(id, weight)| (GrandpaId::from(id), weight))
        .collect())
}

fn decode_authority_set(
    checkpoint: &GrandpaWarpSyncCheckpoint,
) -> Result<(SetId, AuthorityList<GrandpaId>), ServiceError> {
    let encoded = &checkpoint.grandpa_authority_set;
    let encoded = encoded.strip_prefix("0x").ok_or_else(|| {
        ServiceError::Other(format!(
            "grandpaWarpSyncCheckpoint.{GRANDPA_AUTHORITY_SET} must start with 0x"
        ))
    })?;
    let bytes = hex::decode(encoded).map_err(|error| {
        ServiceError::Other(format!(
            "invalid grandpaWarpSyncCheckpoint.{GRANDPA_AUTHORITY_SET} hex: {error}"
        ))
    })?;

    if let Ok(decoded) = <(SetId, AuthorityList<GrandpaId>)>::decode_all(&mut bytes.as_slice()) {
        return Ok(decoded);
    }

    let (set_id, legacy) = <(SetId, AuthorityList<sp_consensus_grandpa::AuthorityId>)>::decode_all(
        &mut bytes.as_slice(),
    )
    .map_err(|error| {
        ServiceError::Other(format!(
            "invalid grandpaWarpSyncCheckpoint.{GRANDPA_AUTHORITY_SET}: {error}"
        ))
    })?;
    Ok((
        set_id,
        legacy
            .into_iter()
            .map(|(id, weight)| (GrandpaId::from(id), weight))
            .collect(),
    ))
}

fn validate_authorities(authorities: &AuthorityList<GrandpaId>) -> Result<(), ServiceError> {
    if authorities.is_empty() || authorities.iter().any(|(_, weight)| *weight == 0) {
        return Err(ServiceError::Other(
            "trusted GRANDPA authority set must be non-empty with non-zero weights".into(),
        ));
    }
    Ok(())
}

fn validate_transition_header(header: &Header) -> Result<(), ServiceError> {
    if sc_consensus_grandpa::find_scheduled_change_generic::<Block, GrandpaId>(header).is_none() {
        return Err(ServiceError::Other(
            "trusted GRANDPA checkpoint header must contain a scheduled authority change".into(),
        ));
    }
    Ok(())
}

fn internal_rpc_error(error: ServiceError) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32603, error.to_string(), None::<()>)
}

fn decode_finalized_header(checkpoint: &GrandpaWarpSyncCheckpoint) -> Result<Header, ServiceError> {
    let encoded_header = &checkpoint.finalized_block_header;
    let encoded_header = encoded_header.strip_prefix("0x").ok_or_else(|| {
        ServiceError::Other(format!(
            "grandpaWarpSyncCheckpoint.{FINALIZED_BLOCK_HEADER} must start with 0x"
        ))
    })?;
    let bytes = hex::decode(encoded_header).map_err(|error| {
        ServiceError::Other(format!(
            "invalid grandpaWarpSyncCheckpoint.{FINALIZED_BLOCK_HEADER} hex: {error}"
        ))
    })?;

    Header::decode_all(&mut bytes.as_slice()).map_err(|error| {
        ServiceError::Other(format!(
            "invalid grandpaWarpSyncCheckpoint.{FINALIZED_BLOCK_HEADER} header: {error}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sp_core::H256;
    use sp_runtime::codec::Encode;

    #[test]
    fn decodes_trusted_checkpoint_header() {
        let header = Header::new(
            42,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Default::default(),
        );
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: format!("0x{}", hex::encode(header.encode())),
            grandpa_authority_set: "0x".into(),
        };

        let Ok(decoded_header) = decode_finalized_header(&state) else {
            panic!("valid checkpoint header should decode");
        };
        assert_eq!(decoded_header, header);
    }

    #[test]
    fn rejects_checkpoint_header_without_scheduled_change() {
        let header = Header::new(
            42,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Default::default(),
        );

        assert!(validate_transition_header(&header).is_err());
    }

    #[test]
    fn generated_checkpoint_response_is_compact() {
        let response = GeneratedGrandpaWarpSyncCheckpoint {
            chain_spec_id: "bittensor".into(),
            genesis_hash: H256::repeat_byte(4),
            grandpa_warp_sync_checkpoint: GrandpaWarpSyncCheckpoint {
                finalized_block_header: "0x01".into(),
                grandpa_authority_set: "0x02".into(),
            },
        };
        let Ok(value) = serde_json::to_value(response) else {
            panic!("generated checkpoint response should serialize");
        };

        assert_eq!(value.as_object().map(|object| object.len()), Some(3));
        assert_eq!(
            value.get("chainSpecId"),
            Some(&serde_json::json!("bittensor")),
        );
        assert_eq!(
            value.get("genesisHash"),
            Some(&serde_json::json!(H256::repeat_byte(4))),
        );
        assert!(
            value
                .get("grandpaWarpSyncCheckpoint")
                .is_some_and(serde_json::Value::is_object)
        );
    }

    #[test]
    fn decodes_trusted_checkpoint_authorities() {
        let ed_pk = sp_core::ed25519::Public::from_raw([7; 32]);
        let legacy_authorities: AuthorityList<sp_consensus_grandpa::AuthorityId> =
            vec![(sp_consensus_grandpa::AuthorityId::from(ed_pk), 1_u64)];
        let expected_authorities = vec![(GrandpaId::from_ed25519(ed_pk), 1)];
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: "0x".into(),
            grandpa_authority_set: format!(
                "0x{}",
                hex::encode((6_u64, legacy_authorities).encode()),
            ),
        };

        let Ok(decoded_authorities) = decode_authority_set(&state) else {
            panic!("valid checkpoint authority set should decode");
        };
        assert_eq!(decoded_authorities, (6, expected_authorities));
    }

    #[test]
    fn reads_authority_history_with_a_non_zero_initial_set() {
        let changes = AuthoritySetChanges::from(vec![(3, 10), (4, 20), (5, 30)]);
        let Ok(records) = authority_change_records(&changes) else {
            panic!("valid authority history should decode");
        };
        assert_eq!(records, vec![(3, 10), (4, 20), (5, 30)]);
    }

    #[test]
    fn finney_chain_spec_contains_the_verified_transition_checkpoint() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../chainspecs/raw_spec_finney.json");
        let Ok(spec) = crate::chain_spec::ChainSpec::from_json_file(path) else {
            panic!("Finney chain spec should load");
        };
        let Ok(Some(checkpoint)) = trusted_checkpoint(&spec) else {
            panic!("Finney chain spec should contain a valid GRANDPA checkpoint");
        };

        assert_eq!(checkpoint.set_id, 5);
        assert_eq!(checkpoint.block.1, 8_867_448);
        assert_eq!(
            checkpoint.block.0,
            H256::from(hex_literal::hex!(
                "511948e96e1d479d0a92d89bb976638780f2c65a93a5d5be710f22ee15c60200"
            )),
        );
        assert_eq!(checkpoint.authorities.len(), 20);
    }

    #[test]
    fn rejects_missing_checkpoint_fields() {
        let Err(error) = serde_json::from_value::<GrandpaWarpSyncCheckpoint>(serde_json::json!({
            GRANDPA_AUTHORITY_SET: "0x"
        })) else {
            panic!("checkpoint without a finalized header should be rejected");
        };
        assert!(error.to_string().contains(FINALIZED_BLOCK_HEADER));

        let Err(error) = serde_json::from_value::<GrandpaWarpSyncCheckpoint>(serde_json::json!({
            FINALIZED_BLOCK_HEADER: "0x"
        })) else {
            panic!("checkpoint without an authority set should be rejected");
        };
        assert!(error.to_string().contains(GRANDPA_AUTHORITY_SET));
    }

    #[test]
    fn rejects_non_hex_header() {
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: "not-hex".into(),
            grandpa_authority_set: "0x".into(),
        };
        assert!(decode_finalized_header(&state).is_err());

        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: "0xzz".into(),
            grandpa_authority_set: "0x".into(),
        };
        assert!(decode_finalized_header(&state).is_err());
    }

    #[test]
    fn rejects_trailing_scale_data() {
        let header = Header::new(
            42,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Default::default(),
        );
        let mut encoded = header.encode();
        encoded.push(0);
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: format!("0x{}", hex::encode(encoded)),
            grandpa_authority_set: "0x".into(),
        };

        assert!(decode_finalized_header(&state).is_err());

        let mut encoded_authorities = (6_u64, AuthorityList::<GrandpaId>::new()).encode();
        encoded_authorities.push(0);
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: "0x".into(),
            grandpa_authority_set: format!("0x{}", hex::encode(encoded_authorities)),
        };
        assert!(decode_authority_set(&state).is_err());
    }

    #[test]
    fn rejects_invalid_authority_lists() {
        assert!(validate_authorities(&AuthorityList::<GrandpaId>::new()).is_err());

        let authorities = vec![(
            GrandpaId::from_ed25519(sp_core::ed25519::Public::from_raw([7; 32])),
            0,
        )];
        assert!(validate_authorities(&authorities).is_err());
    }
}
