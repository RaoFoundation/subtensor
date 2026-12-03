#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use super::*;
use frame_support::{
    assert_ok,
    traits::{Currency, Hooks},
};
use sp_core::{Pair, sr25519};
use sp_runtime::{DigestItem, generic::Era, traits::TransactionExtension};
use subtensor_hashed::{Descriptor as HashedV1Descriptor, Scheme as HashedV1Scheme, falcon, mldsa};
use subtensor_pq_consensus::{
    ConsensusKeyProfile, ConsensusRole, PQ_AURA_ENGINE_ID,
    signing::{
        build_aura_pre_digest, derive_aura_authority_input, derive_descriptor,
        derive_grandpa_authority_input, sign_pop,
    },
};

fn test_ext() -> sp_io::TestExternalities {
    let mut ext = sp_io::TestExternalities::default();
    ext.execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0, H256::zero());
        System::set_block_number(1);
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        hashed_auth::TestVerificationWeight::set(Weight::from_parts(10_000_000, 0));
    });
    ext
}

fn tx_extra(nonce: u32) -> TxExtension {
    (
        (
            check_nonzero_sender::CheckNonZeroSender::new(),
            frame_system::CheckSpecVersion::new(),
            frame_system::CheckTxVersion::new(),
            frame_system::CheckGenesis::new(),
            check_mortality::CheckMortality::from(Era::Immortal),
            check_nonce::CheckNonce::from(nonce),
            frame_system::CheckWeight::new(),
        ),
        (
            transaction_payment_wrapper::ChargeTransactionPaymentWrapper::new(TaoBalance::new(0)),
            sudo_wrapper::SudoTransactionExtension::new(),
            pallet_shield::CheckShieldedTxValidity::new(),
            pallet_subtensor::SubtensorTransactionExtension::new(),
            pallet_drand::drand_priority::DrandPriority::new(),
        ),
        frame_metadata_hash_extension::CheckMetadataHash::new(false),
    )
}

fn fund_account(who: &AccountId) {
    let _ = Balances::make_free_balance_be(who, TaoBalance::new(1_000_000_000_000_000));
}

