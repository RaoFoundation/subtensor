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
use std::collections::BTreeMap;
use subtensor_pq_consensus::{
    ConsensusKeyProfile, ConsensusRole, PQ_AURA_ENGINE_ID, PqGrandpaEquivocationProof,
    PqGrandpaVote, PqGrandpaVoteKind, RegistrationDescriptor, descriptor_account_id,
    signing::{
        build_aura_pre_digest, derive_descriptor, dev_off_curve_master_seed,
        sign_classical_ed25519_grandpa_vote, sign_grandpa_vote, sign_pop,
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
    static MOCK_HASHED_ACCOUNTS: RefCell<BTreeMap<AuthorityIdHash, RegistrationDescriptor>> = const { RefCell::new(BTreeMap::new()) };
}

fn reset_mock_bridges() {
    MOCK_AURA_AUTHORITIES.with(|v| v.borrow_mut().clear());
    MOCK_AURA_SLOT.with(|s| *s.borrow_mut() = 0);
    MOCK_GRANDPA_AUTHORITIES.with(|v| v.borrow_mut().clear());
    MOCK_GRANDPA_PENDING.with(|p| *p.borrow_mut() = None);
    MOCK_GRANDPA_SET_ID.with(|s| *s.borrow_mut() = 0);
    MOCK_HASHED_ACCOUNTS.with(|m| m.borrow_mut().clear());
}

fn register_mock_hashed_account(desc: RegistrationDescriptor) {
    let id = descriptor_account_id(&desc);
    MOCK_HASHED_ACCOUNTS.with(|m| {
        m.borrow_mut().insert(id, desc);
    });
}

fn enact_mock_grandpa_and_finalize(block_num: u64) {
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

pub struct MockHashedAccountBridge;
impl HashedAccountBridge for MockHashedAccountBridge {
    fn registered_descriptor(id: &AuthorityIdHash) -> Option<RegistrationDescriptor> {
        MOCK_HASHED_ACCOUNTS.with(|m| m.borrow().get(id).copied())
    }
}

impl pallet_pq_consensus::Config for Test {
    type RuntimeEvent = RuntimeEvent;
    type MaxAuthorities = MaxAuthorities;
    type AuraBridge = MockAuraBridge;
    type GrandpaBridge = MockGrandpaBridge;
    type HashedAccountBridge = MockHashedAccountBridge;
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
        let sr_id = sr25519::Pair::from_seed(&[1u8; 32]).public().0;
        assert!(!rejects_legacy_public_keys(&sr_id));

        let fixed_seed = [2u8; 32];
        let fixed_id = descriptor_account_id(
            &derive_descriptor(&fixed_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
        assert!(rejects_legacy_public_keys(&fixed_id));

        let rot_seed =
            dev_off_curve_master_seed("//TestRotAura", ConsensusKeyProfile::RotatingFalcon1024)
                .unwrap();
        let rot_id = descriptor_account_id(
            &derive_descriptor(&rot_seed, ConsensusKeyProfile::RotatingFalcon1024).unwrap(),
        );
        assert!(rejects_legacy_public_keys(&rot_id));
        assert!(AuraRecords::<Test>::get(rot_id).is_none());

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

        // Slot 4 (4 % 3 == 1): stateless FixedMlDsa65 block.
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

        // Slot 5 (5 % 3 == 2): RotatingFalcon1024 gen-0 auto-registers & advances gen 0 -> 1.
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

        // Slot 8 (8 % 3 == 2): RotatingFalcon1024 gen-1 uses Registered record -> gen 2.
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
fn on_curve_rotating_wallet_registered_in_hashed_accounts_works_in_aura_and_grandpa() {
    new_test_ext().execute_with(|| {
        // Pick a seed that produces an ON-CURVE RotatingFalcon1024 wallet address.
        let mut on_curve_seed = [0u8; 32];
        let mut on_curve_desc = None;
        for i in 0u8..=255 {
            let candidate = [i; 32];
            let desc =
                derive_descriptor(&candidate, ConsensusKeyProfile::RotatingFalcon1024).unwrap();
            if !rejects_legacy_public_keys(&descriptor_account_id(&desc)) {
                on_curve_seed = candidate;
                on_curve_desc = Some(desc);
                break;
            }
        }
        let desc = on_curve_desc.unwrap();
        let auth_id = descriptor_account_id(&desc);
        assert!(!rejects_legacy_public_keys(&auth_id));

        // Register the wallet in `HashedAccounts` (no separate consensus registration call!).
        register_mock_hashed_account(desc);
        assert!(PqConsensus::requires_pq_aura(&auth_id));

        // Install into Aura::Authorities -> resolves as Registered(gen=0) and materializes AuraRecords on block 0.
        MockAuraBridge::change_authorities(vec![auth_id]).unwrap();
        assert!(matches!(
            PqConsensus::resolve_aura_entry(auth_id),
            AuraAuthorityEntry::Registered(ref r) if r.generation == 0 && r.authority_id == auth_id
        ));

        let pre0 = build_aura_pre_digest(
            &on_curve_seed,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            1,
            false,
        )
        .unwrap();
        let d0 = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre0.encode())],
        };
        System::initialize(&2, &H256::zero(), &d0);
        PqConsensus::on_initialize(2);
        assert_eq!(AuraRecords::<Test>::get(auth_id).unwrap().generation, 1);

        // Install into Grandpa::Authorities -> latches UnifiedGrandpaActive=true and supports
        // `advance_grandpa_key_generation` gen 0 -> 1 cleanly.
        let s1 = MockGrandpaBridge::schedule_immediate_change(vec![(auth_id, 1)]).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s1, None);
        enact_mock_grandpa_and_finalize(2);
        assert!(PqConsensus::is_unified_grandpa_active());
        assert!(matches!(
            PqConsensus::resolve_grandpa_entry(auth_id),
            GrandpaAuthorityEntry::Registered(ref r) if r.generation == 0 && r.active_public_key.is_none()
        ));

        let pop0 = sign_pop(
            &on_curve_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            &[0x11u8; 32],
        )
        .unwrap();
        let pop1 = sign_pop(
            &on_curve_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingFalcon1024,
            1,
            &[0x22u8; 32],
        )
        .unwrap();
        assert_ok!(PqConsensus::advance_grandpa_key_generation(
            RuntimeOrigin::root(),
            auth_id,
            pop1,
            Some(pop0),
        ));
        enact_mock_grandpa_and_finalize(3);
        let rec = GrandpaRecords::<Test>::get(auth_id).unwrap();
        assert_eq!(rec.generation, 1);
        assert!(rec.active_public_key.is_some());
    });
}

#[test]
#[should_panic(expected = "Classical AURA pre-digest forbidden for PQ/rotating authority")]
fn classical_aura_pre_digest_panics_on_stateless_fixed_pq_slot() {
    new_test_ext().execute_with(|| {
        let fixed_id = descriptor_account_id(
            &derive_descriptor(&[9u8; 32], ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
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
        let fixed_id = descriptor_account_id(
            &derive_descriptor(&[20u8; 32], ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
        MockAuraBridge::change_authorities(vec![fixed_id]).unwrap();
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

        let fixed_seed = [34u8; 32];
        let fixed_id = descriptor_account_id(
            &derive_descriptor(&fixed_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
        let set_mixed1 = vec![(fixed_id, 1), (ed2.public().0, 1), (ed3.public().0, 1)];
        assert_ok!(PqConsensus::validate_grandpa_change(&set_mixed1));
        let s2 = MockGrandpaBridge::schedule_immediate_change(set_mixed1).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s2, None);
        enact_mock_grandpa_and_finalize(2);
        assert!(PqConsensus::is_unified_grandpa_active());
        assert_ne!(PqConsensus::grandpa_pk_merkle_root(), [0u8; 32]);

        let rot_seed =
            dev_off_curve_master_seed("//TestRotGp", ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        let rot_id = descriptor_account_id(
            &derive_descriptor(&rot_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap(),
        );
        assert!(rejects_legacy_public_keys(&rot_id));
        assert!(GrandpaRecords::<Test>::get(rot_id).is_none());
        let set_mixed2 = vec![(fixed_id, 1), (rot_id, 1), (ed3.public().0, 1)];
        assert_ok!(PqConsensus::validate_grandpa_change(&set_mixed2));
        let s3 = MockGrandpaBridge::schedule_immediate_change(set_mixed2).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s3, None);
        enact_mock_grandpa_and_finalize(3);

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
        assert_noop!(
            PqConsensus::advance_grandpa_key_generation(
                RuntimeOrigin::signed(3),
                rot_id,
                pop_gen1.clone(),
                Some(pop_gen0.clone()),
            ),
            Error::<Test>::NotController
        );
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
        assert!(GrandpaRecords::<Test>::get(rot_id).is_none());
        enact_mock_grandpa_and_finalize(4);
        assert_eq!(GrandpaRecords::<Test>::get(rot_id).unwrap().generation, 1);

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
        // Distinct round in the SAME set_id MUST also be rejected as DuplicateEquivocationReport!
        let ed_sa_r2 = sign_classical_ed25519_grandpa_vote(&ed3, vote_a, 99, s3).unwrap();
        let ed_sb_r2 = sign_classical_ed25519_grandpa_vote(&ed3, vote_b, 99, s3).unwrap();
        let ed_proof_r2 = PqGrandpaEquivocationProof {
            set_id: s3,
            round: 99,
            authority_id: ed3.public().0,
            profile: ConsensusKeyProfile::ClassicalEd25519,
            generation: 0,
            revealed_public_key: None,
            first_vote: vote_a,
            first_signature: ed_sa_r2.signature,
            second_vote: vote_b,
            second_signature: ed_sb_r2.signature,
        };
        assert_noop!(
            PqConsensus::report_pq_grandpa_equivocation(RuntimeOrigin::none(), ed_proof_r2),
            Error::<Test>::DuplicateEquivocationReport
        );
        enact_mock_grandpa_and_finalize(6);
        assert!(
            !MockGrandpaBridge::authorities()
                .iter()
                .any(|(id, _)| *id == ed3.public().0)
        );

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

#[test]
fn active_offender_equivocation_rejected_when_change_pending_and_pruned_after_expiry() {
    new_test_ext().execute_with(|| {
        let fixed1 = descriptor_account_id(
            &derive_descriptor(&[41u8; 32], ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
        let ed2 = ed25519::Pair::from_seed(&[42u8; 32]);
        let set1 = vec![(fixed1, 1), (ed2.public().0, 1)];
        let s1 = MockGrandpaBridge::schedule_immediate_change(set1.clone()).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s1, None);
        enact_mock_grandpa_and_finalize(1);

        // Schedule another GRANDPA change in the same block -> active offender report MUST fail
        // with GrandpaChangePending without writing ReportedEquivocations!
        let s2 = MockGrandpaBridge::schedule_immediate_change(set1.clone()).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s2, None);

        let vote_a = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: H256::repeat_byte(0x11),
            target_number: 5u64,
        };
        let vote_b = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: H256::repeat_byte(0x22),
            target_number: 5u64,
        };
        let sa = sign_classical_ed25519_grandpa_vote(&ed2, vote_a, 1, s1).unwrap();
        let sb = sign_classical_ed25519_grandpa_vote(&ed2, vote_b, 1, s1).unwrap();
        let proof = PqGrandpaEquivocationProof {
            set_id: s1,
            round: 1,
            authority_id: ed2.public().0,
            profile: ConsensusKeyProfile::ClassicalEd25519,
            generation: 0,
            revealed_public_key: None,
            first_vote: vote_a,
            first_signature: sa.signature,
            second_vote: vote_b,
            second_signature: sb.signature,
        };
        assert_noop!(
            PqConsensus::report_pq_grandpa_equivocation(RuntimeOrigin::none(), proof.clone()),
            Error::<Test>::GrandpaChangePending
        );
        assert!(!ReportedEquivocations::<Test>::contains_key(
            s1,
            ed2.public().0
        ));

        // Enact s2, then reporting succeeds and removes ed2!
        enact_mock_grandpa_and_finalize(2);
        assert_ok!(PqConsensus::report_pq_grandpa_equivocation(
            RuntimeOrigin::none(),
            proof
        ));
        assert!(ReportedEquivocations::<Test>::contains_key(
            s1,
            ed2.public().0
        ));
        enact_mock_grandpa_and_finalize(3);
        assert_eq!(MockGrandpaBridge::authorities(), vec![(fixed1, 1)]);

        // Advance past MAX_HISTORICAL_GRANDPA_SETS + 1 transitions -> ReportedEquivocations[s1] pruned!
        for blk in 4..(4 + MAX_HISTORICAL_GRANDPA_SETS + 2) {
            let next_s = MockGrandpaBridge::schedule_immediate_change(vec![(fixed1, 1)]).unwrap();
            PqConsensus::note_grandpa_change_scheduled(next_s, None);
            enact_mock_grandpa_and_finalize(blk);
        }
        assert!(!ReportedEquivocations::<Test>::contains_key(
            s1,
            ed2.public().0
        ));
        assert!(GrandpaHistoricalSets::<Test>::get(s1, ed2.public().0).is_none());
    });
}

#[test]
fn off_curve_grandpa_and_aura_merkle_root_invariant_after_hashed_accounts_registration() {
    new_test_ext().execute_with(|| {
        let rot_seed =
            dev_off_curve_master_seed("//OffCurveMidSet", ConsensusKeyProfile::RotatingMlDsa65)
                .unwrap();
        let rot_desc = derive_descriptor(&rot_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        let rot_id = descriptor_account_id(&rot_desc);
        assert!(rejects_legacy_public_keys(&rot_id));

        // Enact off-curve rotating authority into GRANDPA BEFORE HashedAccounts registration.
        let s1 = MockGrandpaBridge::schedule_immediate_change(vec![(rot_id, 1)]).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s1, None);
        enact_mock_grandpa_and_finalize(1);

        let initial_root = PqConsensus::grandpa_pk_merkle_root();
        let initial_entries = PqConsensus::grandpa_authority_entries();
        assert!(matches!(
            PqConsensus::resolve_grandpa_entry(rot_id),
            GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == rot_id
        ));
        assert_eq!(authority_set_entry_root(&initial_entries), initial_root);

        // Register the same off-curve wallet in HashedAccounts mid-set (simulating first tx
        // auto-registration or sponsored HashedAccounts::register during set_id = s1).
        register_mock_hashed_account(rot_desc);

        // Merkle leaf & active entries MUST remain UnregisteredOffCurve (leaf tag 1) so
        // `grandpa_authorities()` never diverges from `GrandpaPkMerkleRoot` mid-set!
        assert!(matches!(
            PqConsensus::resolve_grandpa_entry(rot_id),
            GrandpaAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == rot_id
        ));
        assert_eq!(
            authority_set_entry_root(&PqConsensus::grandpa_authority_entries()),
            initial_root
        );
        assert!(matches!(
            PqConsensus::resolve_aura_entry(rot_id),
            AuraAuthorityEntry::UnregisteredOffCurve { authority_id } if authority_id == rot_id
        ));

        // Aura block 0 still expects `include_initial_commitment = true` and materializes AuraRecords.
        MockAuraBridge::change_authorities(vec![rot_id]).unwrap();
        let pre0 =
            build_aura_pre_digest(&rot_seed, ConsensusKeyProfile::RotatingMlDsa65, 0, 1, true)
                .unwrap();
        let d0 = Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre0.encode())],
        };
        System::initialize(&2, &H256::zero(), &d0);
        PqConsensus::on_initialize(2);
        assert_eq!(AuraRecords::<Test>::get(rot_id).unwrap().generation, 1);
    });
}

#[test]
fn shared_aura_grandpa_id_preserves_controller_and_cleans_grandpa_record_on_eviction() {
    new_test_ext().execute_with(|| {
        let shared_seed =
            dev_off_curve_master_seed("//SharedRoleVal", ConsensusKeyProfile::RotatingMlDsa65)
                .unwrap();
        let shared_desc =
            derive_descriptor(&shared_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        let shared_id = descriptor_account_id(&shared_desc);

        let honest_id = descriptor_account_id(
            &derive_descriptor(&[88u8; 32], ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );

        // Place `shared_id` in BOTH Aura and GRANDPA, bind controller 77.
        MockAuraBridge::change_authorities(vec![shared_id, honest_id]).unwrap();
        let s1 = MockGrandpaBridge::schedule_immediate_change(vec![(shared_id, 1), (honest_id, 1)])
            .unwrap();
        PqConsensus::note_grandpa_change_scheduled(s1, None);
        enact_mock_grandpa_and_finalize(1);
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            shared_id,
            77
        ));

        // Rotate Aura ONLY -> `ValidatorControllers[shared_id]` MUST remain intact for GRANDPA!
        let new_aura_seed =
            dev_off_curve_master_seed("//NewAuraKey", ConsensusKeyProfile::RotatingMlDsa65)
                .unwrap();
        let new_aura_desc =
            derive_descriptor(&new_aura_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        let new_aura_id = descriptor_account_id(&new_aura_desc);
        let aura_pop = sign_pop(
            &new_aura_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x11u8; 32],
        )
        .unwrap();
        assert_ok!(PqConsensus::rotate_controller_consensus_key(
            RuntimeOrigin::signed(77),
            ConsensusRole::Aura,
            shared_id,
            new_aura_desc,
            aura_pop,
        ));
        assert_eq!(ValidatorControllers::<Test>::get(new_aura_id), Some(77));
        assert_eq!(ValidatorControllers::<Test>::get(shared_id), Some(77));

        // Now advance GRANDPA on `shared_id` using controller 77 (proves controller not locked out!).
        let pop0 = sign_pop(
            &shared_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x12u8; 32],
        )
        .unwrap();
        let pop1 = sign_pop(
            &shared_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            &[0x13u8; 32],
        )
        .unwrap();
        assert_ok!(PqConsensus::advance_grandpa_key_generation(
            RuntimeOrigin::signed(77),
            shared_id,
            pop1,
            Some(pop0),
        ));
        enact_mock_grandpa_and_finalize(2);
        assert!(GrandpaRecords::<Test>::contains_key(shared_id));

        // Re-add `shared_id` into Aura too, then equivocate in GRANDPA -> eviction MUST remove
        // `GrandpaRecords[shared_id]` cleanly while preserving `ValidatorControllers[shared_id]`
        // because `shared_id` is still active in Aura!
        MockAuraBridge::change_authorities(vec![shared_id, honest_id]).unwrap();
        let cur_set = PqConsensus::grandpa_set_id();
        let va = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: H256::repeat_byte(0xAA),
            target_number: 10u64,
        };
        let vb = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: H256::repeat_byte(0xBB),
            target_number: 10u64,
        };
        let sa = sign_grandpa_vote(
            &shared_seed,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            va,
            1,
            cur_set,
            false,
            &[0x31u8; 32],
        )
        .unwrap();
        let sb = sign_grandpa_vote(
            &shared_seed,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            vb,
            1,
            cur_set,
            false,
            &[0x32u8; 32],
        )
        .unwrap();
        let proof = PqGrandpaEquivocationProof {
            set_id: cur_set,
            round: 1,
            authority_id: shared_id,
            profile: ConsensusKeyProfile::RotatingMlDsa65,
            generation: 1,
            revealed_public_key: None,
            first_vote: va,
            first_signature: sa.signature,
            second_vote: vb,
            second_signature: sb.signature,
        };
        assert_ok!(PqConsensus::report_pq_grandpa_equivocation(
            RuntimeOrigin::none(),
            proof
        ));
        enact_mock_grandpa_and_finalize(3);
        assert!(GrandpaRecords::<Test>::get(shared_id).is_none());
        assert_eq!(MockGrandpaBridge::authorities(), vec![(honest_id, 1)]);
        assert_eq!(ValidatorControllers::<Test>::get(shared_id), Some(77));

        // Finally rotate Aura away from `shared_id` -> now absent from BOTH roles, controller removed!
        let final_aura_seed =
            dev_off_curve_master_seed("//FinalAuraKey", ConsensusKeyProfile::RotatingMlDsa65)
                .unwrap();
        let final_aura_desc =
            derive_descriptor(&final_aura_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        let final_aura_pop = sign_pop(
            &final_aura_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x44u8; 32],
        )
        .unwrap();
        assert_ok!(PqConsensus::rotate_controller_consensus_key(
            RuntimeOrigin::signed(77),
            ConsensusRole::Aura,
            shared_id,
            final_aura_desc,
            final_aura_pop,
        ));
        assert!(ValidatorControllers::<Test>::get(shared_id).is_none());
    });
}

#[test]
fn reported_equivocations_pruned_before_unified_grandpa_active() {
    new_test_ext().execute_with(|| {
        let ed1 = ed25519::Pair::from_seed(&[61u8; 32]);
        let ed2 = ed25519::Pair::from_seed(&[62u8; 32]);
        let ed3 = ed25519::Pair::from_seed(&[63u8; 32]);
        let classical_set = vec![
            (ed1.public().0, 1),
            (ed2.public().0, 1),
            (ed3.public().0, 1),
        ];
        let s1 = MockGrandpaBridge::schedule_immediate_change(classical_set).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s1, None);
        enact_mock_grandpa_and_finalize(1);
        assert!(!PqConsensus::is_unified_grandpa_active());

        let va = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: H256::repeat_byte(0x10),
            target_number: 2u64,
        };
        let vb = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: H256::repeat_byte(0x20),
            target_number: 2u64,
        };
        let sa = sign_classical_ed25519_grandpa_vote(&ed2, va, 1, s1).unwrap();
        let sb = sign_classical_ed25519_grandpa_vote(&ed2, vb, 1, s1).unwrap();
        let proof = PqGrandpaEquivocationProof {
            set_id: s1,
            round: 1,
            authority_id: ed2.public().0,
            profile: ConsensusKeyProfile::ClassicalEd25519,
            generation: 0,
            revealed_public_key: None,
            first_vote: va,
            first_signature: sa.signature,
            second_vote: vb,
            second_signature: sb.signature,
        };
        assert_ok!(PqConsensus::report_pq_grandpa_equivocation(
            RuntimeOrigin::none(),
            proof
        ));
        assert!(ReportedEquivocations::<Test>::contains_key(
            s1,
            ed2.public().0
        ));
        enact_mock_grandpa_and_finalize(2);
        assert!(!PqConsensus::is_unified_grandpa_active());

        // Advance classical-only sets past MAX_HISTORICAL_GRANDPA_SETS + 1: must still prune!
        let remaining = vec![(ed1.public().0, 1), (ed3.public().0, 1)];
        for blk in 3..(3 + MAX_HISTORICAL_GRANDPA_SETS + 2) {
            let next_s = MockGrandpaBridge::schedule_immediate_change(remaining.clone()).unwrap();
            PqConsensus::note_grandpa_change_scheduled(next_s, None);
            enact_mock_grandpa_and_finalize(blk);
        }
        assert!(!PqConsensus::is_unified_grandpa_active());
        assert!(!ReportedEquivocations::<Test>::contains_key(
            s1,
            ed2.public().0
        ));
    });
}

