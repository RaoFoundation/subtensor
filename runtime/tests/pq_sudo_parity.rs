//! Sudo parity across classical, HashedAccounts PQ, and PqKeys accounts plus
//! Sudo lockout protection during ECC emergency freeze.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use codec::Encode;
use frame_support::{assert_noop, assert_ok};
use node_subtensor_runtime::{
    Address, Balances, BuildStorage, Executive, PqKeys, Proxy, Runtime, RuntimeCall,
    RuntimeGenesisConfig, RuntimeOrigin, SignedPayload, System, TxExtension, UncheckedExtrinsic,
    check_mortality, check_nonce, check_nonzero_sender, sudo_wrapper, transaction_payment_wrapper,
};
use pallet_pq_keys::{
    KeyAlg, PQ_TRANSACTION_CONTEXT, PqScheme, derive_p384_scalar, derive_slh_dsa_shake_128s_seed,
    key_commitment, ml_dsa_65_public_from_seed, p384_public_from_scalar, sign_ml_dsa_65,
    sign_slh_dsa_shake_128s,
};
use sp_core::{Pair, sr25519};
use sp_runtime::{
    generic::Era,
    traits::TransactionExtension,
    transaction_validity::{TransactionSource, TransactionValidityError},
};
use subtensor_pq_consensus::PqConsensusScheme;
use subtensor_runtime_common::{AccountId, ProxyType, Signature, TaoBalance};

fn new_test_ext(
    sudo_key: AccountId,
    balances: Vec<(AccountId, TaoBalance)>,
) -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
        balances: pallet_balances::GenesisConfig {
            balances,
            dev_accounts: None,
        },
        sudo: pallet_sudo::GenesisConfig {
            key: Some(sudo_key),
        },
        ..Default::default()
    }
    .build_storage()
    .expect("runtime genesis")
    .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn extension(nonce: u32) -> TxExtension {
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
            pallet_pq_keys::CheckPqBinding::new(),
        ),
        frame_metadata_hash_extension::CheckMetadataHash::new(false),
    )
}

fn sudo_remark() -> RuntimeCall {
    RuntimeCall::Sudo(pallet_sudo::Call::sudo {
        call: Box::new(RuntimeCall::System(frame_system::Call::remark {
            remark: b"sudo-parity".to_vec(),
        })),
    })
}

fn sudo_set_ec_frozen(frozen: bool) -> RuntimeCall {
    RuntimeCall::Sudo(pallet_sudo::Call::sudo {
        call: Box::new(RuntimeCall::PqKeys(pallet_pq_keys::Call::set_ec_frozen {
            frozen,
        })),
    })
}

fn ec_signed(pair: &sr25519::Pair, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
    let ext = extension(nonce);
    let sig = SignedPayload::new(call.clone(), ext.clone())
        .expect("payload")
        .using_encoded(|payload| pair.sign(payload));
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(AccountId::from(pair.public())),
        Signature::Sr25519(sig),
        ext,
    )
}

fn pq_mldsa_signed(
    signer: AccountId,
    seed: &[u8; 32],
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let ext = extension(nonce);
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &ext,
        ext.implicit().expect("implicit"),
    )
        .encode();
    let sig = sign_ml_dsa_65(seed, &payload, PQ_TRANSACTION_CONTEXT, &[nonce as u8; 32])
        .expect("ML-DSA signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer.clone()),
        Signature::PqMlDsa65 {
            signer,
            sig: sig.to_vec().try_into().expect("bounded"),
        },
        ext,
    )
}

fn pq_slh_signed(
    signer: AccountId,
    seed48: &[u8; 48],
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let ext = extension(nonce);
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &ext,
        ext.implicit().expect("implicit"),
    )
        .encode();
    let sig = sign_slh_dsa_shake_128s(seed48, &payload, PQ_TRANSACTION_CONTEXT)
        .expect("SLH-DSA signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer.clone()),
        Signature::PqSlhDsaShake128s {
            signer,
            sig: sig.to_vec().try_into().expect("bounded"),
        },
        ext,
    )
}

