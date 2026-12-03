#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use crate as pallet_pq_consensus;
use crate::*;
use frame_support::{
    assert_noop, assert_ok, derive_impl,
    traits::{ConstU32, ConstU64, Hooks},
};
use sp_core::H256;
use sp_runtime::{
    BuildStorage, Digest, DigestItem,
    traits::{BlakeTwo256, IdentityLookup},
};
use subtensor_pq_consensus::{
    ConsensusKeyProfile, ConsensusRole, PQ_AURA_ENGINE_ID, PqGrandpaVote, PqGrandpaVoteKind,
    signing, verify_aura_seal,
};

type Block = frame_system::mocking::MockBlock<Test>;

frame_support::construct_runtime!(
    pub enum Test {
        System: frame_system,
        PqConsensus: pallet_pq_consensus,
    }
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
    type BaseCallFilter = frame_support::traits::Everything;
    type Block = Block;
    type AccountId = u64;
    type Lookup = IdentityLookup<Self::AccountId>;
    type Hashing = BlakeTwo256;
    type Hash = H256;
}

impl pallet_pq_consensus::Config for Test {
    type RuntimeEvent = RuntimeEvent;
    type MaxAuraAuthorities = ConstU32<100>;
    type MaxGrandpaAuthorities = ConstU32<100>;
    type SlotDurationMs = ConstU64<12_000>;
    type WeightInfo = ();
}

fn new_test_ext() -> sp_io::TestExternalities {
    let t = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();
    let mut ext = sp_io::TestExternalities::new(t);
    ext.execute_with(|| System::set_block_number(1));
    ext
}

#[test]
fn mixed_quantum_and_rotating_aura_authorities_advance_cleanly_on_initialize() {
    new_test_ext().execute_with(|| {
        let alice = signing::dev_master_seed("//Alice");
        let bob = signing::dev_master_seed("//Bob");
        let charlie = signing::dev_master_seed("//Charlie");

        // Slot 0: Fixed ML-DSA-65 | Slot 1: Quantum Rotating ML-DSA-65 | Slot 2: Rotating Sr25519
        let a_in = signing::derive_aura_authority_input(&alice, ConsensusKeyProfile::FixedMlDsa65)
            .unwrap();
        let b_in = signing::derive_aura_authority_input(&bob, ConsensusKeyProfile::RotatingMlDsa65)
            .unwrap();
        let c_in =
            signing::derive_aura_authority_input(&charlie, ConsensusKeyProfile::RotatingSr25519)
                .unwrap();

        let b_id = b_in.descriptor.authority_id();
        let c_id = c_in.descriptor.authority_id();

        let bounded: BoundedVec<_, ConstU32<100>> = vec![a_in.clone(), b_in.clone(), c_in.clone()]
            .try_into()
            .unwrap();
        assert_ok!(PqConsensus::set_pq_aura_authorities(
            RuntimeOrigin::root(),
            bounded,
            true
        ));
        assert!(PqAuraActive::<Test>::get());
        assert_eq!(AuraRecords::<Test>::get(b_id).unwrap().generation, 0);
        // Rotating Aura must NOT disclose generation-0 public key on-chain.
        assert!(
            AuraRecords::<Test>::get(b_id)
                .unwrap()
                .active_public_key
                .is_none()
        );

        // Author block at slot 1 (Bob: RotatingMlDsa65).
        let parent_bob = AuraRecords::<Test>::get(b_id).unwrap();
        let pre_bob =
            signing::build_aura_pre_digest(&bob, ConsensusKeyProfile::RotatingMlDsa65, 0, 1)
                .unwrap();
        let digest = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre_bob.encode())],
        };
        System::initialize(&2, &H256::repeat_byte(1), &digest);
        PqConsensus::on_initialize(2);

        // Runtime advanced Bob's generation 0 -> 1 and rotated current_commitment!
        let updated_bob = AuraRecords::<Test>::get(b_id).unwrap();
        assert_eq!(updated_bob.generation, 1);
        assert_eq!(
            updated_bob.current_commitment,
            pre_bob.next_commitment.unwrap()
        );
        assert_eq!(PqConsensus::current_aura_author(), Some(b_id));
        // Future author at slot + 2 (= slot 3 -> index 0 = Alice) works for pallet-shield!
        assert_eq!(
            PqConsensus::future_aura_author(2),
            Some(a_in.descriptor.authority_id())
        );

        // Seal signed with generation 0 verifies against parent state, and fails against updated state!
        let pre_hash = [0x99u8; 32];
        let seal_bob = signing::sign_aura_seal(
            &bob,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &pre_hash,
            1,
            &[0x12; 32],
        )
        .unwrap();
        assert!(verify_aura_seal(&parent_bob, &pre_hash, 1, &seal_bob));
        assert!(!verify_aura_seal(&updated_bob, &pre_hash, 1, &seal_bob));

        // Author block at slot 2 (Charlie: RotatingSr25519).
        let pre_charlie =
            signing::build_aura_pre_digest(&charlie, ConsensusKeyProfile::RotatingSr25519, 0, 2)
                .unwrap();
        let digest2 = Digest {
            logs: vec![DigestItem::PreRuntime(
                PQ_AURA_ENGINE_ID,
                pre_charlie.encode(),
            )],
        };
        System::initialize(&3, &H256::repeat_byte(2), &digest2);
        PqConsensus::on_initialize(3);
        assert_eq!(AuraRecords::<Test>::get(c_id).unwrap().generation, 1);
    });
}