#[test]
fn controller_rotation_enforces_separate_off_curve_unregistered_role_isolated_session_keys() {
    new_test_ext().execute_with(|| {
        let controller_id = 77u64;
        let aura_seed =
            dev_off_curve_master_seed("//IsoAura", ConsensusKeyProfile::FixedMlDsa65).unwrap();
        let gp_seed =
            dev_off_curve_master_seed("//IsoGrandpa", ConsensusKeyProfile::FixedMlDsa65).unwrap();
        let aura_id = descriptor_account_id(
            &derive_descriptor(&aura_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
        let gp_id = descriptor_account_id(
            &derive_descriptor(&gp_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
        MockAuraBridge::change_authorities(vec![aura_id]).unwrap();
        let s1 = MockGrandpaBridge::schedule_immediate_change(vec![(gp_id, 1)]).unwrap();
        PqConsensus::note_grandpa_change_scheduled(s1, None);
        enact_mock_grandpa_and_finalize(1);

        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            aura_id,
            controller_id,
        ));
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            gp_id,
            controller_id,
        ));

        // 1. Rotating Aura onto an authority ID already active in GRANDPA MUST fail!
        let gp_desc = derive_descriptor(&gp_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap();
        let gp_as_aura_pop = sign_pop(
            &gp_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            &[0x11u8; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::rotate_controller_consensus_key(
                RuntimeOrigin::signed(controller_id),
                ConsensusRole::Aura,
                aura_id,
                gp_desc,
                gp_as_aura_pop,
            ),
            Error::<Test>::AuthorityAlreadyExists
        );

        // 2. Rotating GRANDPA onto an authority ID already active in Aura MUST fail!
        let aura_desc = derive_descriptor(&aura_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap();
        let aura_as_gp_pop = sign_pop(
            &aura_seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            &[0x22u8; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::rotate_controller_consensus_key(
                RuntimeOrigin::signed(controller_id),
                ConsensusRole::Grandpa,
                gp_id,
                aura_desc,
                aura_as_gp_pop,
            ),
            Error::<Test>::AuthorityAlreadyExists
        );

        // 3. Rotating onto a wallet already registered in HashedAccounts MUST fail!
        let hashed_seed = dev_off_curve_master_seed(
            "//AlreadySpendingWallet",
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .unwrap();
        let hashed_desc =
            derive_descriptor(&hashed_seed, ConsensusKeyProfile::RotatingMlDsa65).unwrap();
        register_mock_hashed_account(hashed_desc);
        let hashed_pop = sign_pop(
            &hashed_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x33u8; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::rotate_controller_consensus_key(
                RuntimeOrigin::signed(controller_id),
                ConsensusRole::Aura,
                aura_id,
                hashed_desc,
                hashed_pop,
            ),
            Error::<Test>::InvalidDescriptor
        );

        // 4. Rotating onto an on-curve rotating descriptor MUST fail!
        let (on_curve_seed, on_curve_desc) = (0u8..=255)
            .find_map(|b| {
                let s = [b; 32];
                let d = derive_descriptor(&s, ConsensusKeyProfile::RotatingFalcon1024).unwrap();
                (!descriptor_is_off_curve(&d)).then_some((s, d))
            })
            .unwrap();
        let on_curve_pop = sign_pop(
            &on_curve_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            &[0x44u8; 32],
        )
        .unwrap();
        assert_noop!(
            PqConsensus::rotate_controller_consensus_key(
                RuntimeOrigin::signed(controller_id),
                ConsensusRole::Aura,
                aura_id,
                on_curve_desc,
                on_curve_pop,
            ),
            Error::<Test>::InvalidDescriptor
        );
    });
}