#[test]
fn quantum_and_rotating_wallets_can_control_and_rotate_validator_consensus_keys() {
    test_ext().execute_with(|| {
        let sponsor_pair = sr25519::Pair::from_seed(&[70u8; 32]);
        let sponsor = AccountId::from(sponsor_pair.public());
        fund_account(&sponsor);

        // 1) Rotating quantum ML-DSA-65 wallet controller (profile 4).
        let mldsa_seed0 = [21u8; 32];
        let mldsa_seed1 = [22u8; 32];
        let mldsa_pk0 = mldsa::public_key_from_seed(&mldsa_seed0).unwrap();
        let mldsa_desc = mldsa::Descriptor {
            version: mldsa::VERSION,
            algorithm: mldsa::ALGORITHM,
            initial_commitment: mldsa::commitment(&mldsa_pk0),
        };
        let mldsa_controller = AccountId::new(mldsa::account_id(&mldsa_desc));
        assert_ok!(HashedAccounts::register(
            RuntimeOrigin::signed(sponsor.clone()),
            mldsa_desc.into(),
        ));
        fund_account(&mldsa_controller);

        // 2) Fixed quantum Falcon-1024 wallet controller (profile 9, stateless / no registration).
        let mut falcon_seed = [31u8; 32];
        let mut falcon_desc = None;
        for attempt in 0u32..256 {
            let mut candidate = [31u8; 32];
            candidate[..4].copy_from_slice(&attempt.to_le_bytes());
            let pk =
                falcon::public_key_from_seed(falcon::FIXED_ALGORITHM_1024, &candidate).unwrap();
            let desc = mldsa::Descriptor {
                version: falcon::VERSION,
                algorithm: falcon::FIXED_ALGORITHM_1024,
                initial_commitment: falcon::commitment(falcon::FIXED_ALGORITHM_1024, &pk).unwrap(),
            };
            let acct = mldsa::account_id(&desc);
            if mldsa::rejects_legacy_public_keys(&acct) {
                falcon_seed = candidate;
                falcon_desc = Some((desc, pk, AccountId::new(acct)));
                break;
            }
        }
        let (falcon_desc, falcon_pk, falcon_controller) = falcon_desc.unwrap();
        fund_account(&falcon_controller);

        // 3) Rotating classical Sr25519 wallet controller (profile 1).
        let rot_sr_pair0 = sr25519::Pair::from_seed(&[41u8; 32]);
        let rot_sr_pair1 = sr25519::Pair::from_seed(&[42u8; 32]);
        let rot_sr_desc = HashedV1Descriptor {
            version: 1,
            scheme: HashedV1Scheme::Sr25519,
            initial_commitment: subtensor_hashed::key_commitment(
                HashedV1Scheme::Sr25519,
                &rot_sr_pair0.public().0,
            ),
        };
        let rot_sr_controller = AccountId::new(subtensor_hashed::account_id(&rot_sr_desc));
        let reg_call = RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register {
            descriptor: rot_sr_desc.into(),
        });
        let reg_extra = tx_extra(System::account_nonce(&sponsor));
        let reg_sig = Signature::Sr25519(
            SignedPayload::new(reg_call.clone(), reg_extra.clone())
                .unwrap()
                .using_encoded(|m| sponsor_pair.sign(m)),
        );
        let reg_xt =
            UncheckedExtrinsic::new_signed(reg_call, sponsor.clone().into(), reg_sig, reg_extra);
        assert_eq!(Executive::apply_extrinsic(reg_xt), Ok(Ok(())));
        fund_account(&rot_sr_controller);

        // Register chain validator keys:
        // - Aura validator initially using RotatingSr25519 (controlled by Fixed Falcon-1024 wallet)
        // - GRANDPA validator 1 using RotatingMlDsa65 (controlled by Rotating ML-DSA-65 wallet)
        // - GRANDPA validator 2 using RotatingEd25519 (controlled by Rotating Sr25519 wallet)
        let aura_seed_v1 = [1u8; 32];
        let aura_input =
            derive_aura_authority_input(&aura_seed_v1, ConsensusKeyProfile::RotatingSr25519)
                .unwrap();
        let aura_id_v1 = aura_input.descriptor.authority_id();

        let gp_seed1 = [2u8; 32];
        let gp_input1 =
            derive_grandpa_authority_input(&gp_seed1, ConsensusKeyProfile::RotatingMlDsa65, 1)
                .unwrap();
        let gp_id1 = gp_input1.descriptor.authority_id();

        let gp_seed2 = [3u8; 32];
        let gp_input2 =
            derive_grandpa_authority_input(&gp_seed2, ConsensusKeyProfile::RotatingEd25519, 1)
                .unwrap();
        let gp_id2 = gp_input2.descriptor.authority_id();

        assert_ok!(PqConsensus::set_pq_aura_authorities(
            RuntimeOrigin::root(),
            BoundedVec::try_from(vec![aura_input]).unwrap(),
            true,
        ));
        assert_ok!(PqConsensus::schedule_pq_grandpa_change(
            RuntimeOrigin::root(),
            BoundedVec::try_from(vec![gp_input1, gp_input2]).unwrap(),
            0,
            true,
        ));
        <PqConsensus as OnFinalize<_>>::on_finalize(1);
        assert!(PqConsensus::is_pq_grandpa_active());
        assert_eq!(PqConsensus::grandpa_set_id(), 1);

        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            gp_id1,
            mldsa_controller.clone(),
        ));
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            aura_id_v1,
            falcon_controller.clone(),
        ));
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            gp_id2,
            rot_sr_controller.clone(),
        ));

        // Action A: Rotating ML-DSA-65 wallet signs an extrinsic to advance GRANDPA validator 1
        // from generation 0 -> generation 1.
        let pop_gp1_gen1 = sign_pop(
            &gp_seed1,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            &[9u8; 32],
        )
        .unwrap();
        let call_a =
            RuntimeCall::PqConsensus(pallet_pq_consensus::Call::advance_grandpa_key_generation {
                authority_id: gp_id1,
                pop: pop_gp1_gen1,
            });
        let extra_a = tx_extra(System::account_nonce(&mldsa_controller));
        let header_a = mldsa::Header {
            account: *mldsa_controller.as_ref(),
            version: mldsa::VERSION,
            algorithm: mldsa_desc.algorithm,
            generation: 0,
            public_key: mldsa_pk0,
            next_commitment: mldsa::commitment(&mldsa::public_key_from_seed(&mldsa_seed1).unwrap()),
        };
        let payload_a = (&call_a, &extra_a, extra_a.implicit().unwrap()).encode();
        let proof_a = header_a.sign(&mldsa_seed0, &payload_a, &[0u8; 32]).unwrap();
        let xt_a = UncheckedExtrinsic::new_signed(
            call_a,
            Address::Raw(proof_a.encode()),
            Signature::Ed25519(sp_core::ed25519::Signature::from_raw(
                mldsa::CARRIER_SIGNATURE,
            )),
            extra_a,
        );
        assert_eq!(Executive::apply_extrinsic(xt_a), Ok(Ok(())));
        <PqConsensus as OnFinalize<_>>::on_finalize(1);
        assert_eq!(PqConsensus::grandpa_set_id(), 2);
        assert_eq!(
            pallet_pq_consensus::GrandpaRecords::<Runtime>::get(gp_id1)
                .unwrap()
                .generation,
            1
        );

        // Action B: Fixed Falcon-1024 wallet rotates its Aura validator from RotatingSr25519
        // to RotatingFalcon1024.
        let aura_seed_v2 = [11u8; 32];
        let aura_desc_v2 = derive_descriptor(
            &aura_seed_v2,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingFalcon1024,
        )
        .unwrap();
        let aura_pop_v2 = sign_pop(
            &aura_seed_v2,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
            &[8u8; 32],
        )
        .unwrap();
        let call_b =
            RuntimeCall::PqConsensus(pallet_pq_consensus::Call::rotate_controller_consensus_key {
                role: ConsensusRole::Aura,
                old_authority_id: aura_id_v1,
                new_descriptor: aura_desc_v2,
                pop: aura_pop_v2,
            });
        let extra_b = tx_extra(System::account_nonce(&falcon_controller));
        let header_b = falcon::Header {
            account: *falcon_controller.as_ref(),
            version: falcon::VERSION,
            algorithm: falcon::FIXED_ALGORITHM_1024,
            generation: 0,
            public_key: falcon_pk,
            next_commitment: falcon_desc.initial_commitment,
        };
        let payload_b = (&call_b, &extra_b, extra_b.implicit().unwrap()).encode();
        let proof_b = header_b.sign(&falcon_seed, &payload_b, &[1u8; 32]).unwrap();
        let xt_b = UncheckedExtrinsic::new_signed(
            call_b,
            Address::Raw(proof_b.encode()),
            Signature::Ed25519(sp_core::ed25519::Signature::from_raw(
                mldsa::CARRIER_SIGNATURE,
            )),
            extra_b,
        );
        assert_eq!(Executive::apply_extrinsic(xt_b), Ok(Ok(())));
        let aura_id_v2 = aura_desc_v2.authority_id();
        assert_eq!(
            PqConsensus::aura_record(aura_id_v2)
                .unwrap()
                .descriptor
                .profile,
            ConsensusKeyProfile::RotatingFalcon1024
        );

        // Action C: Rotating classical Sr25519 wallet rotates GRANDPA validator 2 from
        // RotatingEd25519 to FixedMlDsa65.
        let gp_seed2_v2 = [13u8; 32];
        let gp_desc2_v2 = derive_descriptor(
            &gp_seed2_v2,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap();
        let gp_pop2_v2 = sign_pop(
            &gp_seed2_v2,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            &[7u8; 32],
        )
        .unwrap();
        let call_c =
            RuntimeCall::PqConsensus(pallet_pq_consensus::Call::rotate_controller_consensus_key {
                role: ConsensusRole::Grandpa,
                old_authority_id: gp_id2,
                new_descriptor: gp_desc2_v2,
                pop: gp_pop2_v2,
            });
        let extra_c = tx_extra(System::account_nonce(&rot_sr_controller));
        let next_sr_comm =
            subtensor_hashed::key_commitment(HashedV1Scheme::Sr25519, &rot_sr_pair1.public().0);
        let v1_addr = subtensor_hashed::SignerAddress {
            account: *rot_sr_controller.as_ref(),
            version: 1,
            scheme: HashedV1Scheme::Sr25519,
            generation: 0,
            public_key: rot_sr_pair0.public().0,
            next_commitment: next_sr_comm,
        };
        let v1_sig = Signature::Sr25519(
            rot_sr_pair0
                .sign(&hashed_extrinsic::signing_hash(&v1_addr, &call_c, &extra_c).unwrap()),
        );
        let xt_c =
            UncheckedExtrinsic::new_signed(call_c, Address::Raw(v1_addr.encode()), v1_sig, extra_c);
        assert_eq!(Executive::apply_extrinsic(xt_c), Ok(Ok(())));
        <PqConsensus as OnFinalize<_>>::on_finalize(1);
        assert_eq!(PqConsensus::grandpa_set_id(), 3);
        let gp_id2_v2 = gp_desc2_v2.authority_id();
        assert_eq!(
            pallet_pq_consensus::GrandpaRecords::<Runtime>::get(gp_id2_v2)
                .unwrap()
                .descriptor
                .profile,
            ConsensusKeyProfile::FixedMlDsa65
        );
    });
}

