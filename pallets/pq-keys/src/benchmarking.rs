//! FRAME benchmarks using the committed RISC Zero receipt and real ML-DSA-65 signatures.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use frame_benchmarking::v2::*;
use frame_support::{
    BoundedVec,
    dispatch::{DispatchInfo, UnfilteredDispatchable},
    pallet_prelude::{ValidateUnsigned, Zero},
};
use frame_system::{RawOrigin, pallet_prelude::BlockNumberFor};
use sp_runtime::{
    traits::{TransactionExtension, TxBaseImplication},
    transaction_validity::TransactionSource,
};

#[benchmarks(
    where
        T::Hash: From<sp_core::H256>,
        T: Send + Sync + TypeInfo,
        <T as frame_system::Config>::RuntimeCall: codec::Decode
            + sp_runtime::traits::Dispatchable<
                Info = DispatchInfo,
                PostInfo = frame_support::dispatch::PostDispatchInfo,
            > + frame_support::traits::IsSubType<crate::Call<T>>,
        <<T as frame_system::Config>::RuntimeCall as sp_runtime::traits::Dispatchable>::RuntimeOrigin:
            sp_runtime::traits::AsSystemOriginSigner<T::AccountId>,
)]
mod benchmarks {
    use super::*;

    #[benchmark]
    fn migrate_with_proof() -> Result<(), BenchmarkError> {
        // An unsigned call is verified once in pre-dispatch and again in dispatch.
        // Time both operations rather than charging only the extrinsic's second verification.
        // This succinct receipt has a fixed size and is valid only for its exact address,
        // public key and genesis journal. Do not replace it with a padded or mock proof.
        let journal = include_bytes!("fixtures/r0-mini-secret-journal.bin");
        let address = T::AccountId::decode(&mut &journal[..32])
            .map_err(|_| BenchmarkError::Stop("fixture address"))?;
        let genesis: T::Hash = sp_core::H256::from_slice(
            journal
                .get(66..)
                .ok_or(BenchmarkError::Stop("fixture genesis"))?,
        )
        .into();
        frame_system::BlockHash::<T>::insert(BlockNumberFor::<T>::zero(), genesis);
        let pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen> =
            include_bytes!("fixtures/r0-mini-secret-pq-public.bin")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture public key"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-mini-secret-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;

        let call = Call::<T>::migrate_with_proof {
            address: address.clone(),
            scheme: PqScheme::MlDsa65,
            pq_public: pq_public.clone(),
            proof: proof.clone(),
        };

        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(frame_system::RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }

        assert!(PqKeyOf::<T>::contains_key(address));
        assert_eq!(MigrationsThisBlock::<T>::get(), 1);
        Ok(())
    }

    #[benchmark]
    fn migrate_with_seed_proof() -> Result<(), BenchmarkError> {
        let journal = include_bytes!("fixtures/r0-ledger-journal.bin");
        let address = T::AccountId::decode(&mut &journal[..32])
            .map_err(|_| BenchmarkError::Stop("fixture address"))?;
        let genesis: T::Hash = sp_core::H256::from_slice(
            journal
                .get(66..)
                .ok_or(BenchmarkError::Stop("fixture genesis"))?,
        )
        .into();
        frame_system::BlockHash::<T>::insert(BlockNumberFor::<T>::zero(), genesis);
        let pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen> =
            include_bytes!("fixtures/r0-ledger-pq-public.bin")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture public key"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-ledger-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;
        let call = Call::<T>::migrate_with_seed_proof {
            address: address.clone(),
            statement: SeedStatement::LedgerEd25519Bip32,
            scheme: PqScheme::MlDsa65,
            pq_public,
            proof,
        };

        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(frame_system::RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }

        assert!(PqKeyOf::<T>::contains_key(address));
        assert_eq!(MigrationsThisBlock::<T>::get(), 1);
        Ok(())
    }

