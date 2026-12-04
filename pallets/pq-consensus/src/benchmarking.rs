//! Benchmarks for `pallet-pq-consensus`.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::indexing_slicing)]

use super::*;
use frame_benchmarking::v2::*;
use frame_system::RawOrigin;
use subtensor_pq_consensus::{
    ConsensusKeyProfile, ConsensusRole, PqGrandpaEquivocationProof, PqGrandpaVote,
    PqGrandpaVoteKind,
    signing::{derive_descriptor, sign_grandpa_vote, sign_pop},
};

fn seed_for(i: u8) -> [u8; 32] {
    [i.saturating_add(11); 32]
}

#[benchmarks]
mod benchmarks {
    use super::*;

    #[benchmark]
    fn set_validator_controller() {
        let auth_id = derive_descriptor(
            &seed_for(2),
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .expect("valid aura descriptor")
        .authority_id();
        T::AuraBridge::change_authorities(alloc::vec![auth_id]).expect("set aura");
        let controller: T::AccountId = whitelisted_caller();

        #[extrinsic_call]
        _(RawOrigin::Root, auth_id, controller);
    }

    #[benchmark]
    fn advance_grandpa_key_generation() {
        // Worst-case path: first-use bootstrap (gen 0 -> 1) verifying two ML-DSA-65 PoPs.
        let seed = seed_for(3);
        let auth_id = derive_descriptor(
            &seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .expect("valid grandpa descriptor")
        .authority_id();
        T::GrandpaBridge::set_authorities_for_benchmark(alloc::vec![(auth_id, 1)]);
        let controller: T::AccountId = whitelisted_caller();
        Pallet::<T>::set_validator_controller(RawOrigin::Root.into(), auth_id, controller.clone())
            .expect("controller");

        let pop0 = sign_pop(
            &seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x41u8; 32],
        )
        .expect("pop0");
        let pop1 = sign_pop(
            &seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            &[0x42u8; 32],
        )
        .expect("pop1");

        #[extrinsic_call]
        _(RawOrigin::Signed(controller), auth_id, pop1, Some(pop0));
    }

    #[benchmark]
    fn rotate_controller_consensus_key() {
        let seed1 = seed_for(4);
        let seed2 = seed_for(5);
        let old_id = derive_descriptor(
            &seed1,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingSr25519,
        )
        .expect("valid aura descriptor")
        .authority_id();
        T::AuraBridge::change_authorities(alloc::vec![old_id]).expect("set aura");
        let controller: T::AccountId = whitelisted_caller();
        Pallet::<T>::set_validator_controller(RawOrigin::Root.into(), old_id, controller.clone())
            .expect("controller");

        let new_desc = derive_descriptor(
            &seed2,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .expect("desc");
        let pop = sign_pop(
            &seed2,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x33u8; 32],
        )
        .expect("pop");

        #[extrinsic_call]
        _(
            RawOrigin::Signed(controller),
            ConsensusRole::Aura,
            old_id,
            new_desc,
            pop,
        );
    }

    #[benchmark]
    fn report_pq_grandpa_equivocation() {
        let seed = seed_for(6);
        let auth_id = derive_descriptor(
            &seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .expect("valid grandpa descriptor")
        .authority_id();
        let set_id = T::GrandpaBridge::current_set_id();
        let entry = Pallet::<T>::resolve_grandpa_entry(auth_id);
        GrandpaHistoricalSets::<T>::insert(set_id, auth_id, entry);

        let vote_a = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: T::Hash::default(),
            target_number: BlockNumberFor::<T>::from(1u32),
        };
        let vote_b = PqGrandpaVote {
            kind: PqGrandpaVoteKind::Prevote,
            target_hash: T::Hash::default(),
            target_number: BlockNumberFor::<T>::from(2u32),
        };
        let sa = sign_grandpa_vote(
            &seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            vote_a,
            1,
            set_id,
            true,
            &[0x55u8; 32],
        )
        .expect("vote a");
        let sb = sign_grandpa_vote(
            &seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            vote_b,
            1,
            set_id,
            true,
            &[0x66u8; 32],
        )
        .expect("vote b");

        let proof = PqGrandpaEquivocationProof {
            set_id,
            round: 1,
            authority_id: auth_id,
            profile: ConsensusKeyProfile::FixedMlDsa65,
            generation: 0,
            revealed_public_key: sa.revealed_public_key,
            first_vote: vote_a,
            first_signature: sa.signature,
            second_vote: vote_b,
            second_signature: sb.signature,
        };

        #[extrinsic_call]
        _(RawOrigin::None, proof);
    }
}