#[test]
fn unfunded_sudo_works_for_classical_mldsa_slh_and_proxy_wrappers() {
    // 1. Classical unfunded Sudo executes with zero balance and zero-fee quote.
    let classical_pair = sr25519::Pair::from_seed(&[1; 32]);
    let classical_sudo = AccountId::from(classical_pair.public());
    new_test_ext(classical_sudo.clone(), vec![]).execute_with(|| {
        assert_eq!(Balances::free_balance(&classical_sudo), TaoBalance::new(0));
        let xt = ec_signed(&classical_pair, sudo_remark(), 0);
        assert!(xt.is_sudo_fee_exempt_quote());
        assert_ok!(Executive::validate_transaction(
            TransactionSource::External,
            xt.clone(),
            System::block_hash(0),
        ));
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid"));

        // Mixing a non-Sudo call in batch_all disqualifies Sudo fee bypass.
        let mixed = RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
            calls: vec![
                sudo_remark(),
                RuntimeCall::System(frame_system::Call::remark {
                    remark: b"non-sudo".to_vec(),
                }),
            ],
        });
        let mixed_xt = ec_signed(&classical_pair, mixed, 1);
        assert!(!mixed_xt.is_sudo_fee_exempt_quote());
        assert!(matches!(
            Executive::validate_transaction(
                TransactionSource::External,
                mixed_xt,
                System::block_hash(0),
            ),
            Err(TransactionValidityError::Invalid(_))
        ));
    });

    // 2. PqKeys ML-DSA-65 unfunded Sudo executes with zero balance, including while frozen.
    let ml_sudo = AccountId::new([2; 32]);
    let ml_seed = [22; 32];
    let ml_pub = ml_dsa_65_public_from_seed(&ml_seed);
    new_test_ext(ml_sudo.clone(), vec![]).execute_with(|| {
        pallet_pq_keys::PqKeyOf::<Runtime>::insert(
            &ml_sudo,
            pallet_pq_keys::BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: ml_pub.to_vec().try_into().unwrap(),
            },
        );
        assert_eq!(Balances::free_balance(&ml_sudo), TaoBalance::new(0));
        let freeze_xt = pq_mldsa_signed(ml_sudo.clone(), &ml_seed, sudo_set_ec_frozen(true), 0);
        assert!(freeze_xt.is_sudo_fee_exempt_quote());
        assert_ok!(Executive::apply_extrinsic(freeze_xt).expect("valid"));
        assert!(pallet_pq_keys::EcFrozen::<Runtime>::get());

        // Still unfunded, ML-DSA Sudo can unfreeze while EcFrozen == true.
        let unfreeze_xt = pq_mldsa_signed(ml_sudo.clone(), &ml_seed, sudo_set_ec_frozen(false), 1);
        assert_ok!(Executive::apply_extrinsic(unfreeze_xt).expect("valid"));
        assert!(!pallet_pq_keys::EcFrozen::<Runtime>::get());
    });

    // 3. PqKeys SLH-DSA-SHAKE-128s unfunded Sudo executes with zero balance and can freeze/unfreeze.
    let slh_sudo = AccountId::new([3; 32]);
    let slh_seed = derive_slh_dsa_shake_128s_seed(&[33; 32]);
    let slh_pub =
        subtensor_pq_consensus::SlhDsaShake128s::public_from_seed(&slh_seed).expect("slh pub");
    new_test_ext(slh_sudo.clone(), vec![]).execute_with(|| {
        pallet_pq_keys::PqKeyOf::<Runtime>::insert(
            &slh_sudo,
            pallet_pq_keys::BoundPqKey {
                scheme: PqScheme::SlhDsaShake128s,
                public: slh_pub.try_into().unwrap(),
            },
        );
        assert_eq!(Balances::free_balance(&slh_sudo), TaoBalance::new(0));
        let freeze_xt = pq_slh_signed(slh_sudo.clone(), &slh_seed, sudo_set_ec_frozen(true), 0);
        assert!(freeze_xt.is_sudo_fee_exempt_quote());
        assert_ok!(Executive::apply_extrinsic(freeze_xt).expect("valid"));
        assert!(pallet_pq_keys::EcFrozen::<Runtime>::get());

        let unfreeze_xt = pq_slh_signed(slh_sudo.clone(), &slh_seed, sudo_set_ec_frozen(false), 1);
        assert_ok!(Executive::apply_extrinsic(unfreeze_xt).expect("valid"));
        assert!(!pallet_pq_keys::EcFrozen::<Runtime>::get());
    });

    // 4. Unfunded Any-proxy delegate of Sudo can also execute Sudo::sudo with zero balance.
    let delegate_pair = sr25519::Pair::from_seed(&[4; 32]);
    let delegate = AccountId::from(delegate_pair.public());
    new_test_ext(
        classical_sudo.clone(),
        vec![(classical_sudo.clone(), TaoBalance::new(100_000_000_000))],
    )
    .execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(classical_sudo.clone()),
            Address::Id(delegate.clone()),
            ProxyType::Any,
            0,
        ));
        assert_eq!(Balances::free_balance(&delegate), TaoBalance::new(0));
        let proxy_call = RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
            real: Address::Id(classical_sudo.clone()),
            force_proxy_type: Some(ProxyType::Any),
            call: Box::new(sudo_remark()),
        });
        let xt = ec_signed(&delegate_pair, proxy_call, 0);
        assert!(xt.is_sudo_fee_exempt_quote());
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid"));
    });
}

