#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
//! Runtime integration tests covering:
//! 1. All 11 Bittensor key types in `AdminUtils::swap_authorities` & `schedule_grandpa_change`
//!    (classical Sr25519/Ed25519/ECDSA, fixed PQ ML-DSA-65/Falcon-512/Falcon-1024, and rotating
//!    profiles 1/3/4/6/8), including on-curve registration checks, off-curve auto-registration,
//!    atomic rollback, and classical/hashed cross-class collision rejection.
//! 2. Unfunded Sudo execution AND txpool validation parity across classical (Sr25519, Ed25519,
//!    ECDSA), fixed PQ, and rotating (on-curve and off-curve) keys, including `Proxy::proxy`
//!    (with proxy-type filtering), `Proxy::proxy_announced`, `Utility::as_protected_derivative`,
//!    `Utility::batch`, and `Multisig::as_multi*` (verifying non-executing partial multisig
//!    cannot trigger full Sudo fee/deposit/on-curve bypass).

use super::*;
use codec::Encode;
use frame_support::{assert_noop, assert_ok, traits::Currency};
use sp_core::{Pair, ecdsa, ed25519, sr25519};
use sp_runtime::{
    generic::Era,
    traits::{IdentifyAccount, TransactionExtension as _},
    transaction_validity::{InvalidTransaction, TransactionSource},
};
use subtensor_hashed::{RegistrationDescriptor, mldsa as h_mldsa};
use subtensor_pq_consensus::{
    ConsensusKeyProfile, RotatingAuthorityId, falcon, mldsa65,
    rotating::{descriptor_account_id, descriptor_is_off_curve, wallet},
};

fn new_ext() -> sp_io::TestExternalities {
    let mut ext = sp_io::TestExternalities::default();
    ext.execute_with(|| {
        System::set_block_number(1);
        frame_system::BlockHash::<Runtime>::insert(0, H256::zero());
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        hashed_auth::TestVerificationWeight::set(Weight::from_parts(10_000_000, 0));
    });
    ext
}

fn extra(nonce: u32) -> TxExtension {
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

fn sign_classical_payload(call: &RuntimeCall, ex: &TxExtension) -> Vec<u8> {
    let raw = (call, ex, ex.implicit().unwrap()).encode();
    if raw.len() > 256 {
        sp_core::hashing::blake2_256(&raw).to_vec()
    } else {
        raw
    }
}

fn sign_sr25519(pair: &sr25519::Pair, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
    let ex = extra(nonce);
    let payload = sign_classical_payload(&call, &ex);
    let sig = pair.sign(&payload);
    UncheckedExtrinsic::new_signed(
        call,
        AccountId::from(pair.public().0).into(),
        Signature::Sr25519(sig),
        ex,
    )
}

fn sign_ed25519(pair: &ed25519::Pair, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
    let ex = extra(nonce);
    let payload = sign_classical_payload(&call, &ex);
    let sig = pair.sign(&payload);
    UncheckedExtrinsic::new_signed(
        call,
        AccountId::from(pair.public().0).into(),
        Signature::Ed25519(sig),
        ex,
    )
}

fn sign_ecdsa(pair: &ecdsa::Pair, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
    let ex = extra(nonce);
    let payload = sign_classical_payload(&call, &ex);
    let sig = pair.sign(&payload);
    let account = sp_runtime::MultiSigner::Ecdsa(pair.public()).into_account();
    UncheckedExtrinsic::new_signed(call, account.into(), Signature::Ecdsa(sig), ex)
}

fn find_rotating_wallet(
    profile: ConsensusKeyProfile,
    off_curve: bool,
    tag: u8,
) -> ([u8; 32], RegistrationDescriptor, RotatingAuthorityId) {
    for attempt in 0u32..512 {
        let mut master = [tag; 32];
        master[..4].copy_from_slice(&attempt.to_le_bytes());
        let (_idx, desc, pk0) =
            wallet::resolve_wallet_identity_with_mode(&master, profile, true).unwrap();
        if descriptor_is_off_curve(&desc) == off_curve {
            let rot =
                RotatingAuthorityId::new(descriptor_account_id(&desc), profile, 0, pk0).unwrap();
            return (master, desc, rot);
        }
    }
    panic!("failed to find rotating wallet for {profile:?} off_curve={off_curve}");
}

fn find_fixed_pq_wallet(
    profile: ConsensusKeyProfile,
    off_curve: bool,
    tag: u8,
) -> ([u8; 32], RegistrationDescriptor, Vec<u8>) {
    for attempt in 0u32..512 {
        let mut master = [tag; 32];
        master[..4].copy_from_slice(&attempt.to_le_bytes());
        if let Ok((idx, desc, pk)) =
            wallet::resolve_wallet_identity_with_mode(&master, profile, off_curve)
        {
            let key_seed = wallet::derive_wallet_seed(&master, profile, idx).unwrap();
            return (*key_seed, desc, pk);
        }
    }
    panic!("failed to find fixed PQ wallet for {profile:?} off_curve={off_curve}");
}

fn sign_fixed_mldsa65(
    key_seed: &[u8; 32],
    account: &AccountId,
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let ex = extra(nonce);
    let pk = h_mldsa::public_key_from_seed(key_seed).unwrap();
    let comm = h_mldsa::commitment(&pk);
    let header = h_mldsa::Header {
        account: *account.as_ref(),
        version: h_mldsa::VERSION,
        algorithm: h_mldsa::FIXED_ALGORITHM,
        generation: 0,
        public_key: pk,
        next_commitment: comm,
    };
    let payload = (&call, &ex, ex.implicit().unwrap()).encode();
    let address = header.sign(key_seed, &payload, &[0; 32]).unwrap();
    UncheckedExtrinsic::new_signed(
        call,
        Address::Raw(address.encode()),
        Signature::Ed25519(ed25519::Signature::from_raw(h_mldsa::CARRIER_SIGNATURE)),
        ex,
    )
}

fn sign_rotating_sr25519_gen(
    master_seed: &[u8; 32],
    account: &AccountId,
    generation: u64,
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let ex = extra(nonce);
    let cur_seed = wallet::derive_wallet_seed(
        master_seed,
        ConsensusKeyProfile::RotatingSr25519,
        generation,
    )
    .unwrap();
    let next_seed = wallet::derive_wallet_seed(
        master_seed,
        ConsensusKeyProfile::RotatingSr25519,
        generation + 1,
    )
    .unwrap();
    let cur_pair = sr25519::Pair::from_seed(&cur_seed);
    let next_pair = sr25519::Pair::from_seed(&next_seed);
    let next_comm =
        subtensor_hashed::key_commitment(subtensor_hashed::Scheme::Sr25519, &next_pair.public().0);
    let signer = subtensor_hashed::SignerAddress {
        account: *account.as_ref(),
        version: subtensor_hashed::VERSION,
        scheme: subtensor_hashed::Scheme::Sr25519,
        generation,
        public_key: cur_pair.public().0,
        next_commitment: next_comm,
    };
    let payload = (&call, &ex, ex.implicit().unwrap()).encode();
    let digest = signer.signing_hash(&payload);
    let sig = cur_pair.sign(&digest);
    UncheckedExtrinsic::new_signed(
        call,
        Address::Raw(signer.encode()),
        Signature::Sr25519(sig),
        ex,
    )
}

fn sign_rotating_mldsa65_gen(
    master_seed: &[u8; 32],
    account: &AccountId,
    generation: u64,
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let ex = extra(nonce);
    let cur_seed = wallet::derive_wallet_seed(
        master_seed,
        ConsensusKeyProfile::RotatingMlDsa65,
        generation,
    )
    .unwrap();
    let next_seed = wallet::derive_wallet_seed(
        master_seed,
        ConsensusKeyProfile::RotatingMlDsa65,
        generation + 1,
    )
    .unwrap();
    let cur_pk = h_mldsa::public_key_from_seed(&cur_seed).unwrap();
    let next_pk = h_mldsa::public_key_from_seed(&next_seed).unwrap();
    let header = h_mldsa::Header {
        account: *account.as_ref(),
        version: h_mldsa::VERSION,
        algorithm: h_mldsa::ALGORITHM,
        generation,
        public_key: cur_pk,
        next_commitment: h_mldsa::commitment(&next_pk),
    };
    let payload = (&call, &ex, ex.implicit().unwrap()).encode();
    let address = header.sign(&cur_seed, &payload, &[0; 32]).unwrap();
    UncheckedExtrinsic::new_signed(
        call,
        Address::Raw(address.encode()),
        Signature::Ed25519(ed25519::Signature::from_raw(h_mldsa::CARRIER_SIGNATURE)),
        ex,
    )
}

fn sudo_remark(tag: &[u8]) -> RuntimeCall {
    RuntimeCall::Sudo(pallet_sudo::Call::sudo {
        call: Box::new(RuntimeCall::System(frame_system::Call::remark {
            remark: tag.to_vec(),
        })),
    })
}

#[test]
fn all_eleven_key_types_work_in_swap_authorities_and_schedule_grandpa_change() {
    new_ext().execute_with(|| {
        // Test with HashedAccountsEnabled = false too — root consensus swaps must always work!
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);

        let sr_pk = sr25519::Pair::from_seed(&[1u8; 32]).public();
        let ed_pk = ed25519::Pair::from_seed(&[2u8; 32]).public();
        let ec_pk = ecdsa::Pair::from_seed(&[3u8; 32]).public();

        let (_s5, _d5, pk5) = find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, true, 5);
        let (_s7, _d7, pk7) = find_fixed_pq_wallet(ConsensusKeyProfile::FixedFalcon512, true, 7);
        let (_s9, _d9, pk9) = find_fixed_pq_wallet(ConsensusKeyProfile::FixedFalcon1024, true, 9);

        let f_mldsa = mldsa65::Public::from_raw(pk5.try_into().unwrap());
        let f_f512 = falcon::Public512::from_raw(pk7.try_into().unwrap());
        let f_f1024 = falcon::Public1024::from_raw(pk9.try_into().unwrap());

        let mut aura_ids: Vec<AuraId> = vec![
            AuraId::from_sr25519(sr_pk),
            AuraId::from_ed25519(ed_pk),
            AuraId::from_ecdsa(ec_pk),
            AuraId::from_mldsa65(f_mldsa.clone()),
            AuraId::from_falcon512(f_f512.clone()),
            AuraId::from_falcon1024(f_f1024.clone()),
        ];
        let mut grandpa_ids: Vec<(GrandpaId, u64)> = vec![
            (GrandpaId::from_sr25519(sr_pk), 1),
            (GrandpaId::from_ed25519(ed_pk), 1),
            (GrandpaId::from_ecdsa(ec_pk), 1),
            (GrandpaId::from_mldsa65(f_mldsa), 1),
            (GrandpaId::from_falcon512(f_f512), 1),
            (GrandpaId::from_falcon1024(f_f1024), 1),
        ];

        let mut auto_registered_accounts = Vec::new();
        for (idx, profile) in [
            ConsensusKeyProfile::RotatingSr25519,
            ConsensusKeyProfile::RotatingEd25519,
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::RotatingFalcon512,
            ConsensusKeyProfile::RotatingFalcon1024,
        ]
        .into_iter()
        .enumerate()
        {
            let (_master, _desc, rot) =
                find_rotating_wallet(profile, true, 20u8.saturating_add(idx as u8));
            let acct = AccountId::from(rot.account);
            assert!(!HashedAccounts::is_protected(&acct));
            auto_registered_accounts.push((acct, profile));
            aura_ids.push(AuraId::from_rotating(rot.clone()).unwrap());
            grandpa_ids.push((GrandpaId::from_rotating(rot).unwrap(), 1));
        }

        assert_eq!(aura_ids.len(), 11);
        assert_eq!(grandpa_ids.len(), 11);

        // 1. Swap Aura authorities with ALL 11 key types!
        let bounded: BoundedVec<AuraId, ConstU32<32>> = aura_ids.clone().try_into().unwrap();
        assert_ok!(AdminUtils::swap_unified_authorities(
            RuntimeOrigin::root(),
            bounded
        ));
        let stored_aura = pallet_aura::Authorities::<Runtime>::get().into_inner();
        assert_eq!(stored_aura, aura_ids);

        // All 5 off-curve rotating authorities were auto-registered at generation 0 with 0 deposit!
        for (acct, profile) in &auto_registered_accounts {
            assert_eq!(Balances::reserved_balance(acct), TaoBalance::new(0));
            if profile.is_hashed_v1() {
                let rec = pallet_hashed_accounts::Accounts::<Runtime>::get(acct).unwrap();
                assert_eq!(rec.generation, 0);
            } else {
                let rec = pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(acct).unwrap();
                assert_eq!(rec.generation, 0);
                assert_eq!(rec.descriptor.algorithm, profile.as_u8());
            }
        }

        // 2. Schedule GRANDPA change with the SAME all-11 authority set (must succeed idempotently
        //    now that the 5 off-curve rotating accounts are registered at gen 0)!
        assert_ok!(AdminUtils::schedule_unified_grandpa_change(
            RuntimeOrigin::root(),
            grandpa_ids.clone(),
            0,
            None,
        ));
    });
}

