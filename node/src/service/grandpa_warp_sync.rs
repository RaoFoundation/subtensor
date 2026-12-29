use node_subtensor_runtime::opaque::Block;
use sc_chain_spec::ChainType;
use sc_consensus_grandpa::{
    AuthoritySetHardFork, SharedAuthoritySet,
    warp_proof::{HardForks, NetworkProvider},
};
use sp_consensus_grandpa::{AuthorityId, AuthorityList, SetId};
use sp_core::H256;
use sp_runtime::traits::NumberFor;
use std::sync::Arc;

const FINNEY_GENESIS: H256 = H256(hex_literal::hex!(
    "2f0555cc76fc2840a25a6ea3b9637146806f1f44b090c175ffde2a7e5ab36c03"
));
const TESTNET_GENESIS: H256 = H256(hex_literal::hex!(
    "8f9cf856bf558a14440e75569c9e58594757048d7b3a84b5d25f6bd978263105"
));

pub(super) enum Config {
    TestnetCheckpoints(Vec<AuthoritySetHardFork<Block>>),
    OneTimeInitialSetId(SetId),
    InitialSetId(u64),
}

pub(super) fn config(genesis_hash: H256, chain_type: ChainType) -> Config {
    if genesis_hash == TESTNET_GENESIS {
        Config::TestnetCheckpoints(testnet_checkpoints())
    } else if genesis_hash == FINNEY_GENESIS {
        Config::OneTimeInitialSetId(3)
    } else {
        let set_id = match chain_type {
            ChainType::Live => 3,
            ChainType::Development => 2,
            _ => 0,
        };
        Config::InitialSetId(set_id)
    }
}

impl Config {
    pub(super) fn log_message(&self) -> String {
        match self {
            Self::TestnetCheckpoints(_) => "Testnet GRANDPA warp sync checkpoints enabled.".into(),
            Self::OneTimeInitialSetId(set_id) => {
                format!(
                    "Finney GRANDPA warp sync one-time initial set ID patch enabled. Set ID = \
                     {set_id}"
                )
            }
            Self::InitialSetId(set_id) => {
                format!("GRANDPA warp sync initial set ID patch enabled. Set ID = {set_id}")
            }
        }
    }

    pub(super) fn one_time_initial_set_id(&self, has_trusted_checkpoint: bool) -> Option<SetId> {
        match self {
            Self::OneTimeInitialSetId(set_id) => Some(*set_id),
            // A checkpoint requires the hard-fork mode below, so preserve the initial offset in
            // the outer verifier instead of losing it when `ReinitializeSetId` is replaced.
            Self::InitialSetId(set_id) if has_trusted_checkpoint => Some(*set_id),
            Self::TestnetCheckpoints(_) | Self::InitialSetId(_) => None,
        }
    }

    pub(super) fn into_hard_forks(
        self,
        trusted_checkpoint: Option<AuthoritySetHardFork<Block>>,
    ) -> HardForks<Block> {
        match self {
            Self::TestnetCheckpoints(mut checkpoints) => {
                checkpoints.extend(trusted_checkpoint);
                HardForks::new_hard_forked_authorities(checkpoints)
            }
            // Preserve Finney's historical initial set ID for checkpoint-free warp proof
            // generation (`HardForks::new_initial_set_id(set_id)`) as well as verification
            // via `NetworkProvider::with_initial_set_id` (which seeds the initial verifier
            // set ID once at warp-sync start without reapplying it to subsequent proofs).
            Self::OneTimeInitialSetId(set_id) => trusted_checkpoint.map_or_else(
                || HardForks::new_initial_set_id(set_id),
                |checkpoint| HardForks::new_hard_forked_authorities(vec![checkpoint]),
            ),
            Self::InitialSetId(set_id) => trusted_checkpoint.map_or_else(
                || HardForks::new_initial_set_id(set_id),
                |checkpoint| HardForks::new_hard_forked_authorities(vec![checkpoint]),
            ),
        }
    }
}

