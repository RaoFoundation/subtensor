use node_subtensor_runtime::{GrandpaId, opaque::Block};
use sc_chain_spec::ChainType;
use sc_consensus_grandpa::{AuthoritySetHardFork, warp_proof::HardForks};
use sc_network_sync::strategy::warp::{
    EncodedProof, EncodedVerificationResult, VerificationResult, WarpSyncProvider,
};
use sp_consensus_grandpa::{AuthorityList, SetId};
use sp_core::{H256, ed25519};

const FINNEY_GENESIS: H256 = H256(hex_literal::hex!(
    "2f0555cc76fc2840a25a6ea3b9637146806f1f44b090c175ffde2a7e5ab36c03"
));
const TESTNET_GENESIS: H256 = H256(hex_literal::hex!(
    "8f9cf856bf558a14440e75569c9e58594757048d7b3a84b5d25f6bd978263105"
));

pub(super) enum Config {
    TestnetCheckpoints(Vec<AuthoritySetHardFork<Block, GrandpaId>>),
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
        trusted_checkpoint: Option<AuthoritySetHardFork<Block, GrandpaId>>,
    ) -> HardForks<Block, GrandpaId> {
        match self {
            Self::TestnetCheckpoints(mut checkpoints) => {
                checkpoints.extend(trusted_checkpoint);
                HardForks::new_hard_forked_authorities(checkpoints)
            }
            // Keep the provider in reinitialized-set mode so a completed proof does not replace
            // its shared authority set. The outer provider supplies the actual one-time offset.
            Self::OneTimeInitialSetId(_) => trusted_checkpoint.map_or_else(
                || HardForks::new_initial_set_id(0),
                |checkpoint| HardForks::new_hard_forked_authorities(vec![checkpoint]),
            ),
            Self::InitialSetId(set_id) => trusted_checkpoint.map_or_else(
                || HardForks::new_initial_set_id(set_id),
                |checkpoint| HardForks::new_hard_forked_authorities(vec![checkpoint]),
            ),
        }
    }
}

pub(super) struct InitialSetIdProvider<P> {
    inner: P,
    initial_set_id: SetId,
}

impl<P> InitialSetIdProvider<P> {
    pub(super) fn new(inner: P, initial_set_id: SetId) -> Self {
        Self {
            inner,
            initial_set_id,
        }
    }
}

impl<P> WarpSyncProvider<Block> for InitialSetIdProvider<P>
where
    P: WarpSyncProvider<Block>,
{
    fn generate(
        &self,
        start: H256,
    ) -> Result<EncodedProof, Box<dyn std::error::Error + Send + Sync>> {
        self.inner.generate(start)
    }

    fn verify(
        &self,
        proof: &EncodedProof,
        set_id: SetId,
        authorities: AuthorityList,
    ) -> Result<VerificationResult<Block>, Box<dyn std::error::Error + Send + Sync>> {
        // Warp sync starts from set 0. Apply Finney's historical correction there, then trust the
        // set ID returned by each proof. The SDK's `new_initial_set_id` applies its correction to
        // every fragment, which over-counts as soon as a proof spans new rotations.
        let set_id = if set_id == 0 {
            self.initial_set_id
        } else {
            set_id
        };
        self.inner.verify(proof, set_id, authorities)
    }

    fn current_authorities(&self) -> AuthorityList {
        self.inner.current_authorities()
    }

    fn verify_encoded(
        &self,
        proof: &EncodedProof,
        set_id: SetId,
        authorities: Vec<u8>,
    ) -> Result<EncodedVerificationResult<Block>, Box<dyn std::error::Error + Send + Sync>> {
        let set_id = if set_id == 0 {
            self.initial_set_id
        } else {
            set_id
        };
        self.inner.verify_encoded(proof, set_id, authorities)
    }

    fn current_authorities_encoded(&self) -> Vec<u8> {
        self.inner.current_authorities_encoded()
    }
}

