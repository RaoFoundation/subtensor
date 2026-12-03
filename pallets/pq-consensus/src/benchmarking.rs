//! Runtime benchmarks for `pallet-pq-consensus`.

use super::*;
use frame_benchmarking::v2::*;
use frame_system::RawOrigin;
use subtensor_pq_consensus::signing;

#[benchmarks]
mod benchmarks {
    use super::*;

    #[benchmark]
    fn set_pq_aura_authorities(n: Linear<1, 32>) {
        let mut inputs = BoundedVec::<AuraAuthorityInput, T::MaxAuraAuthorities>::new();
        for i in 0..n {
            let seed = signing::dev_master_seed(&alloc::format!("//BenchAura{i}"));
            let input =
                signing::derive_aura_authority_input(&seed, ConsensusKeyProfile::FixedMlDsa65)
                    .unwrap_or_else(|_| unreachable!());
            let _ = inputs.try_push(input);
        }

        #[extrinsic_call]
        _(RawOrigin::Root, inputs, true);
    }

    #[benchmark]
    fn schedule_pq_grandpa_change(n: Linear<1, 32>) {
        let mut inputs = BoundedVec::<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>::new();
        for i in 0..n {
            let seed = signing::dev_master_seed(&alloc::format!("//BenchGrandpa{i}"));
            let input = signing::derive_grandpa_authority_input(
                &seed,
                ConsensusKeyProfile::RotatingMlDsa65,
                1,
            )
            .unwrap_or_else(|_| unreachable!());
            let _ = inputs.try_push(input);
        }

        #[extrinsic_call]
        _(RawOrigin::Root, inputs, Zero::zero(), true);
    }

    #[benchmark]
    fn set_validator_controller() {
        let seed = signing::dev_master_seed("//BenchCtrl");
        let input = signing::derive_aura_authority_input(&seed, ConsensusKeyProfile::FixedMlDsa65)
            .unwrap_or_else(|_| unreachable!());
        let id = input.descriptor.authority_id();
        let mut list = BoundedVec::<AuraAuthorityInput, T::MaxAuraAuthorities>::new();
        let _ = list.try_push(input);
        let _ = Pallet::<T>::set_pq_aura_authorities(RawOrigin::Root.into(), list, true);
        let controller: T::AccountId = whitelisted_caller();

        #[extrinsic_call]
        _(RawOrigin::Root, id, controller);
    }

    #[benchmark]
    fn advance_grandpa_key_generation() {
        let seed = signing::dev_master_seed("//BenchAdvGrandpa");
        let input =
            signing::derive_grandpa_authority_input(&seed, ConsensusKeyProfile::RotatingMlDsa65, 1)
                .unwrap_or_else(|_| unreachable!());
        let id = input.descriptor.authority_id();
        let mut list = BoundedVec::<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>::new();
        let _ = list.try_push(input);
        let _ = Pallet::<T>::apply_grandpa_authorities_now(list, 1, true);
        let controller: T::AccountId = whitelisted_caller();
        ValidatorControllers::<T>::insert(id, controller.clone());
        let pop = signing::sign_pop(
            &seed,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            &[0x33; 32],
        )
        .unwrap_or_else(|_| unreachable!());

        #[extrinsic_call]
        _(RawOrigin::Signed(controller), id, pop);
    }

    #[benchmark]
    fn rotate_controller_consensus_key() {
        let old_seed = signing::dev_master_seed("//BenchOldKey");
        let new_seed = signing::dev_master_seed("//BenchNewKey");
        let old_input =
            signing::derive_aura_authority_input(&old_seed, ConsensusKeyProfile::RotatingSr25519)
                .unwrap_or_else(|_| unreachable!());
        let old_id = old_input.descriptor.authority_id();
        let mut list = BoundedVec::<AuraAuthorityInput, T::MaxAuraAuthorities>::new();
        let _ = list.try_push(old_input);
        let _ = Pallet::<T>::set_pq_aura_authorities(RawOrigin::Root.into(), list, true);
        let controller: T::AccountId = whitelisted_caller();
        ValidatorControllers::<T>::insert(old_id, controller.clone());

        let new_desc = signing::derive_descriptor(
            &new_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
        )
        .unwrap_or_else(|_| unreachable!());
        let pop = signing::sign_pop(
            &new_seed,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            &[0x44; 32],
        )
        .unwrap_or_else(|_| unreachable!());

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
        let seed = signing::dev_master_seed("//BenchEquiv");
        let input =
            signing::derive_grandpa_authority_input(&seed, ConsensusKeyProfile::FixedMlDsa65, 1)
                .unwrap_or_else(|_| unreachable!());
        let id = input.descriptor.authority_id();
        let mut list = BoundedVec::<GrandpaAuthorityInput, T::MaxGrandpaAuthorities>::new();
        let _ = list.try_push(input);
        let _ = Pallet::<T>::apply_grandpa_authorities_now(list, 1, true);

        let vote_a = subtensor_pq_consensus::PqGrandpaVote {
            kind: subtensor_pq_consensus::PqGrandpaVoteKind::Precommit,
            target_hash: T::Hash::default(),
            target_number: BlockNumberFor::<T>::from(1u32),
        };
        let vote_b = subtensor_pq_consensus::PqGrandpaVote {
            kind: subtensor_pq_consensus::PqGrandpaVoteKind::Precommit,
            target_hash: T::Hash::default(),
            target_number: BlockNumberFor::<T>::from(2u32),
        };
        let sig_a = signing::sign_grandpa_vote(
            &seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            vote_a,
            5,
            1,
            &[0x55; 32],
        )
        .unwrap_or_else(|_| unreachable!());
        let sig_b = signing::sign_grandpa_vote(
            &seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            vote_b,
            5,
            1,
            &[0x66; 32],
        )
        .unwrap_or_else(|_| unreachable!());
        let proof = PqGrandpaEquivocationProof {
            set_id: 1,
            round: 5,
            authority_id: id,
            profile: ConsensusKeyProfile::FixedMlDsa65,
            generation: 0,
            first_vote: vote_a,
            first_signature: sig_a.signature,
            second_vote: vote_b,
            second_signature: sig_b.signature,
        };

        #[extrinsic_call]
        _(RawOrigin::None, proof);
    }
}