// Enabling EcFrozen when Sudo::Key is classical or P-384 rolling would permanently
// lock out Sudo governance; set_ec_frozen(true) must fail with SudoNotPqProtected
// until Sudo::Key is protected by a non-ECC PQ key.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn set_ec_frozen_rejects_classical_and_p384_sudo_and_allows_non_ecc_pq_sudo() {
    let sudo = AccountId::new([10; 32]);
    new_test_ext(sudo.clone(), vec![]).execute_with(|| {
        assert_eq!(pallet_sudo::Key::<Runtime>::get(), Some(sudo.clone()));

        // Unbound classical Sudo cannot freeze ECC.
        assert_noop!(
            PqKeys::set_ec_frozen(RuntimeOrigin::root(), true),
            pallet_pq_keys::Error::<Runtime>::SudoNotPqProtected
        );
        assert!(!pallet_pq_keys::EcFrozen::<Runtime>::get());

        // P-384 rolling Sudo is ECC and cannot freeze ECC either.
        let p384_pub = p384_public_from_scalar(&derive_p384_scalar(&[11; 32], 0).expect("scalar"));
        let p384_commit = key_commitment(KeyAlg::P384Rolling, &p384_pub);
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(&sudo, p384_commit);
        assert_noop!(
            PqKeys::set_ec_frozen(RuntimeOrigin::root(), true),
            pallet_pq_keys::Error::<Runtime>::SudoNotPqProtected
        );
        assert!(!pallet_pq_keys::EcFrozen::<Runtime>::get());

        // Upgrading Sudo to an ML-DSA-65 commitment allows freezing ECC.
        let ml_pub = ml_dsa_65_public_from_seed(&[12; 32]);
        let ml_commit = key_commitment(KeyAlg::MlDsa65, &ml_pub);
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(&sudo, ml_commit);
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert!(pallet_pq_keys::EcFrozen::<Runtime>::get());

        // Unfreezing is always allowed.
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), false));
        assert!(!pallet_pq_keys::EcFrozen::<Runtime>::get());
    });
}

#[test]
fn ml_dsa_44_sudo_binds_freezes_and_executes_unfunded_during_freeze() {
    use pallet_pq_keys::{ML_DSA_44_BINDING_DOMAIN, ml_dsa_44_public_from_seed, sign_ml_dsa_44};

    let sudo_pair = sr25519::Pair::from_seed(&[44; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let ml44_seed = [0x44; 32];
    let ml44_pub = ml_dsa_44_public_from_seed(&ml44_seed);
    new_test_ext(sudo.clone(), vec![]).execute_with(|| {
        assert_eq!(Balances::free_balance(&sudo), TaoBalance::new(0));
        // Classical Sudo cannot enable EcFrozen before binding a PQ key.
        assert_noop!(
            PqKeys::set_ec_frozen(RuntimeOrigin::root(), true),
            pallet_pq_keys::Error::<Runtime>::SudoNotPqProtected
        );

        // Bind ML-DSA-44 to Sudo via Sudo::sudo(PqKeys::bind_sudo_pq_key(...)) with zero balance.
        let bind_payload = (System::block_hash(0), &sudo, ML_DSA_44_BINDING_DOMAIN).encode();
        let bind_sig = sign_ml_dsa_44(&ml44_seed, &bind_payload, PQ_TRANSACTION_CONTEXT, &[1; 32])
            .expect("ML-DSA-44 bind sig");
        let bind_call = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
            call: Box::new(RuntimeCall::PqKeys(
                pallet_pq_keys::Call::bind_sudo_pq_key {
                    scheme: PqScheme::MlDsa44,
                    pq_public: ml44_pub.to_vec().try_into().expect("bounded pub"),
                    pq_signature: bind_sig.to_vec().try_into().expect("bounded sig"),
                },
            )),
        });
        let bind_xt = ec_signed(&sudo_pair, bind_call, 0);
        assert!(bind_xt.is_sudo_fee_exempt_quote());
        assert_ok!(Executive::apply_extrinsic(bind_xt).expect("valid bind"));
        assert_eq!(
            pallet_pq_keys::PqKeyOf::<Runtime>::get(&sudo)
                .expect("bound sudo ML-DSA-44")
                .scheme,
            PqScheme::MlDsa44
        );

        // Helper to sign with ML-DSA-44 (Signature::PqMlDsa44, variant 8).
        let sign_ml44 = |call: RuntimeCall, nonce: u32| -> UncheckedExtrinsic {
            let ext = extension(nonce);
            let payload = (
                subtensor_hashed::MIGRATED_TX_DOMAIN,
                &sudo,
                &call,
                &ext,
                ext.implicit().expect("implicit"),
            )
                .encode();
            let sig = sign_ml_dsa_44(
                &ml44_seed,
                &payload,
                PQ_TRANSACTION_CONTEXT,
                &[nonce as u8; 32],
            )
            .expect("ML-DSA-44 tx sig");
            UncheckedExtrinsic::new_signed(
                call,
                Address::Id(sudo.clone()),
                Signature::PqMlDsa44 {
                    signer: sudo.clone(),
                    sig: sig.to_vec().try_into().expect("bounded sig"),
                },
                ext,
            )
        };

        // Unfunded ML-DSA-44 Sudo enables EcFrozen -> ML-DSA-44 counts as PQ-protected!
        let freeze_xt = sign_ml44(sudo_set_ec_frozen(true), 1);
        assert!(freeze_xt.is_sudo_fee_exempt_quote());
        assert_ok!(Executive::apply_extrinsic(freeze_xt).expect("valid freeze"));
        assert!(pallet_pq_keys::EcFrozen::<Runtime>::get());

        // Still unfunded while frozen, ML-DSA-44 Sudo executes calls and can unfreeze.
        let remark_xt = sign_ml44(sudo_remark(), 2);
        assert_ok!(Executive::apply_extrinsic(remark_xt).expect("valid remark during freeze"));
        let unfreeze_xt = sign_ml44(sudo_set_ec_frozen(false), 3);
        assert_ok!(Executive::apply_extrinsic(unfreeze_xt).expect("valid unfreeze"));
        assert!(!pallet_pq_keys::EcFrozen::<Runtime>::get());
    });
}