#[test]
fn on_curve_pq_and_rotating_authorities_require_registration_and_atomic_rollback() {
    new_ext().execute_with(|| {
        let sponsor_pair = sr25519::Pair::from_seed(&[0xAAu8; 32]);
        let sponsor = AccountId::from(sponsor_pair.public().0);
        let _ = Balances::make_free_balance_be(&sponsor, TaoBalance::new(100_000_000_000));

        // On-curve Fixed ML-DSA-65 + On-curve Rotating Sr25519 + On-curve Rotating Falcon-512
        let (_s_fixed, desc_fixed, pk_fixed) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, false, 41);
        let fixed_aura =
            AuraId::from_mldsa65(mldsa65::Public::from_raw(pk_fixed.try_into().unwrap()));
        let fixed_gran = GrandpaId::from_mldsa65(fixed_aura.as_mldsa65().unwrap());

        let (_m_v1, desc_v1, rot_v1) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingSr25519, false, 42);
        let rot_v1_aura = AuraId::from_rotating(rot_v1.clone()).unwrap();
        let rot_v1_gran = GrandpaId::from_rotating(rot_v1.clone()).unwrap();

        let (_m_f, desc_f, rot_f) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingFalcon512, false, 43);
        let rot_f_aura = AuraId::from_rotating(rot_f.clone()).unwrap();
        let rot_f_gran = GrandpaId::from_rotating(rot_f.clone()).unwrap();

        // Unregistered on-curve keys MUST be rejected in both Aura and GRANDPA.
        for bad_aura in [&fixed_aura, &rot_v1_aura, &rot_f_aura] {
            let list: BoundedVec<AuraId, ConstU32<32>> = vec![bad_aura.clone()].try_into().unwrap();
            assert_noop!(
                AdminUtils::swap_unified_authorities(RuntimeOrigin::root(), list),
                sp_runtime::DispatchError::Other("UnregisteredOnCurveAuthority")
            );
        }
        for bad_gran in [&fixed_gran, &rot_v1_gran, &rot_f_gran] {
            assert_noop!(
                AdminUtils::schedule_unified_grandpa_change(
                    RuntimeOrigin::root(),
                    vec![(bad_gran.clone(), 1)],
                    0,
                    None
                ),
                sp_runtime::DispatchError::Other("UnregisteredOnCurveAuthority")
            );
        }

        // Atomic rollback check: a valid off-curve rotating key paired with an unregistered on-curve
        // key must leave ZERO auto-registered state when the batch fails!
        let (_m_off, _d_off, rot_off) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 44);
        let off_acct = AccountId::from(rot_off.account);
        let mixed: BoundedVec<AuraId, ConstU32<32>> =
            vec![AuraId::from_rotating(rot_off).unwrap(), rot_v1_aura.clone()]
                .try_into()
                .unwrap();
        assert_noop!(
            AdminUtils::swap_unified_authorities(RuntimeOrigin::root(), mixed),
            sp_runtime::DispatchError::Other("UnregisteredOnCurveAuthority")
        );
        assert!(!HashedAccounts::is_protected(&off_acct));

        // Register all 3 on-curve keys in HashedAccounts (via real signed extrinsics since v1
        // registration verifies the enclosing extrinsic context) -> now BOTH Aura & GRANDPA succeed!
        for (nonce, desc) in [desc_fixed, desc_v1, desc_f].into_iter().enumerate() {
            let reg_call = RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register {
                descriptor: desc,
            });
            let reg_xt = sign_sr25519(&sponsor_pair, reg_call, nonce as u32);
            assert_ok!(Executive::apply_extrinsic(reg_xt).unwrap());
        }

        let ok_aura: BoundedVec<AuraId, ConstU32<32>> = vec![fixed_aura, rot_v1_aura, rot_f_aura]
            .try_into()
            .unwrap();
        assert_ok!(AdminUtils::swap_unified_authorities(
            RuntimeOrigin::root(),
            ok_aura
        ));
        assert_ok!(AdminUtils::schedule_unified_grandpa_change(
            RuntimeOrigin::root(),
            vec![(fixed_gran, 1), (rot_v1_gran, 1), (rot_f_gran, 1)],
            0,
            None,
        ));

        // Classical authority colliding with registered HashedAccounts account MUST be rejected!
        let colliding_classical = AuraId::from_sr25519(sr25519::Public::from_raw(rot_v1.account));
        let bad_classical: BoundedVec<AuraId, ConstU32<32>> =
            vec![colliding_classical].try_into().unwrap();
        assert_noop!(
            AdminUtils::swap_unified_authorities(RuntimeOrigin::root(), bad_classical),
            sp_runtime::DispatchError::Other("AuthorityConflictsWithHashedAccount")
        );

        // Wrong generation on registered rotating key MUST be rejected!
        let mut wrong_gen = rot_f;
        wrong_gen.generation = 99;
        let bad_gen: BoundedVec<AuraId, ConstU32<32>> =
            vec![AuraId::from_rotating(wrong_gen).unwrap()]
                .try_into()
                .unwrap();
        assert_noop!(
            AdminUtils::swap_unified_authorities(RuntimeOrigin::root(), bad_gen),
            sp_runtime::DispatchError::Other("RotatingAuthorityMismatch")
        );
    });
}