#[test]
fn pq_aura_preserves_mev_shield_author_lookup_fee_controller_and_timestamp_hook() {
    test_ext().execute_with(|| {
        let seed_a = [51u8; 32];
        let seed_b = [52u8; 32];
        let auth_a =
            derive_aura_authority_input(&seed_a, ConsensusKeyProfile::FixedMlDsa65).unwrap();
        let auth_b =
            derive_aura_authority_input(&seed_b, ConsensusKeyProfile::RotatingFalcon1024).unwrap();
        let id_a = auth_a.descriptor.authority_id();
        let id_b = auth_b.descriptor.authority_id();

        assert_ok!(PqConsensus::set_pq_aura_authorities(
            RuntimeOrigin::root(),
            BoundedVec::try_from(vec![auth_a, auth_b]).unwrap(),
            true,
        ));
        let controller_b = AccountId::new([99u8; 32]);
        assert_ok!(PqConsensus::set_validator_controller(
            RuntimeOrigin::root(),
            id_b,
            controller_b.clone(),
        ));

        // Slot 3 -> author index 3 % 2 = 1 -> auth_b (RotatingFalcon1024).
        let pre =
            build_aura_pre_digest(&seed_b, ConsensusKeyProfile::RotatingFalcon1024, 0, 3).unwrap();
        let digest = sp_runtime::Digest {
            logs: vec![DigestItem::PreRuntime(PQ_AURA_ENGINE_ID, pre.encode())],
        };
        System::initialize(&2, &H256::zero(), &digest);
        PqConsensus::on_initialize(2);

        // `pallet-shield` ML-KEM-768 FindAuraAuthors resolves seamlessly.
        assert_eq!(
            <FindAuraAuthors as pallet_shield::FindAuthors<Runtime>>::find_current_author(),
            Some(AuraId::from(sp_core::sr25519::Public::from_raw(id_b)))
        );
        // slot 3 + 2 = 5 -> index 5 % 2 = 1 -> id_b.
        assert_eq!(
            <FindAuraAuthors as pallet_shield::FindAuthors<Runtime>>::find_next_next_author(),
            Some(AuraId::from(sp_core::sr25519::Public::from_raw(id_b)))
        );
        // Fee author resolves to the registered spendable controller wallet.
        assert_eq!(
            BlockAuthorFromAura::<Aura>::get_block_author(),
            Some(controller_b)
        );
        // EVM coinbase resolves cleanly without legacy Aura authorities.
        let evm_author = <FindAuthorTruncated<Aura> as FindAuthor<H160>>::find_author(
            digest.logs().iter().filter_map(|d| d.as_pre_runtime()),
        );
        assert_eq!(evm_author, Some(H160::from_slice(&id_b[4..24])));

        // CombinedTimestampHandler routes cleanly to PqConsensus without touching legacy Aura.
        <CombinedTimestampHandler as OnTimestampSet<u64>>::on_timestamp_set(3 * SLOT_DURATION);
        // Rotating Aura validator advanced from generation 0 -> 1 inside on_initialize.
        assert_eq!(PqConsensus::aura_record(id_b).unwrap().generation, 1);
        // Unused fixed authority stays at generation 0.
        assert_eq!(PqConsensus::aura_record(id_a).unwrap().generation, 0);
    });
}

#[test]
fn restricted_proxies_cannot_dispatch_pq_consensus_calls() {
    use subtensor_runtime_common::ProxyType;

    let dummy_call =
        RuntimeCall::PqConsensus(pallet_pq_consensus::Call::set_validator_controller {
            authority_id: [1u8; 32],
            controller: AccountId::new([2u8; 32]),
        });
    for proxy_type in [
        ProxyType::NonTransfer,
        ProxyType::NonFungible,
        ProxyType::NonCritical,
        ProxyType::Owner,
        ProxyType::Staking,
        ProxyType::Transfer,
        ProxyType::Validate,
        ProxyType::Weights,
    ] {
        assert!(
            !proxy_type.filter(&dummy_call),
            "{proxy_type:?} must deny PqConsensus calls"
        );
    }
    assert!(ProxyType::Any.filter(&dummy_call));
}