    #[benchmark]
    fn migrate_h160_with_proof() -> Result<(), BenchmarkError> {
        let journal = include_bytes!("fixtures/r0-evm-journal.bin");
        let address = sp_core::H160::from_slice(
            journal
                .get(..20)
                .ok_or(BenchmarkError::Stop("fixture address"))?,
        );
        let genesis: T::Hash = sp_core::H256::from_slice(
            journal
                .get(54..)
                .ok_or(BenchmarkError::Stop("fixture genesis"))?,
        )
        .into();
        frame_system::BlockHash::<T>::insert(BlockNumberFor::<T>::zero(), genesis);
        let pq_public: BoundedVec<u8, T::MaxPqPublicKeyLen> =
            include_bytes!("fixtures/r0-evm-pq-public.bin")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture public key"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-evm-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;
        let call = Call::<T>::migrate_h160_with_proof {
            address,
            scheme: PqScheme::MlDsa65,
            pq_public,
            proof,
        };

        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(frame_system::RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }

        assert!(PqKeyOfH160::<T>::contains_key(address));
        assert_eq!(MigrationsThisBlock::<T>::get(), 1);
        Ok(())
    }

    #[benchmark]
    fn bind_with_ec_signature() -> Result<(), BenchmarkError> {
        let account: T::AccountId = whitelisted_caller();
        let seed = [1; 32];
        let public = ml_dsa_65_public_from_seed(&seed);
        let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
        let payload = (genesis, &account, b"bittensor/pq-bind").encode();
        let signature = sign_ml_dsa_65(&seed, &payload, PQ_TRANSACTION_CONTEXT, &[2; 32])
            .ok_or(BenchmarkError::Stop("ML-DSA signing"))?;

        #[extrinsic_call]
        _(
            RawOrigin::Signed(account.clone()),
            PqScheme::MlDsa65,
            public.to_vec().try_into().unwrap(),
            signature.to_vec().try_into().unwrap(),
        );

        assert!(PqKeyOf::<T>::contains_key(account));
        Ok(())
    }

    #[benchmark]
    fn set_ec_frozen() -> Result<(), BenchmarkError> {
        #[extrinsic_call]
        _(RawOrigin::Root, true);

        assert!(EcFrozen::<T>::get());
        Ok(())
    }

    /// Full valid ML-DSA-65 verification, including the bound-key storage read.
    /// The payload covers the 10 MiB absolute block length, including the smaller
    /// normal-dispatch maximum. Production signs the encoded call/extensions/implicit
    /// rather than an independently allocated message.
    #[benchmark]
    fn pq_signature_verify(n: Linear<0, 10485760>) -> Result<(), BenchmarkError> {
        let account: T::AccountId = whitelisted_caller();
        let seed = [3; 32];
        let public = ml_dsa_65_public_from_seed(&seed);
        PqKeyOf::<T>::insert(
            &account,
            BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: public.to_vec().try_into().unwrap(),
            },
        );
        let payload = alloc::vec![0; n as usize];
        let signature = sign_ml_dsa_65(&seed, &payload, PQ_TRANSACTION_CONTEXT, &[4; 32])
            .ok_or(BenchmarkError::Stop("ML-DSA signing"))?;

        #[block]
        {
            assert!(Pallet::<T>::verify_account_signature(
                &account,
                PqScheme::MlDsa65,
                &signature,
                &payload,
            ));
        }
        Ok(())
    }

    /// Worst successful storage path for an ordinary unbound signed origin.
    #[benchmark]
    fn check_pq_binding() -> Result<(), BenchmarkError> {
        let account: T::AccountId = whitelisted_caller();
        let call = <T as frame_system::Config>::RuntimeCall::decode(&mut &[0u8; 128][..])
            .map_err(|_| BenchmarkError::Stop("benchmark runtime call"))?;

        #[block]
        {
            CheckPqBinding::<T>::new()
                .validate(
                    RawOrigin::Signed(account).into(),
                    &call,
                    &DispatchInfo::default(),
                    0,
                    (),
                    &TxBaseImplication(()),
                    TransactionSource::External,
                )
                .unwrap();
        }
        Ok(())
    }

    impl_benchmark_test_suite!(Pallet, crate::mock::new_test_ext(), crate::mock::Test);
}
