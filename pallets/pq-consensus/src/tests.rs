#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use super::*;
use crate as pallet_pq_consensus;
use core::cell::RefCell;
use frame_support::{assert_noop, assert_ok, derive_impl, parameter_types};
use sp_core::{H256, Pair as _, ed25519, sr25519};
use sp_runtime::{
    BuildStorage, Digest, DigestItem,
    traits::{BlakeTwo256, IdentityLookup},
};
use subtensor_pq_consensus::{
    ConsensusKeyProfile, ConsensusRole, PQ_AURA_ENGINE_ID, PqGrandpaEquivocationProof,
    PqGrandpaVote, PqGrandpaVoteKind,
    signing::{
        build_aura_pre_digest, derive_descriptor, sign_classical_ed25519_grandpa_vote,
        sign_grandpa_vote, sign_pop,
    },
};

const CLASSICAL_AURA_ENGINE_ID: ConsensusEngineId = *b"aura";

type Block = frame_system::mocking::MockBlock<Test>;

frame_support::construct_runtime!(
    pub enum Test {
        System: frame_system,
        PqConsensus: pallet_pq_consensus,
    }
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
    type Block = Block;
    type Hashing = BlakeTwo256;
    type AccountId = u64;
    type Lookup = IdentityLookup<Self::AccountId>;
}

parameter_types! {
    pub const MaxAuthorities: u32 = 32;
}

thread_local! {
    static MOCK_AURA_AUTHORITIES: RefCell<Vec<AuthorityIdHash>> = const { RefCell::new(Vec::new()) };
    static MOCK_AURA_SLOT: RefCell<u64> = const { RefCell::new(0) };
    static MOCK_GRANDPA_AUTHORITIES: RefCell<Vec<(AuthorityIdHash, AuthorityWeight)>> = const { RefCell::new(Vec::new()) };
    static MOCK_GRANDPA_PENDING: RefCell<Option<Vec<(AuthorityIdHash, AuthorityWeight)>>> = const { RefCell::new(None) };
    static MOCK_GRANDPA_SET_ID: RefCell<SetId> = const { RefCell::new(0) };
}

fn reset_mock_bridges() {
    MOCK_AURA_AUTHORITIES.with(|v| v.borrow_mut().clear());
    MOCK_AURA_SLOT.with(|s| *s.borrow_mut() = 0);
    MOCK_GRANDPA_AUTHORITIES.with(|v| v.borrow_mut().clear());
    MOCK_GRANDPA_PENDING.with(|p| *p.borrow_mut() = None);
    MOCK_GRANDPA_SET_ID.with(|s| *s.borrow_mut() = 0);
}

fn enact_mock_grandpa_and_finalize(block_num: u64) {
    // Mirror pallet-grandpa (index 3) finalizing BEFORE pallet-pq-consensus (index 34).
    let maybe_next = MOCK_GRANDPA_PENDING.with(|p| p.borrow_mut().take());
    if let Some(next) = maybe_next {
        MOCK_GRANDPA_AUTHORITIES.with(|v| *v.borrow_mut() = next);
    }
    PqConsensus::on_finalize(block_num);
}

pub struct MockAuraBridge;
impl AuraBridge for MockAuraBridge {
    fn authorities() -> Vec<AuthorityIdHash> {
        MOCK_AURA_AUTHORITIES.with(|v| v.borrow().clone())
    }
    fn current_slot() -> u64 {
        MOCK_AURA_SLOT.with(|s| *s.borrow())
    }
    fn set_current_slot(slot: u64) {
        MOCK_AURA_SLOT.with(|s| *s.borrow_mut() = slot);
    }
    fn classical_slot_from_digests() -> Option<u64> {
        frame_system::Pallet::<Test>::digest()
            .logs()
            .iter()
            .find_map(|item| match item {
                DigestItem::PreRuntime(id, data) if *id == CLASSICAL_AURA_ENGINE_ID => {
                    u64::decode(&mut &data[..]).ok()
                }
                _ => None,
            })
    }
    fn change_authorities(authorities: Vec<AuthorityIdHash>) -> DispatchResult {
        MOCK_AURA_AUTHORITIES.with(|v| *v.borrow_mut() = authorities);
        Ok(())
    }
}

