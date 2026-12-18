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
use sp_std::vec::Vec;

// Generate benchmark witnesses with the same pure-Rust secp256k1 backend in native and Wasm builds.
fn benchmark_evm_key()
-> Result<(bip32::secp256k1::ecdsa::SigningKey, sp_core::H160), BenchmarkError> {
    let key = bip32::secp256k1::ecdsa::SigningKey::from_slice(&[7; 32])
        .map_err(|_| BenchmarkError::Stop("benchmark EVM key"))?;
    let uncompressed = key.verifying_key().to_encoded_point(false);
    let hash = sp_io::hashing::keccak_256(
        uncompressed
            .as_bytes()
            .get(1..)
            .ok_or(BenchmarkError::Stop("uncompressed EVM key"))?,
    );
    Ok((
        key,
        sp_core::H160::from_slice(hash.get(12..).ok_or(BenchmarkError::Stop("EVM address"))?),
    ))
}

fn benchmark_evm_signature(
    key: &bip32::secp256k1::ecdsa::SigningKey,
    message: &[u8],
) -> Result<[u8; 65], BenchmarkError> {
    let (signature, recovery) = key
        .sign_prehash_recoverable(&ethereum_message_hash(message))
        .map_err(|_| BenchmarkError::Stop("EVM signing"))?;
    let mut bytes = [0u8; 65];
    bytes[..64].copy_from_slice(&signature.to_bytes());
    bytes[64] = recovery.to_byte();
    Ok(bytes)
}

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
    use subtensor_pq_consensus::PqConsensusScheme as _;

    #[benchmark]
    fn migrate_with_proof() -> Result<(), BenchmarkError> {
        // An unsigned call is verified once in pre-dispatch and again in dispatch.
        // Time both operations rather than charging only the extrinsic's second verification.
        // This succinct receipt has a fixed size and is valid only for its exact address,
        // descriptor, and genesis journal. Do not replace it with a padded or mock proof.
        let journal = include_bytes!("fixtures/r0-hashed-v1-mini-secret-journal.bin");
        let address = T::AccountId::decode(&mut &journal[..32])
            .map_err(|_| BenchmarkError::Stop("fixture address"))?;
        let genesis: T::Hash = sp_core::H256::from_slice(
            journal
                .get(66..)
                .ok_or(BenchmarkError::Stop("fixture genesis"))?,
        )
        .into();
        frame_system::BlockHash::<T>::insert(BlockNumberFor::<T>::zero(), genesis);
        frame_system::Pallet::<T>::inc_providers(&address);
        EcFrozen::<T>::put(true);
        let descriptor = subtensor_hashed::Descriptor::decode(
            &mut &include_bytes!("fixtures/r0-hashed-v1-mini-secret-descriptor.bin")[..],
        )
        .map_err(|_| BenchmarkError::Stop("fixture descriptor"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-hashed-v1-mini-secret-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;

        let call = Call::<T>::migrate_with_proof {
            address: address.clone(),
            descriptor,
            proof: proof.clone(),
        };

        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(frame_system::RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }

        assert!(MigratedAccounts::<T>::contains_key(address));
        assert_eq!(MigrationsThisBlock::<T>::get(), 1);
        Ok(())
    }

    #[benchmark]
    fn migrate_with_seed_proof() -> Result<(), BenchmarkError> {
        let journal = include_bytes!("fixtures/r0-hashed-v1-ledger-journal.bin");
        let address = T::AccountId::decode(&mut &journal[..32])
            .map_err(|_| BenchmarkError::Stop("fixture address"))?;
        let genesis: T::Hash = sp_core::H256::from_slice(
            journal
                .get(66..)
                .ok_or(BenchmarkError::Stop("fixture genesis"))?,
        )
        .into();
        frame_system::BlockHash::<T>::insert(BlockNumberFor::<T>::zero(), genesis);
        frame_system::Pallet::<T>::inc_providers(&address);
        EcFrozen::<T>::put(true);
        let descriptor = subtensor_hashed::Descriptor::decode(
            &mut &include_bytes!("fixtures/r0-hashed-v1-ledger-descriptor.bin")[..],
        )
        .map_err(|_| BenchmarkError::Stop("fixture descriptor"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-hashed-v1-ledger-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;
        let call = Call::<T>::migrate_with_seed_proof {
            address: address.clone(),
            statement: SeedStatement::LedgerEd25519Bip32,
            descriptor,
            proof,
        };

        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(frame_system::RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }

        assert!(MigratedAccounts::<T>::contains_key(address));
        assert_eq!(MigrationsThisBlock::<T>::get(), 1);
        Ok(())
    }

    #[benchmark]
    fn migrate_h160_with_proof() -> Result<(), BenchmarkError> {
        let journal = include_bytes!("fixtures/r0-hashed-v1-evm-journal.bin");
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
        let mapped =
            T::h160_binding_account(address).ok_or(BenchmarkError::Stop("fixture H160 mapping"))?;
        frame_system::Pallet::<T>::inc_providers(&mapped);
        EcFrozen::<T>::put(true);
        let descriptor = subtensor_hashed::Descriptor::decode(
            &mut &include_bytes!("fixtures/r0-hashed-v1-evm-descriptor.bin")[..],
        )
        .map_err(|_| BenchmarkError::Stop("fixture descriptor"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-hashed-v1-evm-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;
        let call = Call::<T>::migrate_h160_with_proof {
            address,
            descriptor,
            proof,
        };

        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(frame_system::RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }

        assert!(MigratedH160::<T>::contains_key(address));
        assert!(MigratedAccounts::<T>::contains_key(mapped));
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

    /// SLH binding includes its complete 7,856-byte proof verification.
    #[benchmark]
    fn bind_with_slh_ec_signature() -> Result<(), BenchmarkError> {
        let account: T::AccountId = whitelisted_caller();
        let seed = derive_slh_dsa_shake_128s_seed(&[6; 32]);
        let public = subtensor_pq_consensus::SlhDsaShake128s::public_from_seed(&seed)
            .ok_or(BenchmarkError::Stop("SLH key generation"))?;
        let genesis = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero());
        let payload = (genesis, &account, SLH_BINDING_DOMAIN).encode();
        let signature = sign_slh_dsa_shake_128s(&seed, &payload, PQ_TRANSACTION_CONTEXT)
            .ok_or(BenchmarkError::Stop("SLH signing"))?;

        #[extrinsic_call]
        bind_with_ec_signature(
            RawOrigin::Signed(account.clone()),
            PqScheme::SlhDsaShake128s,
            public.to_vec().try_into().unwrap(),
            signature.to_vec().try_into().unwrap(),
        );

        assert!(PqKeyOf::<T>::contains_key(account));
        Ok(())
    }

    #[benchmark]
    fn bind_h160_with_ec_signature() -> Result<(), BenchmarkError> {
        use frame_support::traits::Currency;
        use pallet_evm::AddressMapping;
        let (key, address) = benchmark_evm_key()?;
        let backing = T::EvmAddressMapping::into_account_id(address);
        let funding = <T as pallet_evm::Config>::Currency::minimum_balance().max(1u32.into());
        <T as pallet_evm::Config>::Currency::make_free_balance_be(&backing, funding);
        let seed = [8; 32];
        let public = ml_dsa_65_public_from_seed(&seed);
        let genesis: [u8; 32] = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero())
            .as_ref()
            .try_into()
            .map_err(|_| BenchmarkError::Stop("32-byte genesis"))?;
        let message = h160_bind_message(&genesis, &address, &public);
        let signature = benchmark_evm_signature(&key, &message)?;
        let payload = h160_bind_pq_payload(&genesis, &address);
        let pq_signature = sign_ml_dsa_65(&seed, &payload, PQ_TRANSACTION_CONTEXT, &[9; 32])
            .ok_or(BenchmarkError::Stop("ML-DSA signing"))?;
        let call = Call::<T>::bind_h160_with_ec_signature {
            address,
            scheme: PqScheme::MlDsa65,
            pq_public: public.to_vec().try_into().unwrap(),
            eth_signature: signature,
            pq_signature: pq_signature.to_vec().try_into().unwrap(),
        };
        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("bind pre-dispatch");
            call.dispatch_bypass_filter(frame_system::RawOrigin::None.into())
                .expect("bind dispatch");
        }
        assert!(PqKeyOfH160::<T>::contains_key(address));
        Ok(())
    }

    #[benchmark]
    fn migrate_with_commitment() -> Result<(), BenchmarkError> {
        let journal = include_bytes!("fixtures/r0-mini-secret-commitment-journal.bin");
        let address = T::AccountId::decode(&mut &journal[..32])
            .map_err(|_| BenchmarkError::Stop("fixture address"))?;
        let genesis: T::Hash = sp_core::H256::from_slice(
            journal
                .get(66..)
                .ok_or(BenchmarkError::Stop("fixture genesis"))?,
        )
        .into();
        frame_system::BlockHash::<T>::insert(BlockNumberFor::<T>::zero(), genesis);
        frame_system::Pallet::<T>::inc_providers(&address);
        let commitment = KeyCommitment::decode(&mut &journal[33..66][..])
            .map_err(|_| BenchmarkError::Stop("fixture commitment"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-mini-secret-commitment-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;
        let call = Call::<T>::migrate_with_commitment {
            address: address.clone(),
            commitment,
            proof,
        };
        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }
        assert!(PqCommitmentOf::<T>::contains_key(address));
        Ok(())
    }

    #[benchmark]
    fn migrate_with_seed_commitment() -> Result<(), BenchmarkError> {
        let journal = include_bytes!("fixtures/r0-ledger-commitment-journal.bin");
        let address = T::AccountId::decode(&mut &journal[..32])
            .map_err(|_| BenchmarkError::Stop("fixture address"))?;
        let genesis: T::Hash = sp_core::H256::from_slice(
            journal
                .get(66..)
                .ok_or(BenchmarkError::Stop("fixture genesis"))?,
        )
        .into();
        frame_system::BlockHash::<T>::insert(BlockNumberFor::<T>::zero(), genesis);
        frame_system::Pallet::<T>::inc_providers(&address);
        let commitment = KeyCommitment::decode(&mut &journal[33..66][..])
            .map_err(|_| BenchmarkError::Stop("fixture commitment"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-ledger-commitment-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;
        let call = Call::<T>::migrate_with_seed_commitment {
            address: address.clone(),
            statement: SeedStatement::LedgerEd25519Bip32,
            commitment,
            proof,
        };
        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }
        assert!(PqCommitmentOf::<T>::contains_key(address));
        Ok(())
    }

    #[benchmark]
    fn migrate_h160_with_commitment() -> Result<(), BenchmarkError> {
        let journal = include_bytes!("fixtures/r0-evm-commitment-journal.bin");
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
        let mapped =
            T::h160_binding_account(address).ok_or(BenchmarkError::Stop("fixture H160 mapping"))?;
        frame_system::Pallet::<T>::inc_providers(&mapped);
        let commitment = KeyCommitment::decode(&mut &journal[21..54][..])
            .map_err(|_| BenchmarkError::Stop("fixture commitment"))?;
        let proof: BoundedVec<u8, T::MaxMigrationProofLen> =
            include_bytes!("fixtures/r0-evm-commitment-succinct.borsh")
                .to_vec()
                .try_into()
                .map_err(|_| BenchmarkError::Stop("fixture proof"))?;
        let call = Call::<T>::migrate_h160_with_commitment {
            address,
            commitment,
            proof,
        };
        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("fixture receipt must pass pre-dispatch");
            call.dispatch_bypass_filter(RawOrigin::None.into())
                .expect("fixture receipt must dispatch");
        }
        assert!(PqCommitmentOfH160::<T>::contains_key(address));
        Ok(())
    }

    #[benchmark]
    fn bind_with_commitment() -> Result<(), BenchmarkError> {
        let account: T::AccountId = whitelisted_caller();
        let commitment = key_commitment(KeyAlg::MlDsa65, &ml_dsa_65_public_from_seed(&[1; 32]));
        #[extrinsic_call]
        _(RawOrigin::Signed(account.clone()), commitment);
        assert!(PqCommitmentOf::<T>::contains_key(account));
        Ok(())
    }

    #[benchmark]
    fn bind_h160_with_commitment() -> Result<(), BenchmarkError> {
        use frame_support::traits::Currency;
        use pallet_evm::AddressMapping;
        let (key, address) = benchmark_evm_key()?;
        let backing = T::EvmAddressMapping::into_account_id(address);
        let funding = <T as pallet_evm::Config>::Currency::minimum_balance().max(1u32.into());
        <T as pallet_evm::Config>::Currency::make_free_balance_be(&backing, funding);
        let commitment = key_commitment(KeyAlg::MlDsa65, &ml_dsa_65_public_from_seed(&[8; 32]));
        let genesis: [u8; 32] = frame_system::BlockHash::<T>::get(BlockNumberFor::<T>::zero())
            .as_ref()
            .try_into()
            .map_err(|_| BenchmarkError::Stop("32-byte genesis"))?;
        let message = Pallet::<T>::commitment_bind_message(&genesis, &address, commitment);
        let signature = benchmark_evm_signature(&key, &message)?;
        let call = Call::<T>::bind_h160_with_commitment {
            address,
            commitment,
            eth_signature: signature,
        };
        #[block]
        {
            Pallet::<T>::pre_dispatch(&call).expect("bind pre-dispatch");
            call.dispatch_bypass_filter(RawOrigin::None.into())
                .expect("bind dispatch");
        }
        assert!(PqCommitmentOfH160::<T>::contains_key(address));
        Ok(())
    }

    #[benchmark]
    fn evm_call() -> Result<(), BenchmarkError> {
        use frame_support::traits::Currency;
        use pallet_evm::{AddressMapping, BalanceConverter, FeeCalculator};
        use sp_runtime::{Saturating, traits::UniqueSaturatedInto};

        let address = sp_core::H160::repeat_byte(0x11);
        let target = sp_core::H160::repeat_byte(0x22);
        let account = T::EvmAddressMapping::into_account_id(address);
        let max_fee = <T as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
        let native_value = <T as pallet_evm::Config>::Currency::minimum_balance();
        let gas = <T as pallet_evm::Config>::BalanceConverter::into_substrate_balance(
            pallet_evm::EvmBalance::new(max_fee.saturating_mul(25_000.into())),
        )
        .ok_or(BenchmarkError::Stop("gas balance conversion"))?
        .into_u256();
        let funding = native_value
            .saturating_add(gas.as_u64().unique_saturated_into())
            .saturating_add(<T as pallet_evm::Config>::Currency::minimum_balance())
            .max(1u32.into());
        <T as pallet_evm::Config>::Currency::make_free_balance_be(&account, funding);
        Pallet::<T>::do_bind_h160(
            address,
            PqScheme::MlDsa65,
            ml_dsa_65_public_from_seed(&[10; 32])
                .to_vec()
                .try_into()
                .unwrap(),
        )?;
        let native_value_u128: u128 = native_value.unique_saturated_into();
        let value = <T as pallet_evm::Config>::BalanceConverter::into_evm_balance(
            pallet_evm::SubstrateBalance::from(native_value_u128),
        )
        .ok_or(BenchmarkError::Stop("EVM balance conversion"))?
        .into_u256();
        #[extrinsic_call]
        _(
            RawOrigin::Signed(account),
            address,
            target,
            Vec::new(),
            value,
            25_000,
            max_fee,
            None,
            Vec::new(),
        );

        let target_value: u128 = <T as pallet_evm::Config>::Currency::free_balance(
            &T::EvmAddressMapping::into_account_id(target),
        )
        .unique_saturated_into();
        assert_eq!(target_value, native_value_u128);
        Ok(())
    }

    #[benchmark]
    fn evm_create() -> Result<(), BenchmarkError> {
        use frame_support::traits::Currency;
        use pallet_evm::{AddressMapping, BalanceConverter, FeeCalculator};
        use sp_runtime::{Saturating, traits::UniqueSaturatedInto};

        let address = sp_core::H160::repeat_byte(0x12);
        let account = T::EvmAddressMapping::into_account_id(address);
        let max_fee = <T as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
        let gas = <T as pallet_evm::Config>::BalanceConverter::into_substrate_balance(
            pallet_evm::EvmBalance::new(max_fee.saturating_mul(100_000.into())),
        )
        .ok_or(BenchmarkError::Stop("gas balance conversion"))?
        .into_u256();
        let funding = <T as pallet_evm::Config>::Currency::minimum_balance()
            .saturating_add(gas.as_u64().unique_saturated_into())
            .max(1u32.into());
        <T as pallet_evm::Config>::Currency::make_free_balance_be(&account, funding);
        pallet_evm::DisableWhitelistCheck::<T>::put(true);
        Pallet::<T>::do_bind_h160(
            address,
            PqScheme::MlDsa65,
            ml_dsa_65_public_from_seed(&[11; 32])
                .to_vec()
                .try_into()
                .unwrap(),
        )?;
        // Minimal initcode: PUSH1 0x01 PUSH1 0x00 MSTORE8 PUSH1 0x01 PUSH1 0x00 RETURN
        let init = alloc::vec![0x60, 0x01, 0x60, 0x00, 0x53, 0x60, 0x01, 0x60, 0x00, 0xf3];
        #[extrinsic_call]
        _(
            RawOrigin::Signed(account),
            address,
            init,
            sp_core::U256::zero(),
            100_000,
            max_fee,
            None,
            Vec::new(),
        );
        Ok(())
    }

    #[benchmark]
    fn evm_create2() -> Result<(), BenchmarkError> {
        use frame_support::traits::Currency;
        use pallet_evm::{AddressMapping, BalanceConverter, FeeCalculator};
        use sp_runtime::{Saturating, traits::UniqueSaturatedInto};

        let address = sp_core::H160::repeat_byte(0x13);
        let account = T::EvmAddressMapping::into_account_id(address);
        let max_fee = <T as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
        let gas = <T as pallet_evm::Config>::BalanceConverter::into_substrate_balance(
            pallet_evm::EvmBalance::new(max_fee.saturating_mul(100_000.into())),
        )
        .ok_or(BenchmarkError::Stop("gas balance conversion"))?
        .into_u256();
        let funding = <T as pallet_evm::Config>::Currency::minimum_balance()
            .saturating_add(gas.as_u64().unique_saturated_into())
            .max(1u32.into());
        <T as pallet_evm::Config>::Currency::make_free_balance_be(&account, funding);
        pallet_evm::DisableWhitelistCheck::<T>::put(true);
        Pallet::<T>::do_bind_h160(
            address,
            PqScheme::MlDsa65,
            ml_dsa_65_public_from_seed(&[12; 32])
                .to_vec()
                .try_into()
                .unwrap(),
        )?;
        let init = alloc::vec![0x60, 0x01, 0x60, 0x00, 0x53, 0x60, 0x01, 0x60, 0x00, 0xf3];
        #[extrinsic_call]
        _(
            RawOrigin::Signed(account),
            address,
            init,
            sp_core::H256::repeat_byte(0x42),
            sp_core::U256::zero(),
            100_000,
            max_fee,
            None,
            Vec::new(),
        );
        Ok(())
    }

    #[benchmark]
    fn set_ec_frozen() -> Result<(), BenchmarkError> {
        T::BindGuard::setup_freeze_benchmark()?;
        #[extrinsic_call]
        _(RawOrigin::Root, true);

        assert!(EcFrozen::<T>::get());
        Ok(())
    }

    #[benchmark]
    fn governance_recover() -> Result<(), BenchmarkError> {
        use pallet_evm::AddressMapping;
        let address = sp_core::H160::repeat_byte(0x77);
        let account = T::EvmAddressMapping::into_account_id(address);
        let prior_h160 = sp_core::H160::repeat_byte(0x78);
        let prior = KeyCommitment {
            alg: KeyAlg::P384Rolling,
            hash: sp_core::H256::repeat_byte(0x11),
        };
        // Worst-case H160 recovery path: clear EIP-7702 delegation, purge cross-linked
        // commitments, validate a full 1,952-byte ML-DSA-65 key, increment sufficients,
        // and write both PqKeyOf and PqKeyOfH160.
        let mut delegation = alloc::vec![0xef, 0x01, 0x00];
        delegation.extend_from_slice(&[0x55; 20]);
        pallet_evm::AccountCodes::<T>::insert(address, delegation);
        pallet_evm::AccountCodesMetadata::<T>::insert(
            address,
            pallet_evm::CodeMetadata::from_code(&[0xef, 0x01, 0x00]),
        );
        PqCommitmentOf::<T>::insert(&account, prior);
        PqCommitmentOfH160::<T>::insert(address, prior);
        PqCommitmentOfH160::<T>::insert(prior_h160, prior);
        PqCommitmentAccountOfH160::<T>::insert(address, &account);
        PqCommitmentAccountOfH160::<T>::insert(prior_h160, &account);
        PqCommitmentH160OfAccount::<T>::insert(&account, prior_h160);

        let public = ml_dsa_65_public_from_seed(&[0x79; 32]);
        let bounded: BoundedVec<u8, T::MaxPqPublicKeyLen> = public
            .to_vec()
            .try_into()
            .map_err(|_| BenchmarkError::Stop("ML-DSA public key"))?;

        #[extrinsic_call]
        _(
            RawOrigin::Root,
            RecoveryTarget::H160(address),
            PqScheme::MlDsa65,
            bounded.clone(),
        );

        let stored_native = PqKeyOf::<T>::get(&account).expect("native PQ binding must exist");
        assert_eq!(stored_native.scheme, PqScheme::MlDsa65);
        assert_eq!(stored_native.public.as_slice(), bounded.as_slice());
        let stored_h160 = PqKeyOfH160::<T>::get(address).expect("H160 PQ binding must exist");
        assert_eq!(stored_h160.scheme, PqScheme::MlDsa65);
        assert_eq!(stored_h160.public.as_slice(), bounded.as_slice());
        assert!(!pallet_evm::AccountCodes::<T>::contains_key(address));
        assert!(!PqCommitmentOf::<T>::contains_key(&account));
        assert!(!PqCommitmentOfH160::<T>::contains_key(address));
        assert!(!PqCommitmentOfH160::<T>::contains_key(prior_h160));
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

    /// Full valid SLH-DSA-SHAKE-128s verification, including the bound-key read.
    #[benchmark]
    fn slh_dsa_shake_128s_signature_verify(n: Linear<0, 10485760>) -> Result<(), BenchmarkError> {
        let account: T::AccountId = whitelisted_caller();
        let seed = derive_slh_dsa_shake_128s_seed(&[5; 32]);
        let public = subtensor_pq_consensus::SlhDsaShake128s::public_from_seed(&seed)
            .ok_or(BenchmarkError::Stop("SLH key generation"))?;
        PqKeyOf::<T>::insert(
            &account,
            BoundPqKey {
                scheme: PqScheme::SlhDsaShake128s,
                public: public.try_into().unwrap(),
            },
        );
        let payload = alloc::vec![0; n as usize];
        let signature = sign_slh_dsa_shake_128s(&seed, &payload, PQ_TRANSACTION_CONTEXT)
            .ok_or(BenchmarkError::Stop("SLH signing"))?;

        #[block]
        {
            assert!(Pallet::<T>::verify_account_signature(
                &account,
                PqScheme::SlhDsaShake128s,
                &signature,
                &payload,
            ));
        }
        Ok(())
    }

    #[benchmark]
    fn p384_signature_verify() -> Result<(), BenchmarkError> {
        let account: T::AccountId = whitelisted_caller();
        let seed = [3; 32];
        let secret = derive_p384_scalar(&seed, 0).ok_or(BenchmarkError::Stop("P-384 scalar"))?;
        let public = p384_public_from_scalar(&secret);
        PqCommitmentOf::<T>::insert(&account, key_commitment(KeyAlg::P384Rolling, &public));
        let next = sp_core::H256([7; 32]);
        let payload = alloc::vec![0; 128];
        let signature = sign_p384_rolling(&secret, &payload, &next)
            .ok_or(BenchmarkError::Stop("P-384 signing"))?;
        #[block]
        {
            assert!(Pallet::<T>::verify_p384_signature(
                &account, &public, &signature, &payload, next,
            ));
        }
        Ok(())
    }

    #[benchmark]
    fn reveal_ml_dsa_commitment() -> Result<(), BenchmarkError> {
        let account: T::AccountId = whitelisted_caller();
        let seed = [3; 32];
        let public = ml_dsa_65_public_from_seed(&seed);
        PqCommitmentOf::<T>::insert(&account, key_commitment(KeyAlg::MlDsa65, &public));
        let payload = alloc::vec![0; 128];
        let signature = sign_ml_dsa_65(&seed, &payload, PQ_TRANSACTION_CONTEXT, &[4; 32])
            .ok_or(BenchmarkError::Stop("ML-DSA signing"))?;
        let public = public.to_vec();
        let signature = signature.to_vec();
        #[block]
        {
            assert!(Pallet::<T>::verify_reveal_signature(
                &account, &public, &signature, &payload,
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

    #[cfg(test)]
    impl_benchmark_test_suite!(
        Pallet,
        crate::benchmark_mock::new_test_ext(),
        crate::benchmark_mock::Test
    );
}
