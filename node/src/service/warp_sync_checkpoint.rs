use crate::chain_spec::{
    GrandpaWarpSyncCheckpoint, GrandpaWarpSyncCheckpointExtension, TrustedGrandpaCheckpoint,
};
use crate::client::FullClient;
use jsonrpsee::RpcModule;
use jsonrpsee::types::ErrorObjectOwned;
use node_subtensor_runtime::opaque::{Block, Header};
use sc_client_api::{BlockBackend, CallExecutor as _, ExecutorProvider as _, HeaderBackend};
use sc_consensus_grandpa::{AuthoritySetChanges, AuthoritySetHardFork, SharedAuthoritySet};
use sc_service::error::Error as ServiceError;
use serde::Serialize;
use sp_api::{ApiExt as _, ProvideRuntimeApi};
use sp_consensus_grandpa::{
    AuthorityList, ConsensusLog, GRANDPA_ENGINE_ID, GrandpaApi, PqGrandpaConsensusApi,
    ScheduledChange, SetId,
};
use sp_runtime::codec::{Decode, DecodeAll, Encode};
use sp_runtime::traits::Header as _;
use std::sync::Arc;
use subtensor_pq_consensus::PqAuthorityId;

const FINALIZED_BLOCK_HEADER: &str = "finalizedBlockHeader";
const GRANDPA_AUTHORITY_SET: &str = "grandpaAuthoritySet";