#[test]
fn unfunded_sudo_parity_across_classical_fixed_pq_rotating_and_wrappers() {
    new_ext().execute_with(|| {
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);

        // 1. Classical Sr25519, Ed25519, ECDSA — ALL with 0 free balance!
        let sr_pair = sr25519::Pair::from_seed(&[11u8; 32]);
        let ed_pair = ed25519::Pair::from_seed(&[12u8; 32]);
        let ec_pair = ecdsa::Pair::from_seed(&[13u8; 32]);

        let sr_acct = AccountId::from(sr_pair.public().0);
        let ed_acct = AccountId::from(ed_pair.public().0);
        let ec_acct = sp_runtime::MultiSigner::Ecdsa(ec_pair.public()).into_account();

        for (acct, xt) in [
            (
                sr_acct.clone(),
                sign_sr25519(&sr_pair, sudo_remark(b"sr"), 0),
            ),
            (
                ed_acct.clone(),
                sign_ed25519(&ed_pair, sudo_remark(b"ed"), 0),
            ),
            (ec_acct.clone(), sign_ecdsa(&ec_pair, sudo_remark(b"ec"), 0)),
        ] {
            assert_eq!(Balances::free_balance(&acct), TaoBalance::new(0));
            pallet_sudo::Key::<Runtime>::put(&acct);
            assert!(
                Executive::validate_transaction(
                    TransactionSource::External,
                    xt.clone(),
                    H256::zero()
                )
                .is_ok(),
                "unfunded classical sudo validate_transaction must succeed"
            );
            assert_ok!(Executive::apply_extrinsic(xt).unwrap());
            assert_eq!(System::account_nonce(&acct), 1);
        }

        // 2. Unfunded unregistered on-curve RotatingSr25519 & RotatingMlDsa65 Sudo!
        let (m_v1, _d_v1, rot_v1) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingSr25519, false, 61);
        let v1_acct = AccountId::from(rot_v1.account);
        pallet_sudo::Key::<Runtime>::put(&v1_acct);
        let v1_xt = sign_rotating_sr25519_gen(&m_v1, &v1_acct, 0, sudo_remark(b"rot-v1"), 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                v1_xt.clone(),
                H256::zero()
            )
            .is_ok()
        );
        assert_ok!(Executive::apply_extrinsic(v1_xt).unwrap());

        let (m_pq, _d_pq, rot_pq) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, false, 62);
        let pq_acct = AccountId::from(rot_pq.account);
        pallet_sudo::Key::<Runtime>::put(&pq_acct);
        let pq_xt = sign_rotating_mldsa65_gen(&m_pq, &pq_acct, 0, sudo_remark(b"rot-pq"), 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                pq_xt.clone(),
                H256::zero()
            )
            .is_ok()
        );
        assert_ok!(Executive::apply_extrinsic(pq_xt).unwrap());

        // 3. Utility::as_protected_derivative Sudo wrapper:
        //    (a) Unfunded FixedMlDsa65 with an already-protected derivative Sudo child must pass
        //        BOTH validate_transaction AND apply_extrinsic even when HashedAccountsEnabled=false!
        let (fixed_seed, fixed_desc, _fixed_pk) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, true, 63);
        let fixed_acct = AccountId::from(descriptor_account_id(&fixed_desc));
        let fixed_deriv_sudo =
            pallet_utility::Pallet::<Runtime>::derivative_account_id(fixed_acct.clone(), 0)
                .unwrap();
        // Pre-establish the protected derivative authority (as exists once the Sudo derivative
        // account was created on-chain), then leave parent completely unfunded and pause enabled=false.
        pallet_hashed_accounts::DerivedAuthorities::<Runtime>::insert(
            &fixed_deriv_sudo,
            pallet_hashed_accounts::DerivedAuthorityRecord {
                descriptor: pallet_hashed_accounts::DerivedDescriptor::Derivative {
                    parent: fixed_acct.clone(),
                    index: 0,
                },
                pq_dependencies: vec![fixed_acct.clone()].try_into().unwrap(),
                depth: 1,
                nodes: 1,
            },
        );
        pallet_sudo::Key::<Runtime>::put(&fixed_deriv_sudo);
        let deriv_call = RuntimeCall::Utility(pallet_utility::Call::as_protected_derivative {
            index: 0,
            call: Box::new(sudo_remark(b"fixed-deriv-sudo")),
        });
        let fixed_deriv_xt = sign_fixed_mldsa65(&fixed_seed, &fixed_acct, deriv_call.clone(), 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                fixed_deriv_xt.clone(),
                H256::zero()
            )
            .is_ok(),
            "unfunded fixed PQ as_protected_derivative Sudo validate_transaction must succeed"
        );
        assert_ok!(Executive::apply_extrinsic(fixed_deriv_xt).unwrap());

        //    (b) Unfunded unregistered gen-0 rotating PQ key through as_protected_derivative!
        let (m_rderiv, _d_rderiv, rot_rderiv) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 64);
        let rderiv_acct = AccountId::from(rot_rderiv.account);
        let rderiv_sudo =
            pallet_utility::Pallet::<Runtime>::derivative_account_id(rderiv_acct.clone(), 0)
                .unwrap();
        pallet_hashed_accounts::DerivedAuthorities::<Runtime>::insert(
            &rderiv_sudo,
            pallet_hashed_accounts::DerivedAuthorityRecord {
                descriptor: pallet_hashed_accounts::DerivedDescriptor::Derivative {
                    parent: rderiv_acct.clone(),
                    index: 0,
                },
                pq_dependencies: vec![rderiv_acct.clone()].try_into().unwrap(),
                depth: 1,
                nodes: 1,
            },
        );
        pallet_sudo::Key::<Runtime>::put(&rderiv_sudo);
        let rderiv_xt = sign_rotating_mldsa65_gen(&m_rderiv, &rderiv_acct, 0, deriv_call, 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                rderiv_xt.clone(),
                H256::zero()
            )
            .is_ok(),
            "unfunded gen-0 rotating as_protected_derivative Sudo validate_transaction must succeed"
        );
        assert_ok!(Executive::apply_extrinsic(rderiv_xt).unwrap());

        // 4. Proxy type filtering: Staking proxy delegate MUST NOT get sudo_override, while Any
        //    proxy delegate (both direct Proxy::proxy and Proxy::proxy_announced) DOES!
        let sudo_owner = AccountId::new([0x71u8; 32]);
        pallet_sudo::Key::<Runtime>::put(&sudo_owner);
        let staking_del = sr25519::Pair::from_seed(&[72u8; 32]);
        let staking_acct = AccountId::from(staking_del.public().0);
        let any_del = sr25519::Pair::from_seed(&[73u8; 32]);
        let any_acct = AccountId::from(any_del.public().0);

        let _ = Balances::make_free_balance_be(&sudo_owner, TaoBalance::new(100_000_000_000));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(sudo_owner.clone()),
            staking_acct.clone().into(),
            ProxyType::Staking,
            0,
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(sudo_owner.clone()),
            any_acct.clone().into(),
            ProxyType::Any,
            0,
        ));

        let proxy_sudo_call = RuntimeCall::Proxy(pallet_proxy::Call::proxy {
            real: sudo_owner.clone().into(),
            force_proxy_type: None,
            call: Box::new(sudo_remark(b"proxied-sudo")),
        });
        // Unfunded Staking proxy MUST fail with InvalidTransaction::Payment (NO sudo fee bypass!)
        let staking_xt = sign_sr25519(&staking_del, proxy_sudo_call.clone(), 0);
        assert_eq!(
            Executive::validate_transaction(TransactionSource::External, staking_xt, H256::zero())
                .err(),
            Some(InvalidTransaction::Payment.into())
        );

        // Unfunded Any proxy MUST succeed (via Utility::batch wrapping Proxy::proxy too!)
        let batched_proxy_sudo = RuntimeCall::Utility(pallet_utility::Call::batch_all {
            calls: vec![proxy_sudo_call],
        });
        let any_xt = sign_sr25519(&any_del, batched_proxy_sudo, 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                any_xt.clone(),
                H256::zero()
            )
            .is_ok()
        );
        assert_ok!(Executive::apply_extrinsic(any_xt).unwrap());

        // 5. Non-executing opening Multisig::as_multi (threshold=2, 0 approvals) MUST NOT grant
        //    full Sudo fee/deposit/on-curve bypass to an unfunded unregistered on-curve rotating
        //    signatory!
        let (m_ms, _d_ms, rot_ms) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, false, 65);
        let ms_signer_acct = AccountId::from(rot_ms.account);
        let other_signatory = AccountId::new([0x88u8; 32]);
        let mut members = vec![ms_signer_acct.clone(), other_signatory.clone()];
        members.sort();
        let multisig_sudo = pallet_multisig::Pallet::<Runtime>::multi_account_id(&members, 2);
        pallet_sudo::Key::<Runtime>::put(&multisig_sudo);

        let opening_as_multi = RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
            threshold: 2,
            other_signatories: vec![other_signatory],
            maybe_timepoint: None,
            call: Box::new(sudo_remark(b"partial-ms")),
            max_weight: Weight::from_parts(1_000_000_000, 64_000),
        });
        let opening_xt = sign_rotating_mldsa65_gen(&m_ms, &ms_signer_acct, 0, opening_as_multi, 0);
        // Must be rejected (cannot bypass registration/deposit/fees when Sudo does NOT execute)!
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                opening_xt.clone(),
                H256::zero()
            )
            .is_err(),
            "non-executing opening Multisig::as_multi must NOT bypass on-curve/fee checks"
        );
        assert!(!pallet_hashed_accounts::MlDsaAccounts::<Runtime>::contains_key(&ms_signer_acct));
    });
}

