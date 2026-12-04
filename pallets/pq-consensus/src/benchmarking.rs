//! Benchmarks for `pallet-pq-consensus`.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::indexing_slicing)]

use super::*;
use frame_benchmarking::v2::*;
use frame_support::traits::Currency;
use frame_system::RawOrigin;
use sp_runtime::traits::{SaturatedConversion, Saturating};
use subtensor_pq_consensus::{
    ConsensusKeyProfile, ConsensusRole, PqGrandpaEquivocationProof, PqGrandpaVote,
    PqGrandpaVoteKind,
    signing::{
        derive_aura_registration, derive_descriptor, derive_grandpa_registration,
        sign_grandpa_vote, sign_pop,
    },
};

fn seed_for(i: u8) -> [u8; 32] {
    [i.saturating_add(11); 32]
}

#[benchmarks]
mod benchmarks {
    use super::*;

    #[benchmark]
    fn register_consensus_key() {
        let caller: T::AccountId = whitelisted_caller();
        let balance =
            T::RegistrationDeposit::get().saturating_add(1_000_000_000_000u64.saturated_into());
        T::Currency::make_free_balance_be(&caller, balance);
        let reg = derive_grandpa_registration(&seed_for(1), ConsensusKeyProfile::RotatingMlDsa65)
            .expect("valid registration");

        #[extrinsic_call]
        _(RawOrigin::Signed(caller), reg);
    }

    #[benchmark]
    fn set_validator_controller() {
        let reg = derive_aura_registration(&seed_for(2), ConsensusKeyProfile::FixedMlDsa65)
            .expect("valid aura registration");
        let ConsensusKeyRegistration::Aura { descriptor, .. } = &reg else {
            unreachable!();
        };
        let auth_id = descriptor.authority_id();
        Pallet::<T>::register_consensus_key(RawOrigin::Root.into(), reg).expect("register");
        let controller: T::AccountId = whitelisted_caller();

        #[extrinsic_call]
        _(RawOrigin::Root, auth_id, controller);
    }

    #[benchmark]
    fn advance_grandpa_key_generation() {
        let seed = seed_for(3);
        let reg = derive_grandpa_registration(&seed, ConsensusKeyProfile::RotatingMlDsa65)
            .expect("valid grandpa registration");
        let ConsensusKeyRegistration::Grandpa { descriptor, .. } = &reg else {
            unreachable!();
        };
        let auth_id = descriptor.authority_id();
        Pallet::<T>::register_consensus_key(RawOrigin::Root.into(), reg).expect("register");
        T::GrandpaBridge::set_authorities_for_benchmark(alloc::vec![(auth_id, 1)]);
        let controller: T::AccountId = whitelisted_caller();
        Pallet::<T>::set_validator_controller(RawOrigin::Root.into(), auth_id, controller.clone())
            .expect("controller");

        let pop = sign_pop(
            &seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            &[0x42u8; 32],
        )
        .expect("pop");

        #[extrinsic_call]
        _(RawOrigin::Signed(controller), auth_id, pop);
    }

    #[benchmark]
    fn rotate_controller_consensus_key() {
        let seed1 = seed_for(4);
        let seed2 = seed_for(5);
        let reg1 = derive_aura_registration(&seed1, ConsensusKeyProfile::RotatingSr25519)
            .expect("valid aura registration");
        let ConsensusKeyRegistration::Aura { descriptor, .. } = &reg1 else {
            unreachable!();
        };
        let old_id = descriptor.authority_id();
        Pallet::<T>::register_consensus_key(RawOrigin::Root.into(), reg1).expect("register");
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
        let reg = derive_grandpa_registration(&seed, ConsensusKeyProfile::FixedMlDsa65)
            .expect("valid grandpa registration");
        let ConsensusKeyRegistration::Grandpa { descriptor, .. } = &reg else {
            unreachable!();
        };
        let auth_id = descriptor.authority_id();
        Pallet::<T>::register_consensus_key(RawOrigin::Root.into(), reg).expect("register");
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
            false,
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
            false,
            &[0x66u8; 32],
        )
        .expect("vote b");

        let proof = PqGrandpaEquivocationProof {
            set_id,
            round: 1,
            authority_id: auth_id,
            profile: ConsensusKeyProfile::FixedMlDsa65,
            generation: 0,
            revealed_public_key: None,
            first_vote: vote_a,
            first_signature: sa.signature,
            second_vote: vote_b,
            second_signature: sb.signature,
        };

        #[extrinsic_call]
        _(RawOrigin::None, proof);
    }
}
