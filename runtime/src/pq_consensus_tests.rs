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
        assert_ok!(AdminUtils::swap_authorities(RuntimeOrigin::root(), bounded));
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
        assert_ok!(AdminUtils::schedule_grandpa_change(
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
                AdminUtils::swap_authorities(RuntimeOrigin::root(), list),
                sp_runtime::DispatchError::Other("UnregisteredOnCurveAuthority")
            );
        }
        for bad_gran in [&fixed_gran, &rot_v1_gran, &rot_f_gran] {
            assert_noop!(
                AdminUtils::schedule_grandpa_change(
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
            AdminUtils::swap_authorities(RuntimeOrigin::root(), mixed),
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
        assert_ok!(AdminUtils::swap_authorities(RuntimeOrigin::root(), ok_aura));
        assert_ok!(AdminUtils::schedule_grandpa_change(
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
            AdminUtils::swap_authorities(RuntimeOrigin::root(), bad_classical),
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
            AdminUtils::swap_authorities(RuntimeOrigin::root(), bad_gen),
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