/// Read and validate a historical GRANDPA signing checkpoint from the chain-spec extension.
pub(super) fn trusted_checkpoint(
    chain_spec: &dyn sc_chain_spec::ChainSpec,
) -> Result<Option<AuthoritySetHardFork<Block>>, ServiceError> {
    let Some(checkpoint) =
        sc_chain_spec::get_extension::<GrandpaWarpSyncCheckpointExtension>(chain_spec.extensions())
    else {
        return Ok(None);
    };
    let Some(checkpoint) = checkpoint else {
        return Ok(None);
    };

    let header = decode_finalized_header(&checkpoint.checkpoint)?;
    let (set_id, authorities) = decode_authority_set(&checkpoint.checkpoint)?;
    match &checkpoint.finalized_justification {
        None => {
            validate_authorities(&authorities)?;
            validate_transition_header(&header)?;
        }
        Some(encoded) => {
            let bytes = hex::decode(encoded.strip_prefix("0x").ok_or_else(|| {
                ServiceError::Other("finalizedJustification must start with 0x".into())
            })?)
            .map_err(|err| {
                ServiceError::Other(format!("invalid finalizedJustification hex: {err}"))
            })?;
            verify_recovery_justification(&header, set_id, &authorities, &bytes)?;
        }
    }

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
    authority_set: SharedAuthoritySet<sp_core::H256, u32>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeneratedGrandpaWarpSyncCheckpoint<C = GrandpaWarpSyncCheckpoint> {
    chain_spec_id: String,
    genesis_hash: sp_core::H256,
    grandpa_warp_sync_checkpoint: C,
}

/// Expose a GRANDPA-only generator for a historical signing checkpoint.
pub(super) fn rpc_methods(
    chain_spec: Box<dyn sc_chain_spec::ChainSpec>,
    client: Arc<FullClient>,
    authority_set: SharedAuthoritySet<sp_core::H256, u32>,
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
    module
        .register_method(
            "grandpa_genRecoveryWarpSyncCheckpoint",
            |params, context, _| {
                let hash: sp_core::H256 = params.one()?;
                generate_recovery_checkpoint(context, hash).map_err(internal_rpc_error)
            },
        )
        .map_err(|error| ServiceError::Other(error.to_string()))?;
    Ok(module.into())
}

fn find_canonical_scheduled_change(header: &Header) -> Option<ScheduledChange<u32>> {
    header.digest().convert_first(|log| {
        let (id, item) = log.as_consensus()?;
        if id != GRANDPA_ENGINE_ID {
            return None;
        }
        match ConsensusLog::<u32>::decode_all(&mut &item[..]).ok()? {
            ConsensusLog::ScheduledChange(change) => Some(change),
            _ => None,
        }
    })
}

fn find_transition_scheduled_change(header: &Header) -> Option<ScheduledChange<u32>> {
    find_canonical_scheduled_change(header)
        .or_else(|| sc_consensus_grandpa::find_legacy_change::<u32>(header, false).map(|(_, c)| c))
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

    let parent_hash = *header.parent_hash();
    let runtime_api = context.client.runtime_api();
    let pq_api_version = runtime_api
        .api_version::<dyn PqGrandpaConsensusApi<Block>>(parent_hash)
        .map_err(|error| ServiceError::Other(error.to_string()))?;
    let allow_legacy_digest = match pq_api_version {
        None => true,
        Some(_) => {
            let pq_from_set_id = runtime_api
                .pq_grandpa_from_set_id(parent_hash)
                .map_err(|error| ServiceError::Other(error.to_string()))?;
            let runtime_set_id = runtime_api
                .current_set_id(parent_hash)
                .map_err(|error| ServiceError::Other(error.to_string()))?;
            !sp_consensus_grandpa::slh_grandpa_enabled(
                runtime_set_id.saturating_add(1),
                pq_from_set_id,
            )
        }
    };

    let scheduled_change = if pq_api_version.is_some() {
        find_canonical_scheduled_change(&header).or_else(|| {
            allow_legacy_digest
                .then(|| {
                    sc_consensus_grandpa::find_legacy_change::<u32>(&header, false)
                        .map(|(_, change)| change)
                })
                .flatten()
        })
    } else {
        sc_consensus_grandpa::find_legacy_change::<u32>(&header, false).map(|(_, change)| change)
    };
    let Some(change) = scheduled_change else {
        return Err(ServiceError::Other(format!(
            "authority transition at #{block_number} is not a scheduled GRANDPA change"
        )));
    };
    if change.delay != 0 {
        return Err(ServiceError::Other(format!(
            "authority transition at #{block_number} has non-zero GRANDPA delay {}",
            change.delay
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
        grandpa_authorities_with_version(context, parent_hash, block_number, pq_api_version)?;

    let current_set_id = context.authority_set.set_id();
    if set_id.checked_add(1) != Some(current_set_id) {
        return Err(ServiceError::Other(format!(
            "latest recorded GRANDPA transition ends set {set_id}, but the current set is {current_set_id}"
        )));
    }

    let checkpoint = GrandpaWarpSyncCheckpoint {
        finalized_block_header: format!("0x{}", hex::encode(header.encode())),
        grandpa_authority_set: format!("0x{}", hex::encode((set_id, authorities).encode())),
    };

    Ok(GeneratedGrandpaWarpSyncCheckpoint {
        chain_spec_id: context.chain_spec.id().into(),
        genesis_hash: context.client.info().genesis_hash,
        grandpa_warp_sync_checkpoint: checkpoint,
    })
}

/// A forced change has no certificate from the outgoing voters. Pin a later
/// ordinary finalized header whose justification verifies with the independently
/// trusted recovered set. An authority-change header would require different
/// rules for the previous signing set and the next set used for importing state.
fn verify_recovery_justification(
    header: &Header,
    set_id: SetId,
    authorities: &AuthorityList,
    bytes: &[u8],
) -> Result<(), ServiceError> {
    if find_transition_scheduled_change(header).is_some()
        || sc_consensus_grandpa::find_forced_change::<Block>(header).is_some()
        || sc_consensus_grandpa::find_legacy_change::<u32>(header, true).is_some()
    {
        return Err(ServiceError::Other(
            "use an ordinary finalized block after the recovered authority transition".into(),
        ));
    }
    validate_authorities(authorities)?;
    let unique: std::collections::BTreeSet<_> = authorities.iter().map(|(key, _)| key).collect();
    if unique.len() != authorities.len() {
        return Err(ServiceError::Other(
            "duplicate recovery checkpoint voter".into(),
        ));
    }
    let pq = authorities.iter().any(|(key, _)| key.scheme().is_some());
    let proof = sc_consensus_grandpa::GrandpaJustification::<Block>::decode_with_legacy(bytes)
        .map_err(|e| ServiceError::Other(format!("invalid recovery justification: {e}")))?;
    if proof.target() != (*header.number(), header.hash()) {
        return Err(ServiceError::Other(
            "recovery justification does not finalize the checkpoint header".into(),
        ));
    }
    proof
        .verify_with_activation(set_id, authorities, pq.then_some(set_id))
        .map_err(|e| ServiceError::Other(format!("invalid recovery quorum or signing set: {e}")))
}

fn should_use_pq_grandpa_authorities(pq_api_version: Option<u32>) -> bool {
    pq_api_version.is_some_and(|version| version >= 3)
}

fn grandpa_authorities_with_version(
    context: &WarpSyncCheckpointRpcContext,
    at_hash: sp_core::H256,
    block_number: u32,
    pq_api_version: Option<u32>,
) -> Result<AuthorityList, ServiceError> {
    let authorities = if should_use_pq_grandpa_authorities(pq_api_version) {
        context
            .client
            .runtime_api()
            .pq_grandpa_authorities(at_hash)
            .map_err(|error| ServiceError::Other(error.to_string()))?
    } else {
        let raw = context
            .client
            .executor()
            .call(
                at_hash,
                "GrandpaApi_grandpa_authorities",
                &[],
                sp_api::CallContext::Offchain,
            )
            .map_err(|error| ServiceError::Other(error.to_string()))?;
        PqAuthorityId::decode_legacy_weighted_authorities(&raw).ok_or_else(|| {
            ServiceError::Other(format!(
                "failed to decode legacy GRANDPA authorities at #{block_number}"
            ))
        })?
    };
    validate_authorities(&authorities)?;
    Ok(authorities)
}

fn grandpa_authorities_at(
    context: &WarpSyncCheckpointRpcContext,
    at_hash: sp_core::H256,
    block_number: u32,
) -> Result<AuthorityList, ServiceError> {
    let pq_api_version = context
        .client
        .runtime_api()
        .api_version::<dyn PqGrandpaConsensusApi<Block>>(at_hash)
        .map_err(|error| ServiceError::Other(error.to_string()))?;
    grandpa_authorities_with_version(context, at_hash, block_number, pq_api_version)
}

/// Resolve which GRANDPA set ID signed finalized block `number`.
///
/// `AuthoritySetChanges` stores `(ended_set_id, transition_block)` sorted by block number.
/// If `number` is strictly after the last recorded transition it belongs to `current_set_id`;
/// otherwise it belongs to the first recorded set whose transition block is `>= number`.
fn resolve_signing_set_id(current_set_id: SetId, changes: &[(SetId, u32)], number: u32) -> SetId {
    match changes.iter().find(|(_, end_block)| *end_block >= number) {
        Some((historical_set_id, _)) => *historical_set_id,
        None => current_set_id,
    }
}

fn generate_recovery_checkpoint(
    context: &WarpSyncCheckpointRpcContext,
    hash: sp_core::H256,
) -> Result<GeneratedGrandpaWarpSyncCheckpoint<TrustedGrandpaCheckpoint>, ServiceError> {
    let header = context
        .client
        .header(hash)
        .map_err(|e| ServiceError::Other(e.to_string()))?
        .ok_or_else(|| ServiceError::Other("unknown recovery checkpoint header".into()))?;
    let number = *header.number();
    if number > context.client.info().finalized_number
        || context
            .client
            .block_hash(number)
            .map_err(|e| ServiceError::Other(e.to_string()))?
            != Some(hash)
    {
        return Err(ServiceError::Other(
            "recovery checkpoint is outside the finalized canonical chain".into(),
        ));
    }
    let proof = context
        .client
        .justifications(hash)
        .map_err(|e| ServiceError::Other(e.to_string()))?
        .and_then(|proofs| proofs.into_justification(GRANDPA_ENGINE_ID))
        .ok_or_else(|| {
            ServiceError::Other(
                "select a finalized block with a retained GRANDPA justification".into(),
            )
        })?;
    let (current_set_id, current_authorities) = context.authority_set.current_authority_list();
    let changes = authority_change_records(&context.authority_set.authority_set_changes())?;
    let target_set_id = resolve_signing_set_id(current_set_id, &changes, number);
    let authorities = if target_set_id == current_set_id {
        current_authorities
    } else {
        grandpa_authorities_at(context, hash, number).map_err(|e| {
            ServiceError::Other(format!(
                "cannot resolve historical GRANDPA voters for set {target_set_id} at #{number} \
                 (archive state at #{number} is required after a subsequent rotation): {e}"
            ))
        })?
    };
    Ok(GeneratedGrandpaWarpSyncCheckpoint {
        chain_spec_id: context.chain_spec.id().into(),
        genesis_hash: context.client.info().genesis_hash,
        grandpa_warp_sync_checkpoint: recovery_checkpoint(
            &header,
            target_set_id,
            &authorities,
            &proof,
        )?,
    })
}

fn recovery_checkpoint(
    header: &Header,
    set_id: SetId,
    authorities: &AuthorityList,
    proof: &[u8],
) -> Result<TrustedGrandpaCheckpoint, ServiceError> {
    verify_recovery_justification(header, set_id, authorities, proof)?;
    Ok(TrustedGrandpaCheckpoint {
        checkpoint: GrandpaWarpSyncCheckpoint {
            finalized_block_header: format!("0x{}", hex::encode(header.encode())),
            grandpa_authority_set: format!("0x{}", hex::encode((set_id, authorities).encode())),
        },
        finalized_justification: Some(format!("0x{}", hex::encode(proof))),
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

fn decode_authority_set(
    checkpoint: &GrandpaWarpSyncCheckpoint,
) -> Result<(SetId, AuthorityList), ServiceError> {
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

    let mut input = bytes.as_slice();
    let set_id = SetId::decode(&mut input).map_err(|error| {
        ServiceError::Other(format!(
            "invalid grandpaWarpSyncCheckpoint.{GRANDPA_AUTHORITY_SET}: {error}"
        ))
    })?;
    // Pre-500 checkpoints encode raw 32-byte Ed25519 keys (40 bytes per entry).
    // Every non-empty post-500 canonical `AuthorityList` entry is >= 41 bytes,
    // so exact-length legacy decoding is mathematically disjoint from canonical SCALE.
    if let Some(authorities) = PqAuthorityId::decode_legacy_weighted_authorities(input) {
        return Ok((set_id, authorities));
    }
    let authorities = AuthorityList::decode_all(&mut input).map_err(|error| {
        ServiceError::Other(format!(
            "invalid grandpaWarpSyncCheckpoint.{GRANDPA_AUTHORITY_SET}: {error}"
        ))
    })?;
    Ok((set_id, authorities))
}

fn validate_authorities(authorities: &AuthorityList) -> Result<(), ServiceError> {
    if authorities.is_empty() || authorities.iter().any(|(_, weight)| *weight == 0) {
        return Err(ServiceError::Other(
            "trusted GRANDPA authority set must be non-empty with non-zero weights".into(),
        ));
    }
    Ok(())
}

fn validate_transition_header(header: &Header) -> Result<(), ServiceError> {
    let Some(change) = find_transition_scheduled_change(header) else {
        return Err(ServiceError::Other(
            "trusted GRANDPA checkpoint header must contain a scheduled authority change".into(),
        ));
    };
    if change.delay != 0 {
        return Err(ServiceError::Other(format!(
            "trusted GRANDPA checkpoint header must enact immediately (delay == 0, found {})",
            change.delay,
        )));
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
    use sp_runtime::codec::{Compact, Encode};
    use sp_runtime::generic::{Digest, DigestItem};
    use subtensor_pq_consensus::ConsensusSchemeId;

    fn legacy_scheduled_change_digest(keys: &[([u8; 32], u64)], delay: u32) -> DigestItem {
        let mut payload = vec![1u8]; // ConsensusLog::ScheduledChange discriminant
        payload.extend(Compact(keys.len() as u32).encode());
        for (key, weight) in keys {
            payload.extend(key);
            payload.extend(weight.to_le_bytes());
        }
        payload.extend(delay.encode());
        DigestItem::Consensus(GRANDPA_ENGINE_ID, payload)
    }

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
    fn recovered_voters_can_checkpoint_an_ordinary_finalized_header() {
        use sp_consensus_grandpa::{Message, Precommit};
        use sp_core::Pair as _;

        let header = Header::new(
            42,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Default::default(),
        );
        let pair = sp_core::ed25519::Pair::from_seed(&[1; 32]);
        let id = PqAuthorityId::Legacy(pair.public().0);
        let voters = vec![(id.clone(), 1)];
        let precommit = Precommit::<Header>::new(header.hash(), 42);
        let signature = pair.sign(&sp_consensus_grandpa::localized_payload(
            1,
            7,
            &Message::<Header>::Precommit(precommit.clone()),
        ));
        let proof = (
            1u64,
            (
                header.hash(),
                42u32,
                vec![(precommit, signature, pair.public())],
            ),
            Vec::<Header>::new(),
        )
            .encode();
        assert!(verify_recovery_justification(&header, 7, &voters, &proof).is_ok());
        assert!(verify_recovery_justification(&header, 8, &voters, &proof).is_err());
        let wrong_header = Header::new(
            43,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            header.hash(),
            Default::default(),
        );
        assert!(verify_recovery_justification(&wrong_header, 7, &voters, &proof).is_err());
    }

    #[test]
    fn mixed_checkpoint_requires_votes_from_both_schemes() -> Result<(), Box<dyn std::error::Error>>
    {
        use sp_consensus_grandpa::{AuthoritySignature, Message, Precommit};
        use sp_core::Pair as _;
        use subtensor_pq_consensus::{GRANDPA_CONTEXT, PqAuthoritySignature};

        let header = Header::new(
            42,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Default::default(),
        );
        let precommit = Precommit::<Header>::new(header.hash(), 42);
        let payload = sp_consensus_grandpa::localized_payload(
            1,
            7,
            &Message::<Header>::Precommit(precommit.clone()),
        );
        let legacy = sp_core::ed25519::Pair::from_seed(&[1; 32]);
        let legacy_id = PqAuthorityId::Legacy(legacy.public().0);
        let scheme = ConsensusSchemeId::MlDsa44;
        let seed = [2; 32];
        let pq = PqAuthorityId::new(scheme, scheme.public_from_seed(&seed).ok_or("seed")?)
            .ok_or("PQ key")?;
        let roster = vec![(legacy_id.clone(), 1), (pq.clone(), 1)];
        let classical = (
            precommit.clone(),
            AuthoritySignature::Legacy(legacy.sign(&payload).into()),
            legacy_id,
        );
        let pq_vote = (
            precommit,
            AuthoritySignature::Ml(
                PqAuthoritySignature::new(
                    scheme,
                    scheme
                        .sign(&seed, &payload, GRANDPA_CONTEXT, None)
                        .ok_or("signature")?,
                )
                .ok_or("tagged signature")?,
            ),
            pq,
        );
        let check = |votes| {
            let proof = (1u64, (header.hash(), 42u32, votes), Vec::<Header>::new()).encode();
            verify_recovery_justification(&header, 7, &roster, &proof)
        };
        assert!(check(vec![classical.clone()]).is_err());
        assert!(check(vec![pq_vote.clone()]).is_err());
        check(vec![classical, pq_vote])?;
        Ok(())
    }

    // Fresh warp-sync clients need a usable, proven checkpoint after the forced PQ handoff.
    // PROTECTED_REGRESSION: changes require explicit human approval.
    #[test]
    fn recovered_pq_set_exports_and_loads_an_ordinary_finalized_checkpoint()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::chain_spec::{ChainSpec, Extensions};
        use sp_consensus_grandpa::{AuthoritySignature, Message, Precommit};
        use subtensor_pq_consensus::{GRANDPA_CONTEXT, PqAuthoritySignature};

        let set_id = 7u64;
        let scheme = ConsensusSchemeId::MlDsa44;
        let seed = [1u8; 32];
        let key = PqAuthorityId::new(scheme, scheme.public_from_seed(&seed).ok_or("seed")?)
            .ok_or("authority")?;
        let voters = vec![(key.clone(), 1)];
        let handoff = Header::new(
            41,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Digest {
                logs: vec![DigestItem::Consensus(
                    GRANDPA_ENGINE_ID,
                    ConsensusLog::<u32>::ForcedChange(
                        40,
                        ScheduledChange {
                            next_authorities: voters.clone(),
                            delay: 0,
                        },
                    )
                    .encode(),
                )],
            },
        );
        let header = Header::new(
            42,
            H256::repeat_byte(4),
            H256::repeat_byte(5),
            handoff.hash(),
            Default::default(),
        );
        let sign = |h: &Header| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
            let precommit = Precommit::<Header>::new(h.hash(), *h.number());
            let payload = sp_consensus_grandpa::localized_payload(
                1,
                set_id,
                &Message::<Header>::Precommit(precommit.clone()),
            );
            let signature = scheme
                .sign(&seed, &payload, GRANDPA_CONTEXT, None)
                .ok_or("signature")?;
            let signature = AuthoritySignature::Ml(
                PqAuthoritySignature::new(scheme, signature).ok_or("tagged signature")?,
            );
            Ok((
                1u64,
                (
                    h.hash(),
                    *h.number(),
                    vec![(precommit, signature, key.clone())],
                ),
                Vec::<Header>::new(),
            )
                .encode())
        };
        let proof = sign(&header)?;
        assert!(recovery_checkpoint(&handoff, set_id, &voters, &sign(&handoff)?).is_err());
        assert!(recovery_checkpoint(&header, set_id + 1, &voters, &proof).is_err());

        let checkpoint = recovery_checkpoint(&header, set_id, &voters, &proof)?;
        let mut json = serde_json::to_value(checkpoint)?;
        let load = |checkpoint: serde_json::Value| -> Result<_, Box<dyn std::error::Error>> {
            let extensions: Extensions = serde_json::from_value(serde_json::json!({
                "grandpaWarpSyncCheckpoint": checkpoint,
            }))?;
            let spec = ChainSpec::builder(&[], extensions).build();
            Ok(trusted_checkpoint(&spec)?.ok_or("missing checkpoint")?)
        };
        let decoded = load(json.clone())?;
        assert_eq!(decoded.block, (header.hash(), *header.number()));
        assert_eq!(decoded.set_id, set_id);
        assert_eq!(decoded.authorities, voters);
        json.as_object_mut()
            .ok_or("checkpoint object")?
            .insert("finalizedJustification".into(), serde_json::json!("0x00"));
        assert!(load(json.clone()).is_err());
        json.as_object_mut()
            .ok_or("checkpoint object")?
            .remove("finalizedJustification");
        assert!(load(json).is_err());
        Ok(())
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
    fn validates_pre_501_legacy_transition_header_with_colliding_keys() {
        let keys: Vec<([u8; 32], u64)> = [0x00u8, 0x01, 0x80, 0x81, 0x82, 0x83, 0x84]
            .into_iter()
            .enumerate()
            .map(|(i, b)| ([b; 32], (i as u64) + 1))
            .collect();
        let header = Header::new(
            42,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Digest {
                logs: vec![legacy_scheduled_change_digest(&keys, 0)],
            },
        );
        assert!(validate_transition_header(&header).is_ok());
    }

    #[test]
    fn rejects_transition_header_with_nonzero_delay() {
        let canonical_header = Header::new(
            42,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Digest {
                logs: vec![DigestItem::Consensus(
                    GRANDPA_ENGINE_ID,
                    ConsensusLog::<u32>::ScheduledChange(ScheduledChange {
                        next_authorities: vec![(PqAuthorityId::Legacy([7; 32]), 1)],
                        delay: 3,
                    })
                    .encode(),
                )],
            },
        );
        assert!(validate_transition_header(&canonical_header).is_err());

        let legacy_header = Header::new(
            42,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Digest {
                logs: vec![legacy_scheduled_change_digest(&[([0x82; 32], 1)], 3)],
            },
        );
        assert!(validate_transition_header(&legacy_header).is_err());
    }

    #[test]
    fn decodes_pre_501_legacy_checkpoint_authorities_with_colliding_prefix_bytes() {
        let raw_entries: Vec<([u8; 32], u64)> = [0x00u8, 0x01, 0x80, 0x81, 0x82, 0x83, 0x84, 0x42]
            .into_iter()
            .enumerate()
            .map(|(i, b)| ([b; 32], (i as u64) + 1))
            .collect();
        let mut encoded = 5_u64.encode();
        encoded.extend(Compact(raw_entries.len() as u32).encode());
        for (key, weight) in &raw_entries {
            encoded.extend(key);
            encoded.extend(weight.to_le_bytes());
        }
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: "0x".into(),
            grandpa_authority_set: format!("0x{}", hex::encode(encoded)),
        };

        let Ok((set_id, decoded)) = decode_authority_set(&state) else {
            panic!("pre-500 raw legacy checkpoint authority set should decode");
        };
        assert_eq!(set_id, 5);
        let expected: AuthorityList = raw_entries
            .into_iter()
            .map(|(key, weight)| (PqAuthorityId::Legacy(key), weight))
            .collect();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn decodes_post_501_pq_checkpoint_authorities_and_validates_zero_delay_header() {
        let authorities = vec![
            (
                PqAuthorityId::new(ConsensusSchemeId::SlhDsaShake128s, vec![1; 32])
                    .unwrap_or_else(|| panic!("valid SLH key")),
                1,
            ),
            (
                PqAuthorityId::new(ConsensusSchemeId::MlDsa44, vec![2; 1312])
                    .unwrap_or_else(|| panic!("valid ML-DSA-44 key")),
                2,
            ),
        ];
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: "0x".into(),
            grandpa_authority_set: format!(
                "0x{}",
                hex::encode((9_u64, authorities.clone()).encode()),
            ),
        };
        let Ok(decoded) = decode_authority_set(&state) else {
            panic!("post-500 PQ checkpoint authority set should decode");
        };
        assert_eq!(decoded, (9, authorities.clone()));

        let header = Header::new(
            100,
            H256::repeat_byte(1),
            H256::repeat_byte(2),
            H256::repeat_byte(3),
            Digest {
                logs: vec![DigestItem::Consensus(
                    GRANDPA_ENGINE_ID,
                    ConsensusLog::<u32>::ScheduledChange(ScheduledChange {
                        next_authorities: authorities,
                        delay: 0,
                    })
                    .encode(),
                )],
            },
        );
        assert!(validate_transition_header(&header).is_ok());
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
        let authorities = vec![(sp_consensus_grandpa::AuthorityId::Legacy([7; 32]), 1)];
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: "0x".into(),
            grandpa_authority_set: format!(
                "0x{}",
                hex::encode((6_u64, authorities.clone()).encode()),
            ),
        };

        let Ok(decoded_authorities) = decode_authority_set(&state) else {
            panic!("valid checkpoint authority set should decode");
        };
        assert_eq!(decoded_authorities, (6, authorities));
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

        let mut encoded_authorities = (6_u64, AuthorityList::new()).encode();
        encoded_authorities.push(0);
        let state = GrandpaWarpSyncCheckpoint {
            finalized_block_header: "0x".into(),
            grandpa_authority_set: format!("0x{}", hex::encode(encoded_authorities)),
        };
        assert!(decode_authority_set(&state).is_err());
    }

    #[test]
    fn rejects_invalid_authority_lists() {
        assert!(validate_authorities(&AuthorityList::new()).is_err());

        let authorities = vec![(sp_consensus_grandpa::AuthorityId::Legacy([7; 32]), 0)];
        assert!(validate_authorities(&authorities).is_err());
    }

    #[test]
    fn resolves_historical_signing_set_id_after_later_rotations() {
        let changes = vec![(5u64, 100u32), (6u64, 200u32)];
        // Block 50 was finalized in historical set 5 even though current set is 7.
        assert_eq!(resolve_signing_set_id(7, &changes, 50), 5);
        // Block 150 was finalized in historical set 6.
        assert_eq!(resolve_signing_set_id(7, &changes, 150), 6);
        // Block 201 is after all recorded transitions, so it uses current set 7.
        assert_eq!(resolve_signing_set_id(7, &changes, 201), 7);
        // Empty transition history uses the current set.
        assert_eq!(resolve_signing_set_id(3, &[], 42), 3);
    }

    #[test]
    fn pq_grandpa_authorities_requires_pq_consensus_api_v3() {
        use sp_api::RuntimeApiInfo;

        assert_ne!(
            <dyn PqGrandpaConsensusApi<Block> as RuntimeApiInfo>::ID,
            <dyn GrandpaApi<Block> as RuntimeApiInfo>::ID
        );
        assert_eq!(
            <dyn PqGrandpaConsensusApi<Block> as RuntimeApiInfo>::VERSION,
            3
        );
        assert!(!should_use_pq_grandpa_authorities(None));
        assert!(!should_use_pq_grandpa_authorities(Some(1)));
        assert!(!should_use_pq_grandpa_authorities(Some(2)));
        assert!(should_use_pq_grandpa_authorities(Some(3)));
        assert!(should_use_pq_grandpa_authorities(Some(4)));
    }
}