pub struct MockGrandpaBridge;
impl GrandpaBridge<u64> for MockGrandpaBridge {
    fn authorities() -> Vec<(AuthorityIdHash, AuthorityWeight)> {
        MOCK_GRANDPA_AUTHORITIES.with(|v| v.borrow().clone())
    }
    fn current_set_id() -> SetId {
        MOCK_GRANDPA_SET_ID.with(|s| *s.borrow())
    }
    fn has_pending_change() -> bool {
        MOCK_GRANDPA_PENDING.with(|p| p.borrow().is_some())
    }
    fn schedule_immediate_change(
        next_authorities: Vec<(AuthorityIdHash, AuthorityWeight)>,
    ) -> Result<SetId, DispatchError> {
        ensure!(
            !Self::has_pending_change(),
            Error::<Test>::GrandpaChangePending
        );
        let next_set = MOCK_GRANDPA_SET_ID.with(|s| {
            let mut guard = s.borrow_mut();
            *guard = guard.saturating_add(1);
            *guard
        });
        MOCK_GRANDPA_PENDING.with(|p| *p.borrow_mut() = Some(next_authorities));
        Ok(next_set)
    }
    #[cfg(feature = "runtime-benchmarks")]
    fn set_authorities_for_benchmark(authorities: Vec<(AuthorityIdHash, AuthorityWeight)>) {
        MOCK_GRANDPA_AUTHORITIES.with(|v| *v.borrow_mut() = authorities);
    }
}

impl pallet_pq_consensus::Config for Test {
    type RuntimeEvent = RuntimeEvent;
    type MaxAuthorities = MaxAuthorities;
    type AuraBridge = MockAuraBridge;
    type GrandpaBridge = MockGrandpaBridge;
    type WeightInfo = ();
}

fn new_test_ext() -> sp_io::TestExternalities {
    reset_mock_bridges();
    let t = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();
    let mut ext = sp_io::TestExternalities::new(t);
    ext.execute_with(|| System::set_block_number(1));
    ext
}