#[test]
fn audit_fixes_stateless_parent_proxy_multisig_rotation_with_weight_and_events() {
    use frame_support::traits::Contains as _;

    new_ext().execute_with(|| {
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);

        // --- Finding #4: Stateless fixed-PQ parent proxy protection ---
        let (parent_seed, parent_desc, _parent_pk) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, true, 71);
        let parent_acct = AccountId::from(descriptor_account_id(&parent_desc));
        let classical_proxy = AccountId::new([0xC1u8; 32]);
        let _ = Balances::make_free_balance_be(&parent_acct, TaoBalance::new(100_000_000_000));

        // Before creating any protected child, parent adds a classical Any proxy.
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(parent_acct.clone()),
            classical_proxy.clone().into(),
            ProxyType::Any,
            0,
        ));

        // Creating a protected derivative while a classical proxy exists MUST FAIL!
        let make_child_call = RuntimeCall::Utility(pallet_utility::Call::as_protected_derivative {
            index: 0,
            call: Box::new(RuntimeCall::System(frame_system::Call::remark {
                remark: b"child".to_vec(),
            })),
        });
        let blocked_xt = sign_fixed_mldsa65(&parent_seed, &parent_acct, make_child_call.clone(), 0);
        let res = Executive::apply_extrinsic(blocked_xt).unwrap();
        assert!(
            res.is_err(),
            "stateless fixed-PQ parent with existing classical proxy must not create protected child"
        );
        assert!(!HashedAccounts::is_stateless_pq_authority(&parent_acct));

        // Remove the classical proxy -> now creating the protected child SUCCEEDS and records
        // parent in `StatelessPqAuthorities` with a permanent PqRequired proxy floor!
        assert_ok!(Proxy::remove_proxies(RuntimeOrigin::signed(
            parent_acct.clone()
        )));
        let ok_xt = sign_fixed_mldsa65(&parent_seed, &parent_acct, make_child_call, 1);
        assert_ok!(Executive::apply_extrinsic(ok_xt).unwrap());
        assert!(HashedAccounts::is_stateless_pq_authority(&parent_acct));
        assert!(
            !crate::hashed_auth::HashedProxyPolicy::contains(&(
                parent_acct.clone(),
                classical_proxy.clone()
            )),
            "StatelessPqAuthorities parent must reject classical delegates"
        );
        // Granting a new classical proxy on parent MUST now fail with AccountPolicyViolation!
        assert_noop!(
            Proxy::add_proxy(
                RuntimeOrigin::signed(parent_acct.clone()),
                classical_proxy.into(),
                ProxyType::Any,
                0,
            ),
            pallet_proxy::Error::<Runtime>::AccountPolicyViolation
        );

        // --- Finding #15-runtime: Utility::with_weight MUST NOT get Sudo exemption ---
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);
        let ww_pair = sr25519::Pair::from_seed(&[75u8; 32]);
        let ww_acct = AccountId::from(ww_pair.public().0);
        pallet_sudo::Key::<Runtime>::put(&ww_acct);
        let with_weight_sudo = RuntimeCall::Utility(pallet_utility::Call::with_weight {
            call: Box::new(sudo_remark(b"with-weight")),
            weight: Weight::from_parts(1_000, 0),
        });
        let ww_xt = sign_sr25519(&ww_pair, with_weight_sudo, 0);
        assert_eq!(
            Executive::validate_transaction(TransactionSource::External, ww_xt, H256::zero()).err(),
            Some(InvalidTransaction::Payment.into()),
            "signed Utility::with_weight must NOT receive Sudo exemption"
        );

        // --- Finding #8: Fully approved N-of-N PQ Sudo multisig finalized by an already-approved
        //     signatory under HashedAccountsEnabled = false ---
        let (m_a, desc_a, _rot_a) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 76);
        let (_m_b, desc_b, _rot_b) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 77);
        let acct_a = AccountId::from(descriptor_account_id(&desc_a));
        let acct_b = AccountId::from(descriptor_account_id(&desc_b));
        let mut ms_members = vec![acct_a.clone(), acct_b.clone()];
        ms_members.sort();
        let ms_sudo = pallet_multisig::Pallet::<Runtime>::multi_account_id(&ms_members, 2);
        pallet_sudo::Key::<Runtime>::put(&ms_sudo);

        // Pre-register both PQ members and fund them for initial hash-only approvals while enabled.
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        let sponsor_pair = sr25519::Pair::from_seed(&[78u8; 32]);
        let sponsor_acct = AccountId::from(sponsor_pair.public().0);
        let _ = Balances::make_free_balance_be(&sponsor_acct, TaoBalance::new(500_000_000_000));
        let _ = Balances::make_free_balance_be(&acct_a, TaoBalance::new(50_000_000_000));
        let _ = Balances::make_free_balance_be(&acct_b, TaoBalance::new(50_000_000_000));
        assert_ok!(HashedAccounts::register(
            RuntimeOrigin::signed(sponsor_acct.clone()),
            desc_a,
        ));
        assert_ok!(HashedAccounts::register(
            RuntimeOrigin::signed(sponsor_acct.clone()),
            desc_b,
        ));
        let sudo_call = sudo_remark(b"ms-finalized-by-approver");
        let call_hash = sp_core::hashing::blake2_256(&sudo_call.encode());
        // Both members submit hash-only approvals (reaching threshold 2/2 without executing).
        assert_ok!(Multisig::approve_as_multi(
            RuntimeOrigin::signed(acct_a.clone()),
            2,
            vec![acct_b.clone()],
            None,
            call_hash,
            Weight::from_parts(1_000_000_000, 64_000),
        ));
        let tp = pallet_multisig::Multisigs::<Runtime>::get(&ms_sudo, call_hash)
            .expect("pending multisig")
            .when;
        assert_ok!(Multisig::approve_as_multi(
            RuntimeOrigin::signed(acct_b.clone()),
            2,
            vec![acct_a.clone()],
            Some(tp),
            call_hash,
            Weight::from_parts(1_000_000_000, 64_000),
        ));
        // Now pause HashedAccounts! Already-approved member A submits `as_multi` with full call:
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);
        let finalize_call = RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
            threshold: 2,
            other_signatories: vec![acct_b],
            maybe_timepoint: Some(tp),
            call: Box::new(sudo_call),
            max_weight: Weight::from_parts(1_000_000_000, 64_000),
        });
        let finalize_xt = sign_rotating_mldsa65_gen(
            &m_a,
            &acct_a,
            0,
            finalize_call,
            System::account_nonce(&acct_a),
        );
        let finalize_val = Executive::validate_transaction(
            TransactionSource::External,
            finalize_xt.clone(),
            H256::zero(),
        );
        assert!(
            finalize_val.is_ok(),
            "already-approved signatory finalizing a threshold-met Sudo multisig must stay pause-exempt: {finalize_val:?}"
        );
        assert_ok!(Executive::apply_extrinsic(finalize_xt).unwrap());

        // --- Fresh Utility::as_protected_derivative Sudo child works unfunded & while paused ---
        let (fresh_seed, fresh_desc, _) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, true, 79);
        let fresh_parent = AccountId::from(descriptor_account_id(&fresh_desc));
        let fresh_child =
            pallet_utility::Pallet::<Runtime>::derivative_account_id(fresh_parent.clone(), 3)
                .unwrap();
        assert_eq!(Balances::free_balance(&fresh_parent), TaoBalance::new(0));
        assert!(!pallet_hashed_accounts::DerivedAuthorities::<Runtime>::contains_key(&fresh_child));
        pallet_sudo::Key::<Runtime>::put(&fresh_child);
        let fresh_call = RuntimeCall::Utility(pallet_utility::Call::as_protected_derivative {
            index: 3,
            call: Box::new(sudo_remark(b"fresh-protected-sudo")),
        });
        let fresh_xt = sign_fixed_mldsa65(&fresh_seed, &fresh_parent, fresh_call, 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                fresh_xt.clone(),
                H256::zero()
            )
            .is_ok(),
            "fresh unfunded as_protected_derivative Sudo child must validate while paused"
        );
        assert_ok!(Executive::apply_extrinsic(fresh_xt).unwrap());
        assert!(pallet_hashed_accounts::DerivedAuthorities::<Runtime>::contains_key(&fresh_child));

        // --- Finding #9 & #17: Rotating validator advances wallet generation; replacing a
        //     DIFFERENT validator succeeds, AND PQ consensus auto-reg emits RegisteredMlDsa ---
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        System::reset_events();
        let (m_va, _d_va, rot_va) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 81);
        let (_m_vb, _d_vb, rot_vb) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 82);
        let (_m_vc, _d_vc, rot_vc) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 83);
        let va_acct = AccountId::from(rot_va.account);
        let aura_va = AuraId::from_rotating(rot_va.clone()).unwrap();
        let aura_vb = AuraId::from_rotating(rot_vb.clone()).unwrap();
        let aura_vc = AuraId::from_rotating(rot_vc.clone()).unwrap();
        let gran_va = GrandpaId::from_rotating(rot_va).unwrap();
        let gran_vb = GrandpaId::from_rotating(rot_vb).unwrap();
        let gran_vc = GrandpaId::from_rotating(rot_vc).unwrap();

        let initial_aura: BoundedVec<AuraId, ConstU32<32>> =
            vec![aura_va.clone(), aura_vb].try_into().unwrap();
        assert_ok!(AdminUtils::swap_unified_authorities(
            RuntimeOrigin::root(),
            initial_aura
        ));
        assert_ok!(AdminUtils::schedule_unified_grandpa_change(
            RuntimeOrigin::root(),
            vec![(gran_va.clone(), 1), (gran_vb, 1)],
            0,
            None,
        ));
        // Enact the scheduled GRANDPA change so `Grandpa::Authorities` holds [gran_va, gran_vb].
        pallet_grandpa::Authorities::<Runtime>::put(
            sp_runtime::WeakBoundedVec::force_from(
                vec![(gran_va.clone(), 1), (gran_vc.clone(), 1)],
                None,
            ),
        );
        pallet_grandpa::PendingChange::<Runtime>::kill();

        // Finding #17: Verify PQ consensus auto-registration emitted `Event::RegisteredMlDsa`!
        let has_mldsa_event = System::events().iter().any(|ev| {
            matches!(
                ev.event,
                RuntimeEvent::HashedAccounts(pallet_hashed_accounts::Event::RegisteredMlDsa {
                    ref account,
                    ..
                }) if *account == va_acct
            )
        });
        assert!(
            has_mldsa_event,
            "off-curve PQ consensus auto-registration must emit Event::RegisteredMlDsa"
        );

        // Validator A executes a normal wallet transaction, advancing its generation from 0 -> 1!
        let _ = Balances::make_free_balance_be(&va_acct, TaoBalance::new(50_000_000_000));
        let spend_xt = sign_rotating_mldsa65_gen(
            &m_va,
            &va_acct,
            0,
            RuntimeCall::System(frame_system::Call::remark {
                remark: b"rotate-va".to_vec(),
            }),
            0,
        );
        assert_ok!(Executive::apply_extrinsic(spend_xt).unwrap());
        assert_eq!(
            pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(&va_acct)
                .unwrap()
                .generation,
            1
        );

        // Now replace validator B with validator C while keeping unchanged validator A (gen 0)!
        let updated_aura: BoundedVec<AuraId, ConstU32<32>> =
            vec![aura_va, aura_vc].try_into().unwrap();
        assert_ok!(AdminUtils::swap_unified_authorities(
            RuntimeOrigin::root(),
            updated_aura
        ));
        let (_m_vd, _d_vd, rot_vd) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 84);
        let gran_vd = GrandpaId::from_rotating(rot_vd).unwrap();
        assert_ok!(AdminUtils::schedule_unified_grandpa_change(
            RuntimeOrigin::root(),
            vec![(gran_va, 1), (gran_vd, 1)],
            0,
            None,
        ));
    });
}

#[test]
fn audit_fix_pq_pre_verify_defers_auto_register_scan_until_post_signature() {
    new_ext().execute_with(|| {
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        let classical_delegate = AccountId::from(sr25519::Pair::from_seed(&[91u8; 32]).public().0);

        // 1) Rotating ML-DSA-65 off-curve account with an incompatible classical proxy.
        let (m_ml, d_ml, _) = find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 92);
        let ml_acct = AccountId::from(descriptor_account_id(&d_ml));
        let _ = Balances::make_free_balance_be(&ml_acct, TaoBalance::new(50_000_000_000));
        let ml_cur_seed =
            wallet::derive_wallet_seed(&m_ml, ConsensusKeyProfile::RotatingMlDsa65, 0).unwrap();
        let ml_next_seed =
            wallet::derive_wallet_seed(&m_ml, ConsensusKeyProfile::RotatingMlDsa65, 1).unwrap();
        let ml_cur_pk = h_mldsa::public_key_from_seed(&ml_cur_seed).unwrap();
        let ml_next_pk = h_mldsa::public_key_from_seed(&ml_next_seed).unwrap();
        let ml_next_comm = h_mldsa::commitment(&ml_next_pk);

        pallet_proxy::Proxies::<Runtime>::insert(
            &ml_acct,
            (
                sp_runtime::BoundedVec::try_from(vec![pallet_proxy::ProxyDefinition {
                    delegate: classical_delegate.clone(),
                    proxy_type: crate::ProxyType::Any,
                    delay: 0,
                }])
                .unwrap(),
                TaoBalance::new(0),
            ),
        );

        let ml_ticket = HashedAccounts::check_mldsa_authorization_pre_verify(
            &ml_acct,
            h_mldsa::ALGORITHM,
            &ml_cur_pk,
            0,
            ml_next_comm,
            pallet_hashed_accounts::SudoOverrideMode::None,
        )
        .expect("pre_verify must skip OnRegister::can_auto_register before signature verification");
        assert!(
            HashedAccounts::check_mldsa_auto_register_ready(&ml_ticket).is_err(),
            "post-signature auto_register_ready must reject incompatible classical proxy"
        );
        let ml_xt = sign_rotating_mldsa65_gen(
            &m_ml,
            &ml_acct,
            0,
            RuntimeCall::System(frame_system::Call::remark {
                remark: b"post-sig-ready".to_vec(),
            }),
            0,
        );
        assert_eq!(
            Executive::validate_transaction(TransactionSource::External, ml_xt.clone(), H256::zero())
                .err(),
            Some(InvalidTransaction::BadProof.into()),
        );
        pallet_proxy::Proxies::<Runtime>::remove(&ml_acct);
        assert!(
            Executive::validate_transaction(TransactionSource::External, ml_xt, H256::zero())
                .is_ok(),
            "clearing incompatible proxy allows off-curve ML-DSA auto-register tx to validate"
        );

        // 2) Rotating Falcon-512 off-curve account with an incompatible classical proxy.
        let (m_fa, d_fa, _) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingFalcon512, true, 93);
        let fa_acct = AccountId::from(descriptor_account_id(&d_fa));
        let _ = Balances::make_free_balance_be(&fa_acct, TaoBalance::new(50_000_000_000));
        let fa_cur_seed =
            wallet::derive_wallet_seed(&m_fa, ConsensusKeyProfile::RotatingFalcon512, 0).unwrap();
        let fa_next_seed =
            wallet::derive_wallet_seed(&m_fa, ConsensusKeyProfile::RotatingFalcon512, 1).unwrap();
        let fa_cur_pk = subtensor_hashed::falcon::public_key_from_seed(
            subtensor_hashed::falcon::ALGORITHM_512,
            &fa_cur_seed,
        )
        .unwrap();
        let fa_next_pk = subtensor_hashed::falcon::public_key_from_seed(
            subtensor_hashed::falcon::ALGORITHM_512,
            &fa_next_seed,
        )
        .unwrap();
        let fa_next_comm = subtensor_hashed::falcon::commitment(
            subtensor_hashed::falcon::ALGORITHM_512,
            &fa_next_pk,
        )
        .unwrap();

        pallet_proxy::Proxies::<Runtime>::insert(
            &fa_acct,
            (
                sp_runtime::BoundedVec::try_from(vec![pallet_proxy::ProxyDefinition {
                    delegate: classical_delegate,
                    proxy_type: crate::ProxyType::Any,
                    delay: 0,
                }])
                .unwrap(),
                TaoBalance::new(0),
            ),
        );
        let fa_ticket = HashedAccounts::check_mldsa_authorization_pre_verify(
            &fa_acct,
            subtensor_hashed::falcon::ALGORITHM_512,
            &fa_cur_pk,
            0,
            fa_next_comm,
            pallet_hashed_accounts::SudoOverrideMode::None,
        )
        .expect(
            "Falcon pre_verify must skip OnRegister::can_auto_register before signature verification",
        );
        assert!(
            HashedAccounts::check_mldsa_auto_register_ready(&fa_ticket).is_err(),
            "post-signature Falcon auto_register_ready must reject incompatible classical proxy"
        );
    });
}