fn testnet_checkpoint_authorities() -> AuthorityList<GrandpaId> {
    [
        hex_literal::hex!("dc832c3b7bdfc721e90e5ee9e532c06b62a0def3c79dab5324460d938db6600a"),
        hex_literal::hex!("c8a00ef71912b3868b101cb70ebd029999d1c9b6a1390122a98f60d72b9a0fc4"),
        hex_literal::hex!("ee70f7b52998c2b4f3d42e509e8360cda92b0cd4ca100cd4d32be5a1ac297909"),
        hex_literal::hex!("b57a038c9139a060358f3b654df74a1cb6d15bcdb8438bcebd64ce67ec4301eb"),
        hex_literal::hex!("755f75dfc66aaa3b1e761a8845249509b8bd2fdf0d94cb74e1e12e1e0f4d3519"),
        hex_literal::hex!("d97a64267f177505b0565a18677c9f5d4284d7f2eb96d515556e7e52217f82e9"),
    ]
    .into_iter()
    .map(|bytes| (GrandpaId::from_ed25519(ed25519::Public::from_raw(bytes)), 1))
    .collect()
}

fn testnet_checkpoints() -> Vec<AuthoritySetHardFork<Block, GrandpaId>> {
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
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Default)]
    struct RecordingProvider {
        set_id: AtomicU64,
    }

    impl WarpSyncProvider<Block> for RecordingProvider {
        fn generate(
            &self,
            _start: H256,
        ) -> Result<EncodedProof, Box<dyn std::error::Error + Send + Sync>> {
            Ok(EncodedProof(Vec::new()))
        }

        fn verify(
            &self,
            _proof: &EncodedProof,
            set_id: SetId,
            authorities: AuthorityList,
        ) -> Result<VerificationResult<Block>, Box<dyn std::error::Error + Send + Sync>> {
            self.set_id.store(set_id, Ordering::Relaxed);
            Ok(VerificationResult::Partial(
                set_id.saturating_add(1),
                authorities,
                H256::zero(),
            ))
        }

        fn current_authorities(&self) -> AuthorityList {
            Vec::new()
        }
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
        let Ok(justification) =
            GrandpaJustification::<Block, GrandpaId>::decode_maybe_legacy(&encoded)
        else {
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
        let provider = InitialSetIdProvider::new(RecordingProvider::default(), 3);
        let proof = EncodedProof(Vec::new());

        let Ok(first) = provider.verify(&proof, 0, Vec::new()) else {
            panic!("first proof should verify");
        };
        assert!(matches!(first, VerificationResult::Partial(4, _, _)));
        assert_eq!(provider.inner.set_id.load(Ordering::Relaxed), 3);

        let Ok(second) = provider.verify(&proof, 4, Vec::new()) else {
            panic!("second proof should verify");
        };
        assert!(matches!(second, VerificationResult::Partial(5, _, _)));
        assert_eq!(provider.inner.set_id.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn a_trusted_checkpoint_preserves_generic_initial_set_offset() {
        let config = Config::InitialSetId(3);
        assert_eq!(config.one_time_initial_set_id(false), None);
        assert_eq!(config.one_time_initial_set_id(true), Some(3));
    }

    #[test]
    fn encoded_warp_sync_provider_applies_initial_set_id_once() {
        use sp_runtime::codec::Encode as _;

        let provider = InitialSetIdProvider::new(RecordingProvider::default(), 3);
        let proof = EncodedProof(Vec::new());
        let empty_authorities = AuthorityList::<sp_consensus_grandpa::AuthorityId>::new().encode();

        let Ok(first) = provider.verify_encoded(&proof, 0, empty_authorities.clone()) else {
            panic!("first encoded proof should verify");
        };
        assert!(matches!(first, EncodedVerificationResult::Partial(4, _, _)));
        assert_eq!(provider.inner.set_id.load(Ordering::Relaxed), 3);

        let Ok(second) = provider.verify_encoded(&proof, 4, empty_authorities) else {
            panic!("second encoded proof should verify");
        };
        assert!(matches!(
            second,
            EncodedVerificationResult::Partial(5, _, _)
        ));
        assert_eq!(provider.inner.set_id.load(Ordering::Relaxed), 4);
    }
}