#[test]
fn mixed_aura_alternates_classical_fixed_pq_and_zero_reg_rotating_with_shared_slot_timeline() {
    new_test_ext().execute_with(|| {
        // Validator 0: classical Sr25519 (unregistered, on-curve)
        let sr_id = sr25519::Pair::from_seed(&[1u8; 32]).public().0;
        assert!(!rejects_legacy_public_keys(&sr_id));

        // Validator 1: stateless FixedMlDsa65 (ZERO registration needed!)
        let fixed_seed = [2u8; 32];
        let fixed_id = derive_descriptor(
            &fixed_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap()
        .authority_id();
        assert!(rejects_legacy_public_keys(&fixed_id));

        // Validator 2: RotatingFalcon1024 (ZERO prior registration needed — auto-registers on block 0!)
        let rot_seed = [3u8; 32];
        let rot_id = derive_descriptor(
            &rot_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingFalcon1024,
        )
        .unwrap()
        .authority_id();
        assert!(rejects_legacy_public_keys(&rot_id));
        assert!(AuraRecords::<Test>::get(rot_id).is_none());

        // Install mixed authority set directly into Aura::Authorities in ONE call!
        MockAuraBridge::change_authorities(vec![sr_id, fixed_id, rot_id]).unwrap();

        let entries = PqConsensus::aura_authority_entries();
        assert!(matches!(
            entries[0],
            AuraAuthorityEntry::ClassicalSr25519 { authority_id } if authority_id == sr_id
        ));
        assert!(matches!(
            entries[1],
            AuraAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == fixed_id
        ));
        assert!(matches!(
            entries[2],
            AuraAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == rot_id
        ));

        // Slot 3 (3 % 3 == 0): classical Sr25519 block.
        let d_classical = Digest {
            logs: vec![DigestItem::PreRuntime(
                CLASSICAL_AURA_ENGINE_ID,
                3u64.encode(),
            )],
        };
        System::initialize(&2, &H256::zero(), &d_classical);
        MockAuraBridge::set_current_slot(3);
        PqConsensus::on_initialize(2);

        // Slot 4 (4 % 3 == 1): stateless FixedMlDsa65 block (updates shared CurrentSlot -> 4).
        let pre_fixed =
            build_aura_pre_digest(&fixed_seed, ConsensusKeyProfile::FixedMlDsa65, 0, 4, false)
                .unwrap();
        let d_fixed = Digest {
            logs: vec![DigestItem::PreRuntime(
                PQ_AURA_ENGINE_ID,
                pre_fixed.encode(),
            )],
        };
        System::initialize(&3, &H256::zero(), &d_fixed);
        PqConsensus::on_initialize(3);
        assert_eq!(MockAuraBridge::current_slot(), 4);
        assert!(AuraRecords::<Test>::get(fixed_id).is_none());

        // Slot 5 (5 % 3 == 2): RotatingFalcon1024 gen-0 block auto-registers & advances gen 0 -> 1!
        let pre_rot0 = build_aura_pre_digest(
            &rot_seed,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            5,
            true,
        )
        .unwrap();
        assert!(pre_rot0.initial_commitment.is_some());
        let d_rot0 = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre_rot0.encode())],
        };
        System::initialize(&4, &H256::zero(), &d_rot0);
        PqConsensus::on_initialize(4);
        assert_eq!(MockAuraBridge::current_slot(), 5);
        assert_eq!(AuraRecords::<Test>::get(rot_id).unwrap().generation, 1);

        // Slot 6 (6 % 3 == 0): classical Sr25519 again after PQ blocks.
        let d_classical2 = Digest {
            logs: vec![DigestItem::PreRuntime(
                CLASSICAL_AURA_ENGINE_ID,
                6u64.encode(),
            )],
        };
        System::initialize(&5, &H256::zero(), &d_classical2);
        MockAuraBridge::set_current_slot(6);
        PqConsensus::on_initialize(5);

        // Slot 8 (8 % 3 == 2): RotatingFalcon1024 gen-1 block uses Registered record -> gen 2!
        let pre_rot1 = build_aura_pre_digest(
            &rot_seed,
            ConsensusKeyProfile::RotatingFalcon1024,
            1,
            8,
            false,
        )
        .unwrap();
        assert!(pre_rot1.initial_commitment.is_none());
        let d_rot1 = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre_rot1.encode())],
        };
        System::initialize(&6, &H256::zero(), &d_rot1);
        PqConsensus::on_initialize(6);
        assert_eq!(MockAuraBridge::current_slot(), 8);
        assert_eq!(AuraRecords::<Test>::get(rot_id).unwrap().generation, 2);
    });
}

#[test]
#[should_panic(expected = "Classical AURA pre-digest forbidden for PQ/rotating authority")]
fn classical_aura_pre_digest_panics_on_stateless_fixed_pq_slot() {
    new_test_ext().execute_with(|| {
        let fixed_id = derive_descriptor(
            &[9u8; 32],
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap()
        .authority_id();
        MockAuraBridge::change_authorities(vec![fixed_id]).unwrap();
        let digest = Digest {
            logs: vec![DigestItem::PreRuntime(
                CLASSICAL_AURA_ENGINE_ID,
                1u64.encode(),
            )],
        };
        System::initialize(&2, &H256::zero(), &digest);
        PqConsensus::on_initialize(2);
    });
}

#[test]
#[should_panic(expected = "must satisfy rejects_legacy_public_keys")]
fn pq_aura_pre_digest_panics_on_classical_sr25519_slot() {
    new_test_ext().execute_with(|| {
        let sr_id = sr25519::Pair::from_seed(&[10u8; 32]).public().0;
        MockAuraBridge::change_authorities(vec![sr_id]).unwrap();
        let fake_pre = PqAuraPreDigest {
            slot: 1,
            authority_id: sr_id,
            profile: ConsensusKeyProfile::FixedMlDsa65,
            generation: 0,
            initial_commitment: None,
            next_commitment: None,
        };
        let digest = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, fake_pre.encode())],
        };
        System::initialize(&2, &H256::zero(), &digest);
        PqConsensus::on_initialize(2);
    });
}

