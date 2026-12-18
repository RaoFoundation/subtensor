//! Benchmarks for `pallet-personhood`.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used
)]

use crate::{Attestation, pallet::*};
use frame_benchmarking::{account, v2::*};
use frame_support::traits::{
    Get,
    fungible::{InspectHold, Mutate},
};
use frame_system::RawOrigin;
use sp_runtime::SaturatedConversion;
use subtensor_runtime_common::{TaoBalance, Token};

const SEED: u32 = 0;

#[benchmarks]
mod benchmarks {
    use super::*;

    #[benchmark]
    fn attest() {
        let attester: T::AccountId = account("attester", 0, SEED);
        let coldkey: T::AccountId = account("coldkey", 0, SEED);
        let deposit = T::AttestationDeposit::get();
        let initial_balance = deposit + TaoBalance::from(1_000_000_000u64);
        T::Currency::set_balance(&attester, initial_balance);

        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into();
        let person_id = [7u8; 32];
        let expires_at = Some(now + 1_000);

        #[extrinsic_call]
        _(
            RawOrigin::Signed(attester.clone()),
            coldkey.clone(),
            person_id,
            expires_at,
        );

        assert_eq!(
            Attestations::<T>::get(&attester, &coldkey),
            Some(Attestation {
                person_id,
                expires_at,
                deposit,
            })
        );
        assert_eq!(
            T::Currency::balance_on_hold(&HoldReason::Attestation.into(), &attester),
            deposit
        );
    }

    #[benchmark]
    fn revoke() {
        let attester: T::AccountId = account("attester", 0, SEED);
        let coldkey: T::AccountId = account("coldkey", 0, SEED);
        let deposit = T::AttestationDeposit::get();
        let initial_balance = deposit + TaoBalance::from(1_000_000_000u64);
        T::Currency::set_balance(&attester, initial_balance);

        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into();
        let expires_at = now.saturating_add(100);
        let person_id = [8u8; 32];
        Pallet::<T>::attest(
            RawOrigin::Signed(attester.clone()).into(),
            coldkey.clone(),
            person_id,
            Some(expires_at),
        )
        .unwrap();

        #[extrinsic_call]
        _(RawOrigin::Signed(attester.clone()), coldkey.clone());

        assert!(Attestations::<T>::get(&attester, &coldkey).is_none());
        assert_eq!(
            T::Currency::balance_on_hold(&HoldReason::Attestation.into(), &attester),
            TaoBalance::ZERO
        );
    }

    #[benchmark]
    fn unlink() {
        let attester: T::AccountId = account("attester", 0, SEED);
        let coldkey: T::AccountId = account("coldkey", 0, SEED);
        let deposit = T::AttestationDeposit::get();
        let initial_balance = deposit + TaoBalance::from(1_000_000_000u64);
        T::Currency::set_balance(&attester, initial_balance);

        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into();
        let expires_at = now.saturating_add(100);
        let person_id = [9u8; 32];
        Pallet::<T>::attest(
            RawOrigin::Signed(attester.clone()).into(),
            coldkey.clone(),
            person_id,
            Some(expires_at),
        )
        .unwrap();

        #[extrinsic_call]
        _(RawOrigin::Signed(coldkey.clone()), attester.clone());

        assert!(Attestations::<T>::get(&attester, &coldkey).is_none());
        assert_eq!(
            T::Currency::balance_on_hold(&HoldReason::Attestation.into(), &attester),
            TaoBalance::ZERO
        );
    }

    impl_benchmark_test_suite!(Pallet, crate::mock::new_test_ext(), crate::mock::Test);
}