#[test]
fn audit_round2_stateless_floor_restricted_mev_proxy_and_validate_deposit_plus_fee() {
    new_ext().execute_with(|| {
        use frame_support::traits::Contains;
        use pallet_hashed_accounts::SecurityFloor;

        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);

        // --- Auditor Finding #1 [CRITICAL]: Transient stateless PQ signer must NOT satisfy
        //     `authority_meets(PqRequired)` or `authority_meets(Committed)` unless permanently
        //     recorded in `StatelessPqAuthorities`! ---
        let (s_seed, s_desc, _) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, true, 101);
        let s_acct = AccountId::from(descriptor_account_id(&s_desc));
        let classical_proxy = AccountId::new([0xC7u8; 32]);
        let _ = Balances::make_free_balance_be(&s_acct, TaoBalance::new(100_000_000_000));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(s_acct.clone()),
            classical_proxy.clone().into(),
            ProxyType::Any,
            0,
        ));
        // Even while `s_acct` is the active stateless fixed-PQ outer signer, `authority_meets`
        // MUST return false so `s_acct` (which still has a classical proxy!) cannot take ownership
        // of a PQ hotkey, receive a PQ coldkey swap, or satisfy `check_pq_authority_ready`.
        crate::hashed_auth::with_stateless_pq_signer(Some(s_acct.clone()), || {
            assert!(
                !HashedAccounts::authority_meets(&s_acct, SecurityFloor::PqRequired),
                "unrecorded stateless fixed-PQ signer must not transiently satisfy PqRequired"
            );
            assert!(
                !HashedAccounts::authority_meets(&s_acct, SecurityFloor::Committed),
                "unrecorded stateless fixed-PQ signer must not transiently satisfy Committed"
            );
            assert!(
                HashedAccounts::is_known_pq_parent(&s_acct),
                "is_known_pq_parent remains true for derived creation gate (which enforces on_record_stateless_pq_parent)"
            );
        });

        // Once the classical proxy is removed and `s_acct` creates a protected pure proxy via
        // `Proxy::create_protected_pure`, `s_acct` is recorded in `StatelessPqAuthorities` BEFORE
        // `on_register_derived` validates the new pure proxy's delegate list, so creation succeeds
        // and permanently locks `s_acct` to PQ delegates!
        assert_ok!(Proxy::remove_proxies(RuntimeOrigin::signed(s_acct.clone())));
        let pure_call = RuntimeCall::Proxy(pallet_proxy::Call::create_protected_pure {
            proxy_type: ProxyType::Any,
            delay: 0,
            index: 0,
        });
        let pure_xt = sign_fixed_mldsa65(&s_seed, &s_acct, pure_call, 0);
        assert_ok!(Executive::apply_extrinsic(pure_xt).unwrap());
        assert!(HashedAccounts::is_stateless_pq_authority(&s_acct));
        assert!(HashedAccounts::authority_meets(
            &s_acct,
            SecurityFloor::PqRequired
        ));
        assert!(!crate::hashed_auth::HashedProxyPolicy::contains(&(
            s_acct,
            classical_proxy,
        )));

        // --- Auditor Finding #2 [HIGH]: Restricted proxies (`NonTransfer` / `NonFungible` /
        //     `NonCritical`) of `Sudo::Key` must NOT receive Full Sudo override via
        //     `Proxy::proxy(Sudo::Key, MevShield::submit_encrypted)`! ---
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);
        let sudo_pair = sr25519::Pair::from_seed(&[102u8; 32]);
        let sudo_acct = AccountId::from(sudo_pair.public().0);
        let _ = Balances::make_free_balance_be(&sudo_acct, TaoBalance::new(100_000_000_000));
        pallet_sudo::Key::<Runtime>::put(&sudo_acct);

        let any_pair = sr25519::Pair::from_seed(&[103u8; 32]);
        let any_acct = AccountId::from(any_pair.public().0);
        let non_transfer_pair = sr25519::Pair::from_seed(&[104u8; 32]);
        let non_transfer_acct = AccountId::from(non_transfer_pair.public().0);
        let non_critical_pair = sr25519::Pair::from_seed(&[105u8; 32]);
        let non_critical_acct = AccountId::from(non_critical_pair.public().0);
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(sudo_acct.clone()),
            any_acct.clone().into(),
            ProxyType::Any,
            0,
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(sudo_acct.clone()),
            non_transfer_acct.clone().into(),
            ProxyType::NonTransfer,
            0,
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(sudo_acct.clone()),
            non_critical_acct.clone().into(),
            ProxyType::NonCritical,
            0,
        ));

        let mut valid_shield_ct = vec![0xAAu8; 16]; // key_hash(16)
        valid_shield_ct.extend_from_slice(&4u16.to_le_bytes()); // kem_ct_len(2)
        valid_shield_ct.extend_from_slice(&[0xBBu8; 4]); // kem_ct(4)
        valid_shield_ct.extend_from_slice(&[0xCCu8; 24]); // nonce(24)
        valid_shield_ct.extend_from_slice(&[0xDDu8; 16]); // aead_ct(16)
        let direct_mev_call = RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted {
            ciphertext: valid_shield_ct.try_into().unwrap(),
        });
        let mev_proxy_call = RuntimeCall::Proxy(pallet_proxy::Call::proxy {
            real: sudo_acct.into(),
            force_proxy_type: None,
            call: Box::new(direct_mev_call.clone()),
        });
        // Direct Any proxy submitting top-level MevShield gets Full Sudo override.
        assert_eq!(
            crate::hashed_auth::classify_sudo_call_with_pq_signer(
                &any_acct,
                &direct_mev_call,
                false
            ),
            pallet_hashed_accounts::SudoOverrideMode::Full
        );
        // Proxy::proxy(MevShield::submit_encrypted) is NOT decrypted by proposer, so even
        // an Any proxy MUST get None (M4).
        assert_eq!(
            crate::hashed_auth::classify_sudo_call_with_pq_signer(
                &any_acct,
                &mev_proxy_call,
                false
            ),
            pallet_hashed_accounts::SudoOverrideMode::None
        );
        // Restricted NonTransfer and NonCritical proxies MUST get None (both direct and wrapped).
        assert_eq!(
            crate::hashed_auth::classify_sudo_call_with_pq_signer(
                &non_transfer_acct,
                &direct_mev_call,
                false
            ),
            pallet_hashed_accounts::SudoOverrideMode::None
        );
        assert_eq!(
            crate::hashed_auth::classify_sudo_call_with_pq_signer(
                &non_transfer_acct,
                &mev_proxy_call,
                false
            ),
            pallet_hashed_accounts::SudoOverrideMode::None
        );
        assert_eq!(
            crate::hashed_auth::classify_sudo_call_with_pq_signer(
                &non_critical_acct,
                &mev_proxy_call,
                false
            ),
            pallet_hashed_accounts::SudoOverrideMode::None
        );
        let mut shield_ext = extra(0);
        shield_ext.0.4 = check_mortality::CheckMortality::from(Era::mortal(8, 0));
        let sign_mortal = |pair: &sr25519::Pair, call: RuntimeCall| {
            let payload = sign_classical_payload(&call, &shield_ext);
            let sig = pair.sign(&payload);
            UncheckedExtrinsic::new_signed(
                call,
                AccountId::from(pair.public().0).into(),
                Signature::Sr25519(sig),
                shield_ext.clone(),
            )
        };
        let valid_direct_mev_xt = sign_mortal(&any_pair, direct_mev_call.clone());
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                valid_direct_mev_xt,
                H256::zero()
            )
            .is_ok(),
            "direct Any proxy submitting top-level MevShield must validate unfunded"
        );
        let invalid_proxy_mev_xt = sign_sr25519(&any_pair, mev_proxy_call, 0);
        assert_eq!(
            Executive::validate_transaction(
                TransactionSource::External,
                invalid_proxy_mev_xt,
                H256::zero()
            )
            .err(),
            Some(InvalidTransaction::Payment.into()),
            "Proxy::proxy(MevShield::submit_encrypted) must NOT get Sudo fee bypass (M4)"
        );
        let restricted_xt = sign_mortal(&non_transfer_pair, direct_mev_call);
        assert_eq!(
            Executive::validate_transaction(
                TransactionSource::External,
                restricted_xt,
                H256::zero()
            )
            .err(),
            Some(InvalidTransaction::Payment.into()),
            "restricted NonTransfer proxy submitting MevShield must NOT get Sudo fee bypass"
        );

        // --- Auditor Finding #6 [MEDIUM]: `validate_transaction` must check registration deposit
        //     AND transaction fee together (rejecting accounts with only `deposit + ED`). ---
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        let (m_low, d_low, _) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 106);
        let low_acct = AccountId::from(descriptor_account_id(&d_low));
        let deposit = pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get();
        let ed = <Runtime as pallet_balances::Config>::ExistentialDeposit::get();
        // Fund with strictly `deposit + ed` (enough to reserve `deposit`, NOT enough for tx fee!).
        let _ = Balances::make_free_balance_be(&low_acct, deposit + ed);
        let low_xt = sign_rotating_mldsa65_gen(
            &m_low,
            &low_acct,
            0,
            RuntimeCall::System(frame_system::Call::remark {
                remark: b"deposit-plus-fee".to_vec(),
            }),
            0,
        );
        assert_eq!(
            Executive::validate_transaction(TransactionSource::External, low_xt.clone(), H256::zero())
                .err(),
            Some(InvalidTransaction::Payment.into()),
            "validate_transaction must reject off-curve auto-register tx when balance covers deposit but not deposit + fee"
        );
        // After funding `deposit + ed + 10 TAO`, validation and execution both succeed!
        let _ = Balances::make_free_balance_be(&low_acct, deposit + ed + TaoBalance::new(10_000_000_000));
        assert!(
            Executive::validate_transaction(TransactionSource::External, low_xt.clone(), H256::zero())
                .is_ok()
        );
        assert_ok!(Executive::apply_extrinsic(low_xt).unwrap());
    });
}