#[test]
#[should_panic(expected = "initial_commitment does not match authority_id")]
fn rotating_aura_auto_registration_rejects_mismatched_profile_or_commitment() {
    new_test_ext().execute_with(|| {
        let fixed_id = derive_descriptor(
            &[20u8; 32],
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap()
        .authority_id();
        MockAuraBridge::change_authorities(vec![fixed_id]).unwrap();
        // Attempt to claim a FixedMlDsa65 ID is RotatingMlDsa65: must panic!
        let fake_pre = PqAuraPreDigest {
            slot: 1,
            authority_id: fixed_id,
            profile: ConsensusKeyProfile::RotatingMlDsa65,
            generation: 0,
            initial_commitment: Some([0x11u8; 64]),
            next_commitment: Some([0x22u8; 64]),
        };
        let digest = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, fake_pre.encode())],
        };
        System::initialize(&2, &H256::zero(), &digest);
        PqConsensus::on_initialize(2);
    });
}

#[test]
fn mixed_grandpa_transition_zero_reg_rotating_advance_and_equivocations_work() {
    new_test_ext().execute_with(|| {
        // Start purely classical: 3 Ed25519 authorities -> UnifiedGrandpaActive stays false.
        let ed1 = ed25519::Pair::from_seed(&[31u8; 32]);
        let ed2 = ed25519::Pair::from_seed(&[32u8; 32]);
        let ed3 = ed25519::Pair::from_seed(&[33u8; 32]);
        let set0 = vec![
            (ed1.public().0, 1),
            (ed2.public().0, 1),
            (ed3.public().0, 1),
        ];
        assert_ok!(PqConsensus::validate_grandpa_change(&set0));
        let s1 = MockGrandpaBridge::schedule_immediate_change(set0).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s1, None);
        enact_mock_grandpa_and_finalize(1);
        assert!(!PqConsensus::is_unified_grandpa_active());

        // Swap validator 1 to stateless FixedMlDsa65 (ZERO registration needed!), keeping ed2 & ed3!
        let fixed_seed = [34u8; 32];
        let fixed_id = derive_descriptor(
            &fixed_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap()
        .authority_id();
        let set_mixed1 = vec![(fixed_id, 1), (ed2.public().0, 1), (ed3.public().0, 1)];
        assert_ok!(PqConsensus::validate_grandpa_change(&set_mixed1));
        let s2 = MockGrandpaBridge::schedule_immediate_change(set_mixed1).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s2, None);
        enact_mock_grandpa_and_finalize(2);
        assert!(PqConsensus::is_unified_grandpa_active());
        assert_ne!(PqConsensus::grandpa_pk_merkle_root(), [0u8; 32]);

        // Swap validator 2 directly to RotatingMlDsa65 with ZERO prior registration!
        let rot_seed = [35u8; 32];
        let rot_id = derive_descriptor(
            &rot_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .unwrap()
        .authority_id();
        assert!(GrandpaRecords::<Test>::get(rot_id).is_none());
        let set_mixed2 = vec![(fixed_id, 1), (rot_id, 1), (ed3.public().0, 1)];
        assert_ok!(PqConsensus::validate_grandpa_change(&set_mixed2));
        let s3 = MockGrandpaBridge::schedule_immediate_change(set_mixed2).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s3, None);
        enact_mock_grandpa_and_finalize(3);

        // Bind controller to rotating GRANDPA validator and advance generation 0 -> 1 via bootstrap_gen0_pop!
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            rot_id,
            2
        ));
        let pop_gen0 = sign_pop(
            &rot_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x43u8; 32],
        )
        .unwrap();
        let pop_gen1 = sign_pop(
            &rot_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            &[0x44u8; 32],
        )
        .unwrap();
        // Wrong caller must be rejected once controller is bound.
        assert_noop!(
            PqConsensus::advance_grandpa_key_generation(
                RuntimeOrigin::signed(3),
                rot_id,
                pop_gen1.clone(),
                Some(pop_gen0.clone()),
            ),
            Error::<Test>::NotController
        );
        // Missing bootstrap_gen0_pop on unregistered gen-0 authority must be rejected.
        assert_noop!(
            PqConsensus::advance_grandpa_key_generation(
                RuntimeOrigin::signed(2),
                rot_id,
                pop_gen1.clone(),
                None,
            ),
            Error::<Test>::InvalidProofOfPossession
        );
        assert_ok!(PqConsensus::advance_grandpa_key_generation(
            RuntimeOrigin::signed(2),
            rot_id,
            pop_gen1,
            Some(pop_gen0),
        ));
        // Record creation is deferred until on_finalize.
        assert!(GrandpaRecords::<Test>::get(rot_id).is_none());
        enact_mock_grandpa_and_finalize(4);
        assert_eq!(GrandpaRecords::<Test>::get(rot_id).unwrap().generation, 1);

        // Advance generation 1 -> 2 with `bootstrap_gen0_pop: None`!
        let pop_gen2 = sign_pop(
            &rot_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            2,
            &[0x45u8; 32],
        )
        .unwrap();
        assert_ok!(PqConsensus::advance_grandpa_key_generation(
            RuntimeOrigin::signed(2),
            rot_id,
            pop_gen2,
            None,
        ));
        enact_mock_grandpa_and_finalize(5);
        assert_eq!(GrandpaRecords::<Test>::get(rot_id).unwrap().generation, 2);

        // Report equivocation for classical Ed25519 validator ed3 in set s3 (historical!).
        let vote_a = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: H256::repeat_byte(0xAA),
            target_number: 10u64,
        };
        let vote_b = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: H256::repeat_byte(0xBB),
            target_number: 10u64,
        };
        let ed_sa = sign_classical_ed25519_grandpa_vote(&ed3, vote_a, 1, s3).unwrap();
        let ed_sb = sign_classical_ed25519_grandpa_vote(&ed3, vote_b, 1, s3).unwrap();
        let ed_proof = PqGrandpaEquivocationProof {
            set_id: s3,
            round: 1,
            authority_id: ed3.public().0,
            profile: ConsensusKeyProfile::ClassicalEd25519,
            generation: 0,
            revealed_public_key: None,
            first_vote: vote_a,
            first_signature: ed_sa.signature,
            second_vote: vote_b,
            second_signature: ed_sb.signature,
        };
        assert_ok!(PqConsensus::report_pq_grandpa_equivocation(
            RuntimeOrigin::none(),
            ed_proof.clone()
        ));
        assert_noop!(
            PqConsensus::report_pq_grandpa_equivocation(RuntimeOrigin::none(), ed_proof),
            Error::<Test>::DuplicateEquivocationReport
        );
        enact_mock_grandpa_and_finalize(6);
        assert!(
            !MockGrandpaBridge::authorities()
                .iter()
                .any(|(id, _)| *id == ed3.public().0)
        );

        // Report equivocation for unregistered gen-0 RotatingMlDsa65 in historical set s3!
        let r_sa = sign_grandpa_vote(
            &rot_seed,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            vote_a,
            2,
            s3,
            true,
            &[0x11u8; 32],
        )
        .unwrap();
        let r_sb = sign_grandpa_vote(
            &rot_seed,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            vote_b,
            2,
            s3,
            true,
            &[0x22u8; 32],
        )
        .unwrap();
        let r_proof = PqGrandpaEquivocationProof {
            set_id: s3,
            round: 2,
            authority_id: rot_id,
            profile: ConsensusKeyProfile::RotatingMlDsa65,
            generation: 0,
            revealed_public_key: r_sa.revealed_public_key,
            first_vote: vote_a,
            first_signature: r_sa.signature,
            second_vote: vote_b,
            second_signature: r_sb.signature,
        };
        assert_ok!(PqConsensus::report_pq_grandpa_equivocation(
            RuntimeOrigin::none(),
            r_proof
        ));
        enact_mock_grandpa_and_finalize(7);
        assert_eq!(MockGrandpaBridge::authorities(), vec![(fixed_id, 1)]);
    });
}