pub(super) fn network_provider<Backend>(
    genesis_hash: H256,
    chain_type: ChainType,
    backend: Arc<Backend>,
    authority_set: SharedAuthoritySet<H256, NumberFor<Block>>,
    trusted_checkpoint: Option<AuthoritySetHardFork<Block>>,
) -> NetworkProvider<Block, Backend>
where
    Backend: sc_client_api::Backend<Block> + 'static,
{
    let warp_sync_config = config(genesis_hash, chain_type);
    log::warn!("{}", warp_sync_config.log_message());
    let initial_set_id = warp_sync_config.one_time_initial_set_id(trusted_checkpoint.is_some());
    let required_checkpoint = trusted_checkpoint
        .as_ref()
        .map(|checkpoint| checkpoint.block);
    let mut provider = NetworkProvider::new(
        backend,
        authority_set,
        warp_sync_config.into_hard_forks(trusted_checkpoint),
    )
    .with_verified_state_import();
    if let Some(block) = required_checkpoint {
        provider = provider.with_required_checkpoint(block);
    }
    if let Some(initial_set_id) = initial_set_id {
        provider = provider.with_initial_set_id(initial_set_id);
    }
    provider
}

#[allow(clippy::expect_used)]
fn testnet_checkpoint_authorities() -> AuthorityList {
    [
        hex_literal::hex!("dc832c3b7bdfc721e90e5ee9e532c06b62a0def3c79dab5324460d938db6600a"),
        hex_literal::hex!("c8a00ef71912b3868b101cb70ebd029999d1c9b6a1390122a98f60d72b9a0fc4"),
        hex_literal::hex!("ee70f7b52998c2b4f3d42e509e8360cda92b0cd4ca100cd4d32be5a1ac297909"),
        hex_literal::hex!("b57a038c9139a060358f3b654df74a1cb6d15bcdb8438bcebd64ce67ec4301eb"),
        hex_literal::hex!("755f75dfc66aaa3b1e761a8845249509b8bd2fdf0d94cb74e1e12e1e0f4d3519"),
        hex_literal::hex!("d97a64267f177505b0565a18677c9f5d4284d7f2eb96d515556e7e52217f82e9"),
    ]
    .into_iter()
    .map(|bytes| (AuthorityId::from(bytes), 1))
    .collect()
}