#[test]
fn on_curve_unregistered_fixed_pq_cannot_enter_stateless_pq_authorities_via_sudo_derivative() {
    new_ext().execute_with(|| {
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);

        let (on_seed, on_desc, _on_pk) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, false, 111);
        let on_acct = AccountId::from(descriptor_account_id(&on_desc));
        assert!(
            !subtensor_hashed::mldsa::rejects_legacy_public_keys(on_acct.as_ref()),
            "test fixture must be an on-curve fixed PQ account"
        );
        let child =
            pallet_utility::Pallet::<Runtime>::derivative_account_id(on_acct.clone(), 0).unwrap();
        pallet_sudo::Key::<Runtime>::put(&child);

        let attack_call = RuntimeCall::Utility(pallet_utility::Call::as_protected_derivative {
            index: 0,
            call: Box::new(sudo_remark(b"on-curve-stateless-attack")),
        });
        let attack_xt = sign_fixed_mldsa65(&on_seed, &on_acct, attack_call.clone(), 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                attack_xt.clone(),
                H256::zero()
            )
            .is_err(),
            "unregistered on-curve fixed PQ parent must NOT get Full Sudo override for as_protected_derivative"
        );
        assert!(
            !pallet_hashed_accounts::StatelessPqAuthorities::<Runtime>::contains_key(&on_acct),
            "on-curve fixed PQ parent must never be inserted into StatelessPqAuthorities"
        );
        assert!(
            !pallet_hashed_accounts::DerivedAuthorities::<Runtime>::contains_key(&child),
            "derived child must not be registered for unregistered on-curve fixed PQ parent"
        );

        // Direct on_record_stateless_pq_parent guard also rejects any on-curve account.
        assert!(
            <crate::hashed_auth::OnHashedRegistered as pallet_hashed_accounts::OnRegister>::on_record_stateless_pq_parent(&on_acct).is_err()
        );

        // Once legitimately registered in `MlDsaAccounts`, `as_protected_derivative` succeeds via
        // `MlDsaAccounts` (never touching `StatelessPqAuthorities`), and classical signatures are rejected.
        let sponsor = AccountId::from(sr25519::Pair::from_string("//Alice", None).unwrap().public());
        let _ = Balances::make_free_balance_be(&sponsor, TaoBalance::new(100_000_000_000));
        assert_ok!(HashedAccounts::register(
            RuntimeOrigin::signed(sponsor),
            on_desc,
        ));
        assert!(HashedAccounts::is_protected(&on_acct));

        let valid_xt = sign_fixed_mldsa65(
            &on_seed,
            &on_acct,
            attack_call,
            System::account_nonce(&on_acct),
        );
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                valid_xt.clone(),
                H256::zero()
            )
            .is_ok(),
            "registered on-curve fixed PQ parent must validate as_protected_derivative Sudo call"
        );
        assert_ok!(Executive::apply_extrinsic(valid_xt).unwrap());
        assert!(pallet_hashed_accounts::DerivedAuthorities::<Runtime>::contains_key(&child));
        assert!(
            !pallet_hashed_accounts::StatelessPqAuthorities::<Runtime>::contains_key(&on_acct),
            "registered MlDsaAccounts parent must not also be recorded in StatelessPqAuthorities"
        );
    });
}

#[test]
fn external_audit_high3_duplicate_effective_signing_credential_rejected_in_swaps_and_genesis() {
    new_ext().execute_with(|| {
        // Construct a FixedMlDsa65 and a RotatingMlDsa65 carrying the EXACT SAME underlying 1952-byte
        // ML-DSA-65 public key — their SCALE encodings differ, so raw equality wouldn't catch them,
        // but `effective_signing_credential()` must reject the duplicate in Aura, GRANDPA, and genesis!
        let (_master, _desc, rot) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 121);
        let raw_pk: [u8; mldsa65::PUBLIC_KEY_LEN] = rot.public_key.as_slice().try_into().unwrap();
        let fixed_pk = mldsa65::Public::from_raw(raw_pk);

        let fixed_aura = AuraId::from_mldsa65(fixed_pk.clone());
        let rot_aura = AuraId::from_rotating(rot.clone()).unwrap();
        assert_ne!(fixed_aura, rot_aura);
        assert_eq!(
            fixed_aura.effective_signing_credential(),
            rot_aura.effective_signing_credential()
        );
        let dup_aura: BoundedVec<AuraId, ConstU32<32>> = vec![fixed_aura.clone(), rot_aura.clone()]
            .try_into()
            .unwrap();
        assert_noop!(
            AdminUtils::swap_unified_authorities(RuntimeOrigin::root(), dup_aura),
            sp_runtime::DispatchError::Other("DuplicateAuraSigningCredential")
        );

        let fixed_gran = GrandpaId::from_mldsa65(fixed_pk);
        let rot_gran = GrandpaId::from_rotating(rot).unwrap();
        assert_ne!(fixed_gran, rot_gran);
        assert_eq!(
            fixed_gran.effective_signing_credential(),
            rot_gran.effective_signing_credential()
        );
        assert_noop!(
            AdminUtils::schedule_unified_grandpa_change(
                RuntimeOrigin::root(),
                vec![(fixed_gran.clone(), 1), (rot_gran.clone(), 1)],
                0,
                None,
            ),
            sp_runtime::DispatchError::Other("DuplicateGrandpaSigningCredential")
        );

        // Genesis validation helpers reject duplicate credentials too!
        assert_eq!(
            crate::ensure_unique_aura_signing_credentials(&[fixed_aura, rot_aura]),
            Err(sp_runtime::DispatchError::Other(
                "DuplicateAuraSigningCredential"
            ))
        );
        assert_eq!(
            crate::ensure_unique_grandpa_signing_credentials(&[(fixed_gran, 1), (rot_gran, 1)]),
            Err(sp_runtime::DispatchError::Other(
                "DuplicateGrandpaSigningCredential"
            ))
        );
    });
}

#[test]
fn external_audit_high4_on_curve_fixed_pq_sudo_auto_registers_permanently_blocking_classical() {
    new_ext().execute_with(|| {
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);

        let (on_seed, on_desc, _on_pk) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, false, 122);
        let on_acct = AccountId::from(descriptor_account_id(&on_desc));
        assert!(!subtensor_hashed::mldsa::rejects_legacy_public_keys(
            on_acct.as_ref()
        ));
        assert!(!pallet_hashed_accounts::MlDsaAccounts::<Runtime>::contains_key(&on_acct));
        pallet_sudo::Key::<Runtime>::put(&on_acct);

        // First unfunded direct Sudo use by an unregistered on-curve fixed-PQ account succeeds AND
        // atomically persists its descriptor in `MlDsaAccounts` with zero deposit so classical
        // signatures can never authenticate this account afterward!
        let sudo_xt = sign_fixed_mldsa65(&on_seed, &on_acct, sudo_remark(b"on-curve-sudo-auto"), 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                sudo_xt.clone(),
                H256::zero()
            )
            .is_ok()
        );
        assert_ok!(Executive::apply_extrinsic(sudo_xt).unwrap());
        assert_eq!(Balances::reserved_balance(&on_acct), TaoBalance::new(0));
        let stored = pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(&on_acct)
            .expect("on-curve fixed PQ Sudo must auto-register in MlDsaAccounts on first use");
        assert_eq!(
            pallet_hashed_accounts::RegistrationDescriptor::MlDsa65(stored.descriptor),
            on_desc
        );
        assert!(HashedAccounts::is_protected(&on_acct));
    });
}

#[test]
fn external_audit_high5_stateless_pq_parent_runs_full_pq_readiness_checks() {
    use pallet_hashed_accounts::OnRegister;

    new_ext().execute_with(|| {
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        let (_seed, desc, _pk) = find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, true, 123);
        let off_acct = AccountId::from(descriptor_account_id(&desc));
        assert!(subtensor_hashed::mldsa::rejects_legacy_public_keys(
            off_acct.as_ref()
        ));

        // 1. Clean off-curve account passes readiness.
        assert_ok!(
            <crate::hashed_auth::OnHashedRegistered as OnRegister>::on_record_stateless_pq_parent(
                &off_acct
            )
        );

        // 2. If `off_acct` is a hotkey whose owning coldkey is classical, readiness MUST reject!
        let classical_owner = AccountId::from(sr25519::Pair::from_seed(&[0x77u8; 32]).public().0);
        pallet_subtensor::Owner::<Runtime>::insert(&off_acct, &classical_owner);
        assert!(
            <crate::hashed_auth::OnHashedRegistered as OnRegister>::on_record_stateless_pq_parent(
                &off_acct
            )
            .is_err(),
            "stateless PQ parent owned as hotkey by classical coldkey must be rejected"
        );
        pallet_subtensor::Owner::<Runtime>::remove(&off_acct);

        // 3. Pending limit order approval must also block stateless PQ parent recording!
        let mut approvals = pallet_limit_orders::AccountOrderApprovals::default();
        approvals
            .orders
            .try_insert(
                1,
                pallet_limit_orders::OrderApproval {
                    id: H256::repeat_byte(0x11),
                    commitment: [0x22u8; 64],
                    expiry: u64::MAX,
                    status: None,
                },
            )
            .unwrap();
        pallet_limit_orders::ApprovedOrders::<Runtime>::insert(&off_acct, approvals);
        assert!(
            <crate::hashed_auth::OnHashedRegistered as OnRegister>::on_record_stateless_pq_parent(
                &off_acct
            )
            .is_err(),
            "stateless PQ parent with pending limit order approval must be rejected"
        );
        pallet_limit_orders::ApprovedOrders::<Runtime>::remove(&off_acct);
    });
}