#[test]
fn rotating_grandpa_advances_generation_and_controller_rotates_profiles() {
    new_test_ext().execute_with(|| {
        let alice = signing::dev_master_seed("//Alice");
        let bob = signing::dev_master_seed("//Bob");

        let g_alice = signing::derive_grandpa_authority_input(
            &alice,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
        )
        .unwrap();
        let g_bob =
            signing::derive_grandpa_authority_input(&bob, ConsensusKeyProfile::FixedFalcon1024, 1)
                .unwrap();
        let alice_id = g_alice.descriptor.authority_id();
        let bob_id = g_bob.descriptor.authority_id();

        let bounded: BoundedVec<_, ConstU32<100>> = vec![g_alice, g_bob].try_into().unwrap();
        assert_ok!(PqConsensus::schedule_pq_grandpa_change(
            RuntimeOrigin::root(),
            bounded,
            0,
            true
        ));
        PqConsensus::on_finalize(1);

        assert!(PqGrandpaActive::<Test>::get());
        assert_eq!(GrandpaSetId::<Test>::get(), 1);
        assert_eq!(GrandpaRecords::<Test>::get(alice_id).unwrap().generation, 0);

        // Bind controller account 42 to Alice and 43 to Bob.
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            alice_id,
            42
        ));
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            bob_id,
            43
        ));

        // Non-controller cannot advance Alice's generation.
        let pop1 = signing::sign_pop(
            &alice,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            &[0x21; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::advance_grandpa_key_generation(
                RuntimeOrigin::signed(99),
                alice_id,
                pop1.clone()
            ),
            Error::<Test>::NotController
        );

        // Controller 42 advances Alice from generation 0 -> 1 with valid PoP!
        System::set_block_number(2);
        assert_ok!(PqConsensus::advance_grandpa_key_generation(
            RuntimeOrigin::signed(42),
            alice_id,
            pop1
        ));
        PqConsensus::on_finalize(2);

        assert_eq!(GrandpaSetId::<Test>::get(), 2);
        assert_eq!(GrandpaRecords::<Test>::get(alice_id).unwrap().generation, 1);

        // Fixed profile Bob cannot call advance_grandpa_key_generation.
        let bob_pop = signing::sign_pop(
            &bob,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedFalcon1024,
            0,
            &[0x22; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::advance_grandpa_key_generation(RuntimeOrigin::signed(43), bob_id, bob_pop),
            Error::<Test>::NotRotatingProfile
        );

        // Controller 43 upgrades Bob from FixedFalcon1024 -> RotatingMlDsa65!
        System::set_block_number(3);
        let bob_new_seed = signing::dev_master_seed("//BobRotated");
        let new_desc = signing::derive_descriptor(
            &bob_new_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .unwrap();
        let new_id = new_desc.authority_id();
        let new_pop = signing::sign_pop(
            &bob_new_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x23; 32],
        )
        .unwrap();
        assert_ok!(PqConsensus::rotate_controller_consensus_key(
            RuntimeOrigin::signed(43),
            ConsensusRole::Grandpa,
            bob_id,
            new_desc,
            new_pop
        ));
        PqConsensus::on_finalize(3);

        assert_eq!(GrandpaSetId::<Test>::get(), 3);
        assert!(GrandpaRecords::<Test>::get(bob_id).is_none());
        assert_eq!(
            GrandpaRecords::<Test>::get(new_id)
                .unwrap()
                .descriptor
                .profile,
            ConsensusKeyProfile::RotatingMlDsa65
        );
        assert_eq!(ValidatorControllers::<Test>::get(new_id), Some(43));
    });
}

#[test]
fn unsigned_pq_grandpa_equivocation_verifies_and_rejects_duplicates() {
    new_test_ext().execute_with(|| {
        let alice = signing::dev_master_seed("//Alice");
        let g_alice =
            signing::derive_grandpa_authority_input(&alice, ConsensusKeyProfile::FixedMlDsa65, 1)
                .unwrap();
        let alice_id = g_alice.descriptor.authority_id();
        let bounded: BoundedVec<_, ConstU32<100>> = vec![g_alice].try_into().unwrap();
        assert_ok!(PqConsensus::schedule_pq_grandpa_change(
            RuntimeOrigin::root(),
            bounded,
            0,
            true
        ));
        PqConsensus::on_finalize(1);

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
        let sig_a = signing::sign_grandpa_vote(
            &alice,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            vote_a,
            4,
            1,
            &[0x31; 32],
        )
        .unwrap();
        let sig_b = signing::sign_grandpa_vote(
            &alice,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            vote_b,
            4,
            1,
            &[0x32; 32],
        )
        .unwrap();

        let proof = PqGrandpaEquivocationProof {
            set_id: 1,
            round: 4,
            authority_id: alice_id,
            profile: ConsensusKeyProfile::FixedMlDsa65,
            generation: 0,
            first_vote: vote_a,
            first_signature: sig_a.signature,
            second_vote: vote_b,
            second_signature: sig_b.signature,
        };

        assert_ok!(PqConsensus::report_pq_grandpa_equivocation(
            RuntimeOrigin::none(),
            proof.clone()
        ));
        assert_noop!(
            PqConsensus::report_pq_grandpa_equivocation(RuntimeOrigin::none(), proof),
            Error::<Test>::DuplicateEquivocationReport
        );
    });
}