// PROTECTED_REGRESSION: freeze cannot close the last usable Sudo route; changes require explicit human approval.
#[test]
fn freeze_rejects_missing_root_and_unusable_sudo_successors() {
    let sudo = AccountId::new([10; 32]);
    new_test_ext(sudo.clone(), vec![]).execute_with(|| {
        pallet_sudo::Key::<Runtime>::kill();
        assert_noop!(
            PqKeys::set_ec_frozen(RuntimeOrigin::root(), true),
            pallet_pq_keys::Error::<Runtime>::SudoNotPqProtected
        );
        pallet_sudo::Key::<Runtime>::put(&sudo);
        pallet_pq_keys::EcFrozen::<Runtime>::put(true);
        assert_noop!(
            pallet_sudo::Pallet::<Runtime>::set_key(
                RuntimeOrigin::signed(sudo.clone()),
                Address::Id(AccountId::new([11; 32]))
            ),
            pallet_pq_keys::Error::<Runtime>::SudoNotPqProtected
        );
        assert_noop!(
            pallet_sudo::Pallet::<Runtime>::remove_key(RuntimeOrigin::signed(sudo.clone())),
            pallet_pq_keys::Error::<Runtime>::SudoNotPqProtected
        );
        assert_eq!(pallet_sudo::Key::<Runtime>::get(), Some(sudo));
    });
}

#[test]
fn sponsored_sudo_proxy_quotes_and_charges_zero_with_an_encoded_tip() {
    let delegate_pair = sr25519::Pair::from_seed(&[91; 32]);
    let delegate = AccountId::from(delegate_pair.public());
    let sudo = AccountId::new([92; 32]);
    new_test_ext(
        sudo.clone(),
        vec![(sudo.clone(), TaoBalance::new(100_000_000_000))],
    )
    .execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(sudo.clone()),
            Address::Id(delegate.clone()),
            ProxyType::Any,
            0
        ));
        let call = RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
            real: Address::Id(sudo.clone()),
            force_proxy_type: Some(ProxyType::Any),
            call: Box::new(sudo_remark()),
        });
        let mut ext = extension(0);
        ext.1.0 = transaction_payment_wrapper::ChargeTransactionPaymentWrapper::new(
            TaoBalance::new(1_000),
        );
        let signature = SignedPayload::new(call.clone(), ext.clone())
            .expect("payload")
            .using_encoded(|payload| delegate_pair.sign(payload));
        let xt = UncheckedExtrinsic::new_signed(
            call,
            Address::Id(delegate.clone()),
            Signature::Sr25519(signature),
            ext,
        );
        assert!(!xt.is_sudo_fee_exempt_quote());
        assert_ok!(Proxy::set_real_pays_fee(
            RuntimeOrigin::signed(sudo.clone()),
            Address::Id(delegate.clone()),
            true
        ));
        let before = Balances::free_balance(&sudo);
        assert!(xt.is_sudo_fee_exempt_quote());
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid sponsored transaction"));
        assert_eq!(Balances::free_balance(&sudo), before);
        assert_eq!(Balances::free_balance(&delegate), TaoBalance::new(0));
    });
}