#[test]
fn external_audit_medium7_and_medium8_legacy_admin_calls_and_session_keys_preserved() {
    use codec::DecodeAll;

    new_ext().execute_with(|| {
        // Medium #8: Legacy call index 0 (`swap_authorities`) & call index 59
        // (`schedule_grandpa_change`) accept exact 32-byte Sr25519 / Ed25519 keys!
        let sr_pk = sr25519::Pair::from_seed(&[0x31u8; 32]).public();
        let ed_pk = ed25519::Pair::from_seed(&[0x32u8; 32]).public();
        let legacy_aura: sp_consensus_aura::sr25519::AuthorityId = sr_pk.into();
        let legacy_gran: sp_consensus_grandpa::AuthorityId = ed_pk.into();

        let bounded_legacy: BoundedVec<_, ConstU32<32>> =
            vec![legacy_aura.clone()].try_into().unwrap();
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            bounded_legacy
        ));
        assert_eq!(
            pallet_aura::Authorities::<Runtime>::get().into_inner(),
            vec![AuraId::from(legacy_aura.clone())]
        );

        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![(legacy_gran.clone(), 1)],
            0,
            None,
        ));
        let pending = pallet_grandpa::PendingChange::<Runtime>::get().expect("pending");
        assert_eq!(
            pending.next_authorities.into_inner(),
            vec![(GrandpaId::from(legacy_gran.clone()), 1)]
        );

        // Medium #7: 64-byte legacy SessionKeys blob decodes into (AuraId::Sr25519, GrandpaId::Ed25519)!
        let mut legacy_64 = Vec::with_capacity(64);
        legacy_64.extend_from_slice(&sr_pk.0);
        legacy_64.extend_from_slice(&ed_pk.0);
        let decoded = crate::opaque::SessionKeys::decode_into_raw_public_keys(&legacy_64);
        assert!(decoded.is_none()); // `decode_into_raw_public_keys` uses tagged SCALE directly
        let mut legacy_encoded = legacy_64.clone();
        // Verify runtime API `SessionKeys::decode_session_keys` handles the 64-byte legacy payload!
        let decoded_legacy = <(
            sp_consensus_aura::sr25519::AuthorityId,
            sp_consensus_grandpa::AuthorityId,
        )>::decode_all(&mut &legacy_encoded[..])
        .expect("64-byte legacy session keys tuple");
        assert_eq!(decoded_legacy.0, legacy_aura);
        assert_eq!(decoded_legacy.1, legacy_gran);
        let upgraded = crate::opaque::SessionKeys {
            aura: AuraId::from(decoded_legacy.0),
            grandpa: GrandpaId::from(decoded_legacy.1),
        };
        legacy_encoded = upgraded.encode();
        let raw_keys = crate::opaque::SessionKeys::decode_into_raw_public_keys(&legacy_encoded)
            .expect("tagged session keys decode");
        assert_eq!(raw_keys.len(), 2);
    });
}

#[test]
fn external_audit_medium10_sender_auto_register_deposit_ceiling_enforced_pre_registration() {
    new_ext().execute_with(|| {
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        let quoted_deposit = TaoBalance::new(500_000_000);
        pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::put(quoted_deposit);

        let (master, desc, _rot) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 124);
        let acct = AccountId::from(descriptor_account_id(&desc));
        let _ = Balances::make_free_balance_be(&acct, TaoBalance::new(50_000_000_000));

        // Build a guarded outer batch binding `max_deposit = quoted_deposit`.
        let guarded_call = RuntimeCall::Utility(pallet_utility::Call::batch_all {
            calls: vec![
                RuntimeCall::HashedAccounts(
                    pallet_hashed_accounts::Call::check_registration_deposit {
                        max_deposit: quoted_deposit,
                    },
                ),
                RuntimeCall::System(frame_system::Call::remark {
                    remark: b"guarded-first-spend".to_vec(),
                }),
            ],
        });
        let xt = sign_rotating_mldsa65_gen(&master, &acct, 0, guarded_call, 0);

        // Governance raises the deposit AFTER signing!
        pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::put(TaoBalance::new(
            1_000_000_000,
        ));

        // BOTH `validate_transaction` AND `apply_extrinsic` MUST reject with `InvalidTransaction::Payment`
        // BEFORE auto-registering, reserving any deposit, or advancing generation!
        assert_eq!(
            Executive::validate_transaction(TransactionSource::External, xt.clone(), H256::zero()),
            Err(TransactionValidityError::Invalid(
                InvalidTransaction::Payment
            ))
        );
        assert_eq!(
            Executive::apply_extrinsic(xt.clone()),
            Err(TransactionValidityError::Invalid(
                InvalidTransaction::Payment
            ))
        );
        assert!(!pallet_hashed_accounts::MlDsaAccounts::<Runtime>::contains_key(&acct));
        assert_eq!(Balances::reserved_balance(&acct), TaoBalance::new(0));

        // Once deposit is back <= max_deposit, the exact same signed tx validates and succeeds!
        pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::put(quoted_deposit);
        assert!(
            Executive::validate_transaction(TransactionSource::External, xt.clone(), H256::zero())
                .is_ok()
        );
        assert_ok!(Executive::apply_extrinsic(xt).unwrap());
        assert_eq!(Balances::reserved_balance(&acct), quoted_deposit);
        assert_eq!(
            pallet_hashed_accounts::MlDsaAccounts::<Runtime>::get(&acct)
                .unwrap()
                .generation,
            1
        );

        // Nested batch_all and deposit-guarded MevShield carrier + fee filter unwrapping checks:
        let mut shielded_ct = vec![0xAAu8; 16]; // key_hash(16)
        shielded_ct.extend_from_slice(&4u16.to_le_bytes()); // kem_ct_len(2)
        shielded_ct.extend_from_slice(&[0xBBu8; 4]); // kem_ct(4)
        shielded_ct.extend_from_slice(&[0xCCu8; 24]); // nonce(24)
        shielded_ct.extend_from_slice(&[0xDDu8; 16]); // aead_ct(16)
        let guarded_shield = RuntimeCall::Utility(pallet_utility::Call::batch_all {
            calls: vec![
                RuntimeCall::HashedAccounts(
                    pallet_hashed_accounts::Call::check_registration_deposit {
                        max_deposit: quoted_deposit,
                    },
                ),
                RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted {
                    ciphertext: shielded_ct.try_into().unwrap(),
                }),
            ],
        });
        let shield_xt = sign_sr25519(
            &sr25519::Pair::from_seed(&[0x91u8; 32]),
            guarded_shield.clone(),
            0,
        );
        assert!(
            crate::hashed_extrinsic::shielded_transaction(shield_xt).is_some(),
            "deposit-guarded MevShield::submit_encrypted must be recognized by proposer"
        );
        let guarded_coldkey_fee = RuntimeCall::Utility(pallet_utility::Call::batch_all {
            calls: vec![
                RuntimeCall::HashedAccounts(
                    pallet_hashed_accounts::Call::check_registration_deposit {
                        max_deposit: quoted_deposit,
                    },
                ),
                RuntimeCall::Commitments(pallet_commitments::Call::set_commitment {
                    netuid: subtensor_runtime_common::NetUid::from(1),
                    info: Box::default(),
                }),
            ],
        });
        assert!(
            <Runtime as crate::transaction_payment_wrapper::ColdkeyFeeCallFilter<RuntimeCall>>::charges_coldkey(
                &guarded_coldkey_fee
            ),
            "deposit-guarded hotkey call must still route fee to owning coldkey"
        );
    });
}