fn testnet_checkpoints() -> Vec<AuthoritySetHardFork<Block>> {
    let authorities = testnet_checkpoint_authorities();

    [
        (
            1,
            4_589_686,
            hex_literal::hex!("2b001bfdec34d007ab2ac07f712e64d0cb1a6fb4b51f7d47bfb3c7d7336a689b"),
        ),
        (
            3,
            5_534_451,
            hex_literal::hex!("4d643da5fd7cd2b9ceb795091643e7223819e2a01f942ac049c5b928f7e30dc4"),
        ),
    ]
    .into_iter()
    .map(|(set_id, number, hash)| AuthoritySetHardFork {
        set_id,
        block: (H256::from(hash), number),
        authorities: authorities.clone(),
        last_finalized: None,
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codec::Encode;
    use node_subtensor_runtime::opaque::Header;
    use sc_consensus_grandpa::AuthoritySet;
    use sc_network_sync::strategy::warp::{EncodedProof, VerificationResult, WarpSyncProvider};
    use sp_consensus_grandpa::{
        ConsensusLog, GRANDPA_ENGINE_ID, Message, Precommit, ScheduledChange,
    };
    use sp_core::Pair as _;
    use sp_runtime::{Digest, DigestItem, traits::Header as _};

    fn make_header(number: u32, next_authorities: Option<AuthorityList>) -> Header {
        let mut digest = Digest::default();
        if let Some(next_authorities) = next_authorities {
            digest.push(DigestItem::Consensus(
                GRANDPA_ENGINE_ID,
                ConsensusLog::<u32>::ScheduledChange(ScheduledChange {
                    delay: 0,
                    next_authorities,
                })
                .encode(),
            ));
        }
        Header::new(
            number,
            Default::default(),
            Default::default(),
            Default::default(),
            digest,
        )
    }

    fn sign_legacy_fragment(
        header: &Header,
        set_id: SetId,
        pair: &sp_core::ed25519::Pair,
    ) -> Vec<u8> {
        let precommit = Precommit::<Header>::new(header.hash(), header.number);
        let signature = pair.sign(&sp_consensus_grandpa::localized_payload(
            1,
            set_id,
            &Message::<Header>::Precommit(precommit.clone()),
        ));
        let justification = (
            1u64,
            (
                header.hash(),
                header.number,
                vec![(precommit, signature, pair.public())],
            ),
            Vec::<Header>::new(),
        );
        (header, justification).encode()
    }

    fn encode_warp_proof(encoded_fragments: &[Vec<u8>], is_finished: bool) -> EncodedProof {
        let mut out = codec::Compact(encoded_fragments.len() as u32).encode();
        for fragment in encoded_fragments {
            out.extend_from_slice(fragment);
        }
        is_finished.encode_to(&mut out);
        EncodedProof(out)
    }

    #[test]
    fn checkpoints_are_exactly_testnet_genesis_scoped() {
        assert!(matches!(
            config(TESTNET_GENESIS, ChainType::Live),
            Config::TestnetCheckpoints(_)
        ));
        assert!(matches!(
            config(FINNEY_GENESIS, ChainType::Live),
            Config::OneTimeInitialSetId(3)
        ));
        assert!(matches!(
            config(H256::zero(), ChainType::Live),
            Config::InitialSetId(3)
        ));
        assert!(matches!(
            config(H256::zero(), ChainType::Development),
            Config::InitialSetId(2)
        ));
        assert!(matches!(
            config(H256::zero(), ChainType::Local),
            Config::InitialSetId(0)
        ));
    }

    #[test]
    fn testnet_checkpoints_use_historical_signing_sets() {
        let checkpoints = testnet_checkpoints();
        let [first, second] = checkpoints.as_slice() else {
            panic!("expected exactly two testnet warp checkpoints");
        };

        assert_eq!((first.set_id, first.block.1), (1, 4_589_686));
        assert_eq!(
            first.block.0,
            H256::from(hex_literal::hex!(
                "2b001bfdec34d007ab2ac07f712e64d0cb1a6fb4b51f7d47bfb3c7d7336a689b"
            ))
        );
        assert_eq!((second.set_id, second.block.1), (3, 5_534_451));
        assert_eq!(
            second.block.0,
            H256::from(hex_literal::hex!(
                "4d643da5fd7cd2b9ceb795091643e7223819e2a01f942ac049c5b928f7e30dc4"
            ))
        );
        assert_eq!(first.authorities.len(), 6);
        assert_eq!(first.authorities, second.authorities);
        let authority_ids: Vec<&[u8]> = first
            .authorities
            .iter()
            .map(|(authority_id, _)| AsRef::<[u8]>::as_ref(authority_id))
            .collect();
        let expected_authority_ids = [
            hex_literal::hex!("dc832c3b7bdfc721e90e5ee9e532c06b62a0def3c79dab5324460d938db6600a"),
            hex_literal::hex!("c8a00ef71912b3868b101cb70ebd029999d1c9b6a1390122a98f60d72b9a0fc4"),
            hex_literal::hex!("ee70f7b52998c2b4f3d42e509e8360cda92b0cd4ca100cd4d32be5a1ac297909"),
            hex_literal::hex!("b57a038c9139a060358f3b654df74a1cb6d15bcdb8438bcebd64ce67ec4301eb"),
            hex_literal::hex!("755f75dfc66aaa3b1e761a8845249509b8bd2fdf0d94cb74e1e12e1e0f4d3519"),
            hex_literal::hex!("d97a64267f177505b0565a18677c9f5d4284d7f2eb96d515556e7e52217f82e9"),
        ];
        let expected_authority_ids = expected_authority_ids
            .iter()
            .map(|id| id.as_slice())
            .collect::<Vec<_>>();
        assert_eq!(authority_ids, expected_authority_ids);
    }

    #[test]
    fn second_testnet_checkpoint_verifies_with_historical_signing_set_id() {
        use sc_consensus_grandpa::GrandpaJustification;

        // Stored GRANDPA justification for testnet block 5,534,451. Keeping this historical
        // boundary in the test prevents runtime state at the current tip from being mistaken for
        // the set ID that actually signed the checkpoint.
        let encoded = hex_literal::hex!(
            "2c320c00000000004d643da5fd7cd2b9ceb795091643e7223819e2a01f942ac049c5b928f7e30dc4f3725400144d643da5fd7cd2b9ceb795091643e7223819e2a01f942ac049c5b928f7e30dc4f3725400072a8a1a2567ca0633ac6497e47c95067ea208eb125b43664129aed09ec7e5c055a4bf320d879b4c0ed644c539a10ffa9c61eb2a464d78fd04950081f0aa7501755f75dfc66aaa3b1e761a8845249509b8bd2fdf0d94cb74e1e12e1e0f4d35194d643da5fd7cd2b9ceb795091643e7223819e2a01f942ac049c5b928f7e30dc4f37254000a97aafb8a64e0bb41f82cb83badfa6c882433b3acfe03d070f8ffc8d4164dc94611045932a1396ec3a893275b561dba13f9ff1968574d0b93d08ce56b069807b57a038c9139a060358f3b654df74a1cb6d15bcdb8438bcebd64ce67ec4301eb4d643da5fd7cd2b9ceb795091643e7223819e2a01f942ac049c5b928f7e30dc4f3725400971a2c21924c9723121767be46be8e7bac1099aadd6e19401a85e8fc5238364823fb92235535716426f13ef469c1c07808d5125cfb79f65400f1c407bb39e80bc8a00ef71912b3868b101cb70ebd029999d1c9b6a1390122a98f60d72b9a0fc44d643da5fd7cd2b9ceb795091643e7223819e2a01f942ac049c5b928f7e30dc4f37254009469bd1c254becf32318bb5bc96c98d0dfa4fe652613e129f2edb9ed4a8904c9b5f26ef22b09ac25339680578ef9116f0b79d6a6d7701292b57b8572869a3702dc832c3b7bdfc721e90e5ee9e532c06b62a0def3c79dab5324460d938db6600a4d643da5fd7cd2b9ceb795091643e7223819e2a01f942ac049c5b928f7e30dc4f37254002e2bd65267a52080e7635e82dd5dbf891b42549598e244b7ff0e01b88a5187796133bc48bd7713b1025d625f56811a134fbbae38e85b01082b7557755c085602ee70f7b52998c2b4f3d42e509e8360cda92b0cd4ca100cd4d32be5a1ac29790900"
        );
        let Ok(justification) = GrandpaJustification::<Block>::decode_with_legacy(&encoded) else {
            panic!("stored testnet checkpoint justification must decode");
        };
        let checkpoints = testnet_checkpoints();
        let [_, checkpoint] = checkpoints.as_slice() else {
            panic!("expected exactly two testnet warp checkpoints");
        };

        assert!(
            justification
                .verify(checkpoint.set_id, &checkpoint.authorities)
                .is_ok()
        );
        assert!(justification.verify(2, &checkpoint.authorities).is_err());
    }

    // PROTECTED_REGRESSION: finney initial set id is applied only at warp sync start; changes require explicit human approval.
    #[test]
    fn finney_initial_set_id_is_applied_only_at_warp_sync_start() {
        let alice = sp_core::ed25519::Pair::from_seed(&[1; 32]);
        let bob = sp_core::ed25519::Pair::from_seed(&[2; 32]);
        let charlie = sp_core::ed25519::Pair::from_seed(&[3; 32]);
        let alice_auths: AuthorityList = vec![(AuthorityId::from(alice.public().0), 1)];
        let bob_auths: AuthorityList = vec![(AuthorityId::from(bob.public().0), 1)];
        let charlie_auths: AuthorityList = vec![(AuthorityId::from(charlie.public().0), 1)];

        let backend = Arc::new(sc_client_api::in_mem::Backend::<Block>::new());
        let Some(authority_set) = AuthoritySet::genesis(alice_auths.clone()) else {
            panic!("valid genesis authority set");
        };
        let authority_set: SharedAuthoritySet<H256, NumberFor<Block>> = authority_set.into();
        let provider = network_provider(
            FINNEY_GENESIS,
            ChainType::Live,
            backend.clone(),
            authority_set,
            None,
        );
        let mut verifier = provider.create_verifier();

        // First proof must be signed under Finney's initial set ID 3 (not 0), advancing to set 4.
        let h1 = make_header(10, Some(bob_auths.clone()));
        let wrong_start = encode_warp_proof(&[sign_legacy_fragment(&h1, 0, &alice)], false);
        assert!(verifier.verify(&wrong_start).is_err());

        let msg1 = encode_warp_proof(&[sign_legacy_fragment(&h1, 3, &alice)], false);
        let Ok(VerificationResult::Partial(first_justifications)) = verifier.verify(&msg1) else {
            panic!("first proof should verify as Partial under set 3");
        };
        assert_eq!(first_justifications.len(), 1);
        assert_eq!(verifier.next_proof_context(), h1.hash());

        // Second proof must verify under set 4 (not reapplying initial set ID 3), advancing to 5.
        let h2 = make_header(20, Some(charlie_auths.clone()));
        let reapplied_initial = encode_warp_proof(&[sign_legacy_fragment(&h2, 3, &bob)], true);
        assert!(verifier.verify(&reapplied_initial).is_err());

        let msg2 = encode_warp_proof(&[sign_legacy_fragment(&h2, 4, &bob)], true);
        let Ok(VerificationResult::Complete(final_header, second_justifications)) =
            verifier.verify(&msg2)
        else {
            panic!("second proof should verify as Complete under set 4");
        };
        assert_eq!(second_justifications.len(), 1);
        assert_eq!(final_header.hash(), h2.hash());

        // When a trusted checkpoint is configured, `required_checkpoint = Some(...)` is enforced
        // by the production verifier alongside Finney's initial set ID.
        let cp_header = make_header(50, Some(charlie_auths));
        let checkpoint = AuthoritySetHardFork {
            set_id: 7,
            block: (cp_header.hash(), cp_header.number),
            authorities: bob_auths,
            last_finalized: None,
        };
        let Some(cp_authority_set) = AuthoritySet::genesis(alice_auths) else {
            panic!("valid genesis authority set");
        };
        let cp_authority_set: SharedAuthoritySet<H256, NumberFor<Block>> = cp_authority_set.into();
        let cp_provider = network_provider(
            FINNEY_GENESIS,
            ChainType::Live,
            backend,
            cp_authority_set,
            Some(checkpoint),
        );
        let mut cp_verifier = cp_provider.create_verifier();
        assert!(cp_verifier.verify(&msg1).is_err());
        let cp_proof = encode_warp_proof(&[sign_legacy_fragment(&cp_header, 7, &bob)], true);
        let Ok(VerificationResult::Complete(cp_final, _)) = cp_verifier.verify(&cp_proof) else {
            panic!("proof authenticating required checkpoint should verify");
        };
        assert_eq!(cp_final.hash(), cp_header.hash());
    }

    #[test]
    fn a_trusted_checkpoint_preserves_generic_initial_set_offset() {
        let config = Config::InitialSetId(3);
        assert_eq!(config.one_time_initial_set_id(false), None);
        assert_eq!(config.one_time_initial_set_id(true), Some(3));
    }

    #[test]
    fn checkpoint_free_finney_hard_forks_preserve_initial_set_id() {
        let hard_forks = config(FINNEY_GENESIS, ChainType::Live).into_hard_forks(None);
        assert!(matches!(
            hard_forks,
            HardForks::ReinitializeSetId { new_set_id: 3 }
        ));
    }

    #[test]
    fn warp_proof_responses_do_not_preimport_intermediate_headers_or_target_parent() {
        use sc_network_sync::{
            mock::MockBlockDownloader,
            service::network::NetworkServiceProvider,
            strategy::{
                SyncingAction,
                warp::{WarpSync, WarpSyncConfig, WarpSyncPhase},
            },
        };

        let alice = sp_core::ed25519::Pair::from_seed(&[1; 32]);
        let bob = sp_core::ed25519::Pair::from_seed(&[2; 32]);
        let charlie = sp_core::ed25519::Pair::from_seed(&[3; 32]);
        let alice_auths: AuthorityList = vec![(AuthorityId::from(alice.public().0), 1)];
        let bob_auths: AuthorityList = vec![(AuthorityId::from(bob.public().0), 1)];
        let charlie_auths: AuthorityList = vec![(AuthorityId::from(charlie.public().0), 1)];
        let Some(authority_set) = AuthoritySet::genesis(alice_auths) else {
            panic!("valid genesis authority set");
        };
        let authority_set: SharedAuthoritySet<H256, NumberFor<Block>> = authority_set.into();
        let backend = Arc::new(sc_client_api::in_mem::Backend::<Block>::new());
        let provider: Arc<dyn WarpSyncProvider<Block>> = Arc::new(network_provider(
            FINNEY_GENESIS,
            ChainType::Live,
            backend,
            authority_set,
            None,
        ));

        let mut downloader = MockBlockDownloader::new();
        downloader
            .expect_download_blocks()
            .returning(|_, _| Ok(Err(sc_network::RequestFailure::Refused)));
        let client = Arc::new(sc_client_api::in_mem::Blockchain::<Block>::new());
        let mut warp = WarpSync::new(
            client,
            WarpSyncConfig::WithProvider(provider),
            Some(sc_network::ProtocolName::Static("/subtensor/sync/warp")),
            Arc::new(downloader),
            Some(1),
        );

        let partial_rotation = make_header(5, Some(bob_auths));
        let parent_rotation = make_header(10, Some(charlie_auths));
        let target_header = Header::new(
            11,
            Default::default(),
            Default::default(),
            parent_rotation.hash(),
            Default::default(),
        );
        let partial =
            encode_warp_proof(&[sign_legacy_fragment(&partial_rotation, 3, &alice)], false);
        let complete = encode_warp_proof(
            &[
                sign_legacy_fragment(&parent_rotation, 4, &bob),
                sign_legacy_fragment(&target_header, 5, &charlie),
            ],
            true,
        );

        let peer_id = sc_network::PeerId::random();
        warp.add_peer(peer_id, target_header.hash(), 11);
        let net_provider = NetworkServiceProvider::new();
        let net_handle = net_provider.handle();
        assert_eq!(warp.actions(&net_handle).count(), 1);

        warp.on_warp_proof_response(&peer_id, partial);
        let after_partial: Vec<_> = warp.actions(&net_handle).collect();
        assert!(
            !after_partial
                .iter()
                .any(|a| matches!(a, SyncingAction::ImportBlocks { .. })),
            "partial warp proof must not pre-import intermediate headers"
        );
        assert!(matches!(
            warp.progress().phase,
            WarpSyncPhase::DownloadingWarpProofs
        ));

        warp.on_warp_proof_response(&peer_id, complete);
        let after_complete: Vec<_> = warp.actions(&net_handle).collect();
        assert!(
            !after_complete
                .iter()
                .any(|a| matches!(a, SyncingAction::ImportBlocks { .. })),
            "complete warp proof must not pre-import detached target parent"
        );
        assert!(matches!(
            warp.progress().phase,
            WarpSyncPhase::DownloadingTargetBlock
        ));
        assert!(
            after_complete
                .iter()
                .any(|a| matches!(a, SyncingAction::StartRequest { .. }))
        );
    }

    #[test]
    fn resumed_download_matches_only_the_checkpoint_configuration_it_was_verified_under() {
        let alice = sp_core::ed25519::Pair::from_seed(&[1; 32]);
        let bob = sp_core::ed25519::Pair::from_seed(&[2; 32]);
        let alice_auths: AuthorityList = vec![(AuthorityId::from(alice.public().0), 1)];
        let bob_auths: AuthorityList = vec![(AuthorityId::from(bob.public().0), 1)];
        let Some(authority_set) = AuthoritySet::genesis(alice_auths) else {
            panic!("valid genesis authority set");
        };
        let authority_set: SharedAuthoritySet<H256, NumberFor<Block>> = authority_set.into();
        let backend = Arc::new(sc_client_api::in_mem::Backend::<Block>::new());
        let rotation = make_header(5, Some(bob_auths));
        let target = make_header(6, None);
        let proof = encode_warp_proof(
            &[
                sign_legacy_fragment(&rotation, 3, &alice),
                sign_legacy_fragment(&target, 4, &bob),
            ],
            true,
        );
        let provider = |checkpoint| {
            network_provider(
                FINNEY_GENESIS,
                ChainType::Live,
                backend.clone(),
                authority_set.clone(),
                checkpoint,
            )
        };

        // Completed without a checkpoint.
        let mut verifier = provider(None).create_verifier();
        assert!(matches!(
            verifier.verify(&proof),
            Ok(VerificationResult::Complete(..))
        ));

        assert!(provider(None).resumed_download_matches_trust_config());
        let checkpoint = AuthoritySetHardFork {
            set_id: 3,
            block: (rotation.hash(), rotation.number),
            authorities: vec![(AuthorityId::from(alice.public().0), 1)],
            last_finalized: None,
        };
        assert!(!provider(Some(checkpoint)).resumed_download_matches_trust_config());
    }
}