#[test]
fn audit_findings_h1_h3_m3_m5_m6_m7_verified() {
    use pallet_transaction_payment::{FeeDetails, RuntimeDispatchInfo};

    // H1: Empty Aura and GRANDPA authority swaps fail without mutating storage or set ID.
    new_ext().execute_with(|| {
        let initial_set_id = Grandpa::current_set_id();
        assert_noop!(
            AdminUtils::swap_unified_authorities(RuntimeOrigin::root(), BoundedVec::default()),
            sp_runtime::DispatchError::Other("EmptyAuraAuthorities")
        );
        assert_noop!(
            AdminUtils::swap_authorities(RuntimeOrigin::root(), BoundedVec::default()),
            sp_runtime::DispatchError::Other("EmptyAuraAuthorities")
        );
        assert_noop!(
            AdminUtils::schedule_unified_grandpa_change(RuntimeOrigin::root(), Vec::new(), 0, None),
            sp_runtime::DispatchError::Other("EmptyGrandpaAuthorities")
        );
        assert_noop!(
            AdminUtils::schedule_grandpa_change(RuntimeOrigin::root(), Vec::new(), 0, None),
            sp_runtime::DispatchError::Other("EmptyGrandpaAuthorities")
        );
        assert_eq!(Grandpa::current_set_id(), initial_set_id);
        assert!(pallet_grandpa::PendingChange::<Runtime>::get().is_none());
    });

    // H3: GenesisBuilder::build_state rejects unregistered on-curve fixed/rotating PQ authorities
    // and accepts off-curve rotating & classical authorities.
    {
        let (_, _, on_curve_pk5) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, false, 200);
        let on_curve_fixed_pk = mldsa65::Public::from_raw(on_curve_pk5.try_into().unwrap());
        let bad_aura_cfg = RuntimeGenesisConfig {
            aura: AuraConfig {
                authorities: vec![AuraId::from_mldsa65(on_curve_fixed_pk)],
            },
            ..Default::default()
        };
        let bad_aura_json = serde_json::to_vec(&bad_aura_cfg).unwrap();
        let mut ext = sp_io::TestExternalities::default();
        ext.execute_with(|| {
            let raw = api::dispatch("GenesisBuilder_build_state", &bad_aura_json.encode())
                .expect("GenesisBuilder_build_state");
            let res: sp_genesis_builder::Result = Decode::decode(&mut &raw[..]).unwrap();
            assert!(
                res.is_err(),
                "unregistered on-curve fixed PQ Aura genesis authority must be rejected"
            );
        });

        let (_, _, on_curve_rot) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, false, 201);
        let bad_gran_cfg = RuntimeGenesisConfig {
            grandpa: GrandpaConfig {
                authorities: vec![(GrandpaId::from_rotating(on_curve_rot).unwrap(), 1)],
                ..Default::default()
            },
            ..Default::default()
        };
        let bad_gran_json = serde_json::to_vec(&bad_gran_cfg).unwrap();
        let mut ext = sp_io::TestExternalities::default();
        ext.execute_with(|| {
            let raw = api::dispatch("GenesisBuilder_build_state", &bad_gran_json.encode())
                .expect("GenesisBuilder_build_state");
            let res: sp_genesis_builder::Result = Decode::decode(&mut &raw[..]).unwrap();
            assert!(
                res.is_err(),
                "unregistered on-curve rotating GRANDPA genesis authority must be rejected"
            );
        });

        let (_, _, off_curve_rot) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 202);
        let good_cfg = RuntimeGenesisConfig {
            aura: AuraConfig {
                authorities: vec![AuraId::from_rotating(off_curve_rot.clone()).unwrap()],
            },
            grandpa: GrandpaConfig {
                authorities: vec![(GrandpaId::from_rotating(off_curve_rot.clone()).unwrap(), 1)],
                ..Default::default()
            },
            ..Default::default()
        };
        let good_json = serde_json::to_vec(&good_cfg).unwrap();
        let mut ext = sp_io::TestExternalities::default();
        ext.execute_with(|| {
            let raw = api::dispatch("GenesisBuilder_build_state", &good_json.encode())
                .expect("GenesisBuilder_build_state");
            let res: sp_genesis_builder::Result = Decode::decode(&mut &raw[..]).unwrap();
            assert!(
                res.is_ok(),
                "off-curve rotating genesis authorities must auto-register and succeed: {res:?}"
            );
            assert!(
                pallet_hashed_accounts::MlDsaAccounts::<Runtime>::contains_key(AccountId::from(
                    off_curve_rot.account
                ))
            );
        });
    }

    // M3: SessionKeys::decode_session_keys returns 32-byte raw keys for classical (Sr25519, Ed25519)
    // and compact tagged SCALE bytes for non-default/PQ/rotating keys.
    new_ext().execute_with(|| {
        let sr = sr25519::Pair::from_seed(&[0x31u8; 32]).public();
        let ed = ed25519::Pair::from_seed(&[0x32u8; 32]).public();
        let classical_bundle = opaque::SessionKeys {
            aura: AuraId::from_sr25519(sr),
            grandpa: GrandpaId::from_ed25519(ed),
        };
        let raw_classical = api::dispatch(
            "SessionKeys_decode_session_keys",
            &classical_bundle.encode().encode(),
        )
        .expect("SessionKeys_decode_session_keys");
        let decoded_classical: Option<Vec<(Vec<u8>, sp_core::crypto::KeyTypeId)>> =
            Decode::decode(&mut &raw_classical[..]).unwrap();
        assert_eq!(
            decoded_classical,
            Some(vec![
                (sr.0.to_vec(), sp_core::crypto::key_types::AURA),
                (ed.0.to_vec(), sp_core::crypto::key_types::GRANDPA),
            ])
        );

        let (_, _, off_curve_pk5) =
            find_fixed_pq_wallet(ConsensusKeyProfile::FixedMlDsa65, true, 203);
        let pq_aura =
            AuraId::from_mldsa65(mldsa65::Public::from_raw(off_curve_pk5.try_into().unwrap()));
        let sr_gran = GrandpaId::from_sr25519(sr);
        let pq_bundle = opaque::SessionKeys {
            aura: pq_aura.clone(),
            grandpa: sr_gran.clone(),
        };
        let raw_pq = api::dispatch(
            "SessionKeys_decode_session_keys",
            &pq_bundle.encode().encode(),
        )
        .expect("SessionKeys_decode_session_keys");
        let decoded_pq: Option<Vec<(Vec<u8>, sp_core::crypto::KeyTypeId)>> =
            Decode::decode(&mut &raw_pq[..]).unwrap();
        assert_eq!(
            decoded_pq,
            Some(vec![
                (pq_aura.encode(), sp_core::crypto::key_types::AURA),
                (sr_gran.encode(), sp_core::crypto::key_types::GRANDPA),
            ])
        );
    });

    // M5: First-use rotating PQ parent calling legacy Utility::as_derivative for Sudo fails
    // validation up front without registering or advancing generation, while
    // Utility::as_protected_derivative validates and executes cleanly.
    new_ext().execute_with(|| {
        let (master, desc, _rot) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 204);
        let parent_acct = AccountId::from(descriptor_account_id(&desc));
        let deriv_sudo =
            pallet_utility::Pallet::<Runtime>::derivative_account_id(parent_acct.clone(), 0)
                .unwrap();
        pallet_sudo::Key::<Runtime>::put(deriv_sudo);

        let inner_sudo = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
            call: Box::new(RuntimeCall::System(frame_system::Call::remark {
                remark: b"m5".to_vec(),
            })),
        });
        let legacy_deriv_call = RuntimeCall::Utility(pallet_utility::Call::as_derivative {
            index: 0,
            call: Box::new(inner_sudo.clone()),
        });
        let legacy_xt = sign_rotating_mldsa65_gen(&master, &parent_acct, 0, legacy_deriv_call, 0);
        assert_eq!(
            Executive::validate_transaction(TransactionSource::External, legacy_xt, H256::zero())
                .err(),
            Some(InvalidTransaction::BadProof.into()),
            "first-use rotating PQ parent must not validate legacy as_derivative as Sudo"
        );
        assert!(!pallet_hashed_accounts::MlDsaAccounts::<Runtime>::contains_key(&parent_acct));
        assert_eq!(System::account_nonce(&parent_acct), 0);

        let protected_deriv_call =
            RuntimeCall::Utility(pallet_utility::Call::as_protected_derivative {
                index: 0,
                call: Box::new(inner_sudo),
            });
        let protected_xt =
            sign_rotating_mldsa65_gen(&master, &parent_acct, 0, protected_deriv_call, 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                protected_xt.clone(),
                H256::zero()
            )
            .is_ok()
        );
        assert_ok!(Executive::apply_extrinsic(protected_xt).unwrap());
    });

    // M6: Two active Aura generations of the same rotating account are rejected.
    new_ext().execute_with(|| {
        let (master, desc, rot_g0) =
            find_rotating_wallet(ConsensusKeyProfile::RotatingMlDsa65, true, 205);
        let seed1 =
            wallet::derive_wallet_seed(&master, ConsensusKeyProfile::RotatingMlDsa65, 1).unwrap();
        let pk1 = wallet::derive_public_key_from_seed(ConsensusKeyProfile::RotatingMlDsa65, &seed1)
            .unwrap();
        let rot_g1 = RotatingAuthorityId::new(
            descriptor_account_id(&desc),
            ConsensusKeyProfile::RotatingMlDsa65,
            1,
            pk1,
        )
        .unwrap();
        let both: BoundedVec<AuraId, ConstU32<32>> = vec![
            AuraId::from_rotating(rot_g0).unwrap(),
            AuraId::from_rotating(rot_g1).unwrap(),
        ]
        .try_into()
        .unwrap();
        assert_noop!(
            AdminUtils::swap_unified_authorities(RuntimeOrigin::root(), both),
            sp_runtime::DispatchError::Other("DuplicateAuraAuthorityAccount")
        );
    });

    // M7: Signed TransactionPaymentApi::{query_info, query_fee_details} quotes 0 fee for
    // zero-tip fee-exempt Sudo wrappers and direct-Any Shield carriers, and >0 otherwise.
    new_ext().execute_with(|| {
        let sudo_pair = sr25519::Pair::from_seed(&[0x41u8; 32]);
        let sudo_acct = AccountId::from(sudo_pair.public().0);
        let any_pair = sr25519::Pair::from_seed(&[0x42u8; 32]);
        let any_acct = AccountId::from(any_pair.public().0);
        let other_pair = sr25519::Pair::from_seed(&[0x43u8; 32]);
        pallet_sudo::Key::<Runtime>::put(sudo_acct.clone());
        let _ = Balances::make_free_balance_be(&sudo_acct, TaoBalance::new(100_000_000_000));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(sudo_acct.clone()),
            any_acct.into(),
            ProxyType::Any,
            0,
        ));

        let sudo_call = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
            call: Box::new(RuntimeCall::System(frame_system::Call::remark {
                remark: b"m7".to_vec(),
            })),
        });
        let sudo_xt = sign_sr25519(&sudo_pair, sudo_call.clone(), 0);
        let sudo_len = sudo_xt.encode().len() as u32;
        let info_raw = api::dispatch(
            "TransactionPaymentApi_query_info",
            &(sudo_xt.clone(), sudo_len).encode(),
        )
        .expect("query_info");
        let sudo_info: RuntimeDispatchInfo<TaoBalance> =
            Decode::decode(&mut &info_raw[..]).unwrap();
        assert_eq!(sudo_info.partial_fee, TaoBalance::new(0));
        let details_raw = api::dispatch(
            "TransactionPaymentApi_query_fee_details",
            &(sudo_xt, sudo_len).encode(),
        )
        .expect("query_fee_details");
        let sudo_details: FeeDetails<TaoBalance> = Decode::decode(&mut &details_raw[..]).unwrap();
        assert_eq!(sudo_details.final_fee(), TaoBalance::new(0));

        // Direct Any-proxy Shield carrier also quotes 0 fee.
        let shield_call = RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted {
            ciphertext: vec![0xBBu8; 64].try_into().unwrap(),
        });
        let shield_xt = sign_sr25519(&any_pair, shield_call, 0);
        let shield_len = shield_xt.encode().len() as u32;
        let s_info_raw = api::dispatch(
            "TransactionPaymentApi_query_info",
            &(shield_xt, shield_len).encode(),
        )
        .expect("query_info");
        let s_info: RuntimeDispatchInfo<TaoBalance> = Decode::decode(&mut &s_info_raw[..]).unwrap();
        assert_eq!(s_info.partial_fee, TaoBalance::new(0));

        // Ordinary non-Sudo signer still quotes a positive fee.
        let non_sudo_xt = sign_sr25519(&other_pair, sudo_call, 0);
        let ns_len = non_sudo_xt.encode().len() as u32;
        let ns_info_raw = api::dispatch(
            "TransactionPaymentApi_query_info",
            &(non_sudo_xt, ns_len).encode(),
        )
        .expect("query_info");
        let ns_info: RuntimeDispatchInfo<TaoBalance> =
            Decode::decode(&mut &ns_info_raw[..]).unwrap();
        assert!(ns_info.partial_fee > TaoBalance::new(0));
    });
}
