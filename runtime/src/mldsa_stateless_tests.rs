//! Registrationless fixed-key MS uses ordinary origins and durable native nonces.
use super::*;
use pallet_hashed_accounts::{AuthenticationKind, DerivedAuthorities, EvmAliases};

pub(crate) struct Wallet {
    pub(crate) seed: [u8; 32],
    pub(crate) descriptor: mldsa::Descriptor,
    pub(crate) account: AccountId,
}

impl Wallet {
    pub(crate) fn new(identity: u8) -> Self {
        for attempt in 0u32..256 {
            let mut seed = [identity; 32];
            seed[..4].copy_from_slice(&attempt.to_le_bytes());
            let public_key = mldsa::public_key_from_seed(&seed).unwrap();
            let descriptor = mldsa::Descriptor {
                version: mldsa::VERSION,
                algorithm: mldsa::FIXED_ALGORITHM,
                initial_commitment: mldsa::commitment(&public_key),
            };
            let account = mldsa::account_id(&descriptor);
            if mldsa::rejects_legacy_public_keys(&account) {
                return Self {
                    seed,
                    descriptor,
                    account: AccountId::new(account),
                };
            }
        }
        panic!("stateless fixture could not find an admissible native account")
    }

    pub(crate) fn sign(&self, call: RuntimeCall) -> UncheckedExtrinsic {
        self.sign_nonce(call, System::account_nonce(&self.account))
    }

    fn sign_nonce(&self, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
        let extra = extra(nonce);
        let header = mldsa::Header {
            account: *self.account.as_ref(),
            version: mldsa::VERSION,
            algorithm: mldsa::FIXED_ALGORITHM,
            generation: 0,
            public_key: mldsa::public_key_from_seed(&self.seed).unwrap(),
            next_commitment: self.descriptor.initial_commitment,
        };
        let payload = (&call, &extra, extra.implicit().unwrap()).encode();
        let address = header.sign(&self.seed, &payload, &[0; 32]).unwrap();
        UncheckedExtrinsic::new_signed(
            call,
            Address::Raw(address.encode()),
            Signature::Ed25519(sp_core::ed25519::Signature::from_raw(
                mldsa::CARRIER_SIGNATURE,
            )),
            extra,
        )
    }
}

fn setup() {
    System::set_block_number(1);
    pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
    hashed_auth::TestVerificationWeight::set(Weight::from_parts(10_000_000, 0));
}

fn fund(account: &AccountId) {
    let _ = Balances::make_free_balance_be(account, TaoBalance::new(1_000_000_000_000));
}

fn transfer(destination: &AccountId, amount: u64) -> RuntimeCall {
    RuntimeCall::Balances(BalancesCall::transfer_keep_alive {
        dest: destination.clone().into(),
        value: TaoBalance::new(amount),
    })
}

fn assert_registrationless(account: &AccountId) {
    assert!(!MlDsaAccounts::<Runtime>::contains_key(account));
    assert!(HashedAccounts::accounts(account).is_none());
    assert!(!DerivedAuthorities::<Runtime>::contains_key(account));
    assert!(!EvmAliases::<Runtime>::contains_key(
        HashedAccounts::evm_alias(account)
    ));
    assert_eq!(
        HashedAccounts::authentication_kind(account),
        AuthenticationKind::Ordinary
    );
    assert_eq!(Balances::reserved_balance(account), TaoBalance::new(0));
}

#[test]
fn prefunded_account_spends_without_registration_or_a_sponsor_deposit() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(80);
        let funder = pair(81);
        let funder_account = AccountId::from(funder.public());
        fund(&funder_account);
        assert_ok!(
            Executive::apply_extrinsic(legacy(&funder, transfer(&wallet.account, 10_000_000_000),))
                .unwrap()
        );
        assert_eq!(System::account_nonce(&wallet.account), 0);
        assert_registrationless(&wallet.account);
        assert_eq!(
            Balances::reserved_balance(&funder_account),
            TaoBalance::new(0)
        );

        let destination = AccountId::new([82; 32]);
        let tx = wallet.sign(transfer(&destination, 1_000_000_000));
        let encoded = tx.encode();
        assert_eq!(UncheckedExtrinsic::decode(&mut &encoded[..]).unwrap(), tx);
        let balance = Balances::free_balance(&wallet.account);
        assert!(tx.clone().check(&ChainContext::default()).is_ok());
        assert_eq!(System::account_nonce(&wallet.account), 0);
        assert_eq!(Balances::free_balance(&wallet.account), balance);
        assert_registrationless(&wallet.account);
        assert_ok!(Executive::apply_extrinsic(tx.clone()).unwrap());
        assert_eq!(
            Balances::free_balance(destination),
            TaoBalance::new(1_000_000_000)
        );
        assert_eq!(System::account_nonce(&wallet.account), 1);
        assert_registrationless(&wallet.account);
        assert!(Executive::apply_extrinsic(tx).is_err());
        assert_ok!(Executive::apply_extrinsic(wallet.sign(call())).unwrap());
        assert_eq!(System::account_nonce(&wallet.account), 2);
        assert_eq!(
            frame_system::Account::<Runtime>::get(&wallet.account).sufficients,
            1
        );
        assert_registrationless(&wallet.account);
    });
}

#[test]
fn dispatch_failure_consumes_nonce_but_invalid_proof_does_not() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(83);
        fund(&wallet.account);
        let tx = wallet.sign(transfer(&AccountId::new([84; 32]), u64::MAX));
        let mut invalid = tx.clone();
        let UncheckedExtrinsic::Legacy(ref mut legacy) = invalid;
        legacy.0.function = call();
        let balance = Balances::free_balance(&wallet.account);
        assert!(Executive::apply_extrinsic(invalid).is_err());
        assert_eq!(System::account_nonce(&wallet.account), 0);
        assert_eq!(Balances::free_balance(&wallet.account), balance);
        assert!(Executive::apply_extrinsic(tx.clone()).unwrap().is_err());
        assert_eq!(System::account_nonce(&wallet.account), 1);
        assert!(Balances::free_balance(&wallet.account) < balance);
        assert!(Executive::apply_extrinsic(tx).is_err());
        assert_ok!(Executive::apply_extrinsic(wallet.sign(call())).unwrap());
        assert_eq!(System::account_nonce(&wallet.account), 2);
        assert_registrationless(&wallet.account);
    });
}

#[test]
fn admin_pause_blocks_stateless_auth_without_consuming_the_nonce() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(100);
        fund(&wallet.account);
        let tx = wallet.sign(call());
        let balance = Balances::free_balance(&wallet.account);
        let account = frame_system::Account::<Runtime>::get(&wallet.account);
        assert_ok!(AdminUtils::sudo_set_hashed_accounts_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert!(Executive::apply_extrinsic(tx.clone()).is_err());
        assert_eq!(
            frame_system::Account::<Runtime>::get(&wallet.account),
            account
        );
        assert_eq!(Balances::free_balance(&wallet.account), balance);
        assert_ok!(AdminUtils::sudo_set_hashed_accounts_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_ok!(Executive::apply_extrinsic(tx).unwrap());
        assert_eq!(System::account_nonce(&wallet.account), 1);
        assert_registrationless(&wallet.account);
    });
}

#[test]
fn draining_and_refunding_cannot_reset_consumed_native_nonces() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(85);
        fund(&wallet.account);
        let first = wallet.sign(call());
        assert_ok!(Executive::apply_extrinsic(first.clone()).unwrap());
        let drain = wallet.sign(RuntimeCall::Balances(BalancesCall::transfer_all {
            dest: AccountId::new([86; 32]).into(),
            keep_alive: false,
        }));
        assert_ok!(Executive::apply_extrinsic(drain.clone()).unwrap());
        // Remove any fee refund too, exercising balances' complete reap path.
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            wallet.account.clone().into(),
            TaoBalance::new(0),
        ));
        assert_eq!(Balances::free_balance(&wallet.account), TaoBalance::new(0));
        assert_eq!(System::account_nonce(&wallet.account), 2);
        assert!(frame_system::Account::<Runtime>::contains_key(
            &wallet.account
        ));
        fund(&wallet.account);
        let refunded = Balances::free_balance(&wallet.account);
        for consumed in [first, drain] {
            assert!(Executive::apply_extrinsic(consumed).is_err());
            assert_eq!(System::account_nonce(&wallet.account), 2);
            assert_eq!(Balances::free_balance(&wallet.account), refunded);
        }
        assert_ok!(Executive::apply_extrinsic(wallet.sign(call())).unwrap());
        assert_eq!(System::account_nonce(&wallet.account), 3);
        assert_registrationless(&wallet.account);
    });
}

#[test]
fn exhausted_native_nonce_is_rejected_without_wrapping_or_charging() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(103);
        fund(&wallet.account);
        frame_system::Account::<Runtime>::mutate(&wallet.account, |account| {
            account.nonce = u32::MAX
        });
        let before = frame_system::Account::<Runtime>::get(&wallet.account);
        let tx = wallet.sign_nonce(call(), u32::MAX);
        assert!(
            Executive::validate_transaction(
                sp_runtime::transaction_validity::TransactionSource::External,
                tx.clone(),
                System::parent_hash(),
            )
            .is_err()
        );
        assert_eq!(
            frame_system::Account::<Runtime>::get(&wallet.account),
            before
        );
        assert!(Executive::apply_extrinsic(tx).is_err());
        assert_eq!(
            frame_system::Account::<Runtime>::get(&wallet.account),
            before
        );
        assert_registrationless(&wallet.account);
    });
}

#[test]
fn consecutive_fixed_transactions_have_independent_pool_nonce_tags() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(104);
        fund(&wallet.account);
        let first = wallet.sign_nonce(call(), 0);
        let second = wallet.sign_nonce(call(), 1);
        let validate = |tx| {
            Executive::validate_transaction(
                sp_runtime::transaction_validity::TransactionSource::External,
                tx,
                System::parent_hash(),
            )
            .unwrap()
        };
        let first_validity = validate(first.clone());
        let second_validity = validate(second.clone());
        let first_tag = (&wallet.account, 0u32).encode();
        let second_tag = (&wallet.account, 1u32).encode();
        let obsolete_generation_tag = (b"hashed-generation", &wallet.account, 0u64).encode();
        assert!(first_validity.provides.contains(&first_tag));
        assert!(second_validity.provides.contains(&second_tag));
        assert!(second_validity.requires.contains(&first_tag));
        assert!(!first_validity.provides.contains(&obsolete_generation_tag));
        assert!(!second_validity.provides.contains(&obsolete_generation_tag));
        assert_eq!(System::account_nonce(&wallet.account), 0);
        let before = frame_system::Account::<Runtime>::get(&wallet.account);
        assert!(Executive::apply_extrinsic(second.clone()).is_err());
        // Authorization prepares a sufficient reference before CheckNonce rejects
        // this future transaction. The failed application must roll it all back.
        assert_eq!(
            frame_system::Account::<Runtime>::get(&wallet.account),
            before
        );
        assert_registrationless(&wallet.account);
        assert_ok!(Executive::apply_extrinsic(first).unwrap());
        assert_ok!(Executive::apply_extrinsic(second).unwrap());
        assert_eq!(System::account_nonce(&wallet.account), 2);
        assert_registrationless(&wallet.account);
    });
}

#[test]
fn hostile_hotkey_association_does_not_block_direct_ms_spending() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(87);
        let attacker = pair(88);
        let attacker_account = AccountId::from(attacker.public());
        fund(&attacker_account);
        assert_ok!(
            Executive::apply_extrinsic(legacy(
                &attacker,
                RuntimeCall::SubtensorModule(pallet_subtensor::Call::try_associate_hotkey {
                    hotkey: wallet.account.clone(),
                }),
            ))
            .unwrap()
        );
        assert_eq!(
            pallet_subtensor::Owner::<Runtime>::get(&wallet.account),
            attacker_account
        );
        fund(&wallet.account);
        let destination = AccountId::new([89; 32]);
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(transfer(&destination, 1_000_000_000))).unwrap()
        );
        assert_eq!(
            Balances::free_balance(destination),
            TaoBalance::new(1_000_000_000)
        );
        assert_eq!(System::account_nonce(&wallet.account), 1);
        assert_registrationless(&wallet.account);
    });
}

#[test]
fn ordinary_classical_proxy_can_be_granted_and_execute() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(90);
        fund(&wallet.account);
        let delegate = pair(91);
        let delegate_account = AccountId::from(delegate.public());
        fund(&delegate_account);
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Proxy(
                pallet_proxy::Call::add_proxy {
                    delegate: delegate_account.clone().into(),
                    proxy_type: ProxyType::Any,
                    delay: 0,
                },
            )))
            .unwrap()
        );
        let destination = AccountId::new([92; 32]);
        assert_ok!(
            Executive::apply_extrinsic(legacy(
                &delegate,
                RuntimeCall::Proxy(pallet_proxy::Call::proxy {
                    real: wallet.account.clone().into(),
                    force_proxy_type: Some(ProxyType::Any),
                    call: Box::new(transfer(&destination, 1_000_000_000)),
                }),
            ))
            .unwrap()
        );
        assert_eq!(
            Balances::free_balance(destination),
            TaoBalance::new(1_000_000_000)
        );
        assert_eq!(System::account_nonce(&wallet.account), 1);
        assert!(!MlDsaAccounts::<Runtime>::contains_key(&wallet.account));
        assert!(!HashedAccounts::is_protected(&wallet.account));
    });
}

#[test]
fn ordinary_multisig_accepts_ms_approval_without_protecting_the_composite() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(93);
        fund(&wallet.account);
        let other = pair(94);
        let other_account = AccountId::from(other.public());
        fund(&other_account);
        let mut members = vec![wallet.account.clone(), other_account.clone()];
        members.sort();
        let composite = Multisig::multi_account_id(&members, 2);
        fund(&composite);
        let destination = AccountId::new([95; 32]);
        let inner = transfer(&destination, 1_000_000_000);
        let hash = sp_io::hashing::blake2_256(&inner.encode());
        let max_weight = inner.get_dispatch_info().total_weight();
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Multisig(
                pallet_multisig::Call::approve_as_multi {
                    threshold: 2,
                    other_signatories: vec![other_account.clone()],
                    maybe_timepoint: None,
                    call_hash: hash,
                    max_weight,
                },
            )))
            .unwrap()
        );
        let pending = pallet_multisig::Multisigs::<Runtime>::get(&composite, hash).unwrap();
        assert_ok!(
            Executive::apply_extrinsic(legacy(
                &other,
                RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
                    threshold: 2,
                    other_signatories: vec![wallet.account.clone()],
                    maybe_timepoint: Some(pending.when),
                    call: Box::new(inner),
                    max_weight,
                }),
            ))
            .unwrap()
        );
        assert_eq!(
            Balances::free_balance(destination),
            TaoBalance::new(1_000_000_000)
        );
        assert!(!pallet_multisig::Multisigs::<Runtime>::contains_key(
            &composite, hash
        ));
        assert_registrationless(&wallet.account);
        assert_registrationless(&composite);
    });
}

#[test]
fn ordinary_derivative_and_pure_proxy_creation_need_no_protected_registration() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(96);
        fund(&wallet.account);
        let child = Utility::derivative_account_id(wallet.account.clone(), 7).unwrap();
        fund(&child);
        let destination = AccountId::new([97; 32]);
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Utility(
                pallet_utility::Call::as_derivative {
                    index: 7,
                    call: Box::new(transfer(&destination, 1_000_000_000)),
                },
            )))
            .unwrap()
        );
        assert_eq!(
            Balances::free_balance(destination),
            TaoBalance::new(1_000_000_000)
        );
        assert_registrationless(&child);
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Proxy(
                pallet_proxy::Call::create_pure {
                    proxy_type: ProxyType::Any,
                    delay: 0,
                    index: 8,
                },
            )))
            .unwrap()
        );
        let pure = System::events()
            .iter()
            .find_map(|record| match &record.event {
                RuntimeEvent::Proxy(pallet_proxy::Event::PureCreated { pure, who, .. })
                    if who == &wallet.account =>
                {
                    Some(pure.clone())
                }
                _ => None,
            })
            .unwrap();
        assert!(!DerivedAuthorities::<Runtime>::contains_key(&pure));
        assert!(!EvmAliases::<Runtime>::contains_key(
            HashedAccounts::evm_alias(&pure)
        ));
        assert_eq!(Proxy::proxies(pure).0[0].delegate, wallet.account);
        assert!(!MlDsaAccounts::<Runtime>::contains_key(&wallet.account));
    });
}

#[test]
fn safe_ms_multisig_requires_the_quorum_without_registration() {
    ext().execute_with(|| {
        setup();
        let first = Wallet::new(121);
        let second = Wallet::new(122);
        fund(&first.account);
        fund(&second.account);
        let mut members = vec![first.account.clone(), second.account.clone()];
        members.sort();
        let composite = Multisig::safe_multi_account_id(&members, 2).unwrap();
        assert!(mldsa::rejects_legacy_public_keys(composite.as_ref()));
        assert_ne!(composite, Multisig::multi_account_id(&members, 2));
        fund(&composite);
        let destination = AccountId::new([123; 32]);
        let inner = transfer(&destination, 1_000_000_000);
        let hash = sp_io::hashing::blake2_256(&inner.encode());
        let max_weight = inner.get_dispatch_info().total_weight();
        assert_ok!(
            Executive::apply_extrinsic(first.sign(RuntimeCall::Multisig(
                pallet_multisig::Call::approve_as_multi_safe {
                    threshold: 2,
                    other_signatories: vec![second.account.clone()],
                    maybe_timepoint: None,
                    call_hash: hash,
                    max_weight,
                },
            )))
            .unwrap()
        );
        let pending = pallet_multisig::Multisigs::<Runtime>::get(&composite, hash).unwrap();
        assert_eq!(
            pending.approvals.as_slice(),
            core::slice::from_ref(&first.account)
        );
        assert_eq!(Balances::free_balance(&destination), TaoBalance::new(0));
        assert_eq!(Balances::reserved_balance(&first.account), pending.deposit);
        assert_ok!(
            Executive::apply_extrinsic(second.sign(RuntimeCall::Multisig(
                pallet_multisig::Call::as_multi_safe {
                    threshold: 2,
                    other_signatories: vec![first.account.clone()],
                    maybe_timepoint: Some(pending.when),
                    call: Box::new(inner),
                    max_weight,
                },
            )))
            .unwrap()
        );
        assert_eq!(
            Balances::free_balance(&destination),
            TaoBalance::new(1_000_000_000)
        );
        assert!(!pallet_multisig::Multisigs::<Runtime>::contains_key(
            &composite, hash
        ));
        for account in [&first.account, &second.account, &composite] {
            assert_registrationless(account);
        }
    });
}

#[test]
fn safe_ms_derivative_and_pure_proxy_use_full_width_authority() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(124);
        fund(&wallet.account);
        let child = Utility::safe_derivative_account_id(wallet.account.clone(), 7).unwrap();
        assert!(mldsa::rejects_legacy_public_keys(child.as_ref()));
        fund(&child);
        let destination = AccountId::new([125; 32]);
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Utility(
                pallet_utility::Call::as_safe_derivative {
                    index: 7,
                    call: Box::new(transfer(&destination, 1_000_000_000)),
                },
            )))
            .unwrap()
        );
        assert_eq!(
            Balances::free_balance(&destination),
            TaoBalance::new(1_000_000_000)
        );
        assert_registrationless(&child);
        let height = System::block_number();
        let ext_index = System::extrinsic_index().unwrap_or_default();
        let pure = Proxy::safe_pure_account(
            &wallet.account,
            &ProxyType::Any,
            8,
            Some((height, ext_index)),
        )
        .unwrap();
        assert!(mldsa::rejects_legacy_public_keys(pure.as_ref()));
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Proxy(
                pallet_proxy::Call::create_safe_pure {
                    proxy_type: ProxyType::Any,
                    delay: 0,
                    index: 8,
                },
            )))
            .unwrap()
        );
        let (delegates, deposit) = Proxy::proxies(pure.clone());
        assert_eq!(delegates[0].delegate, wallet.account);
        assert_eq!(Balances::reserved_balance(&wallet.account), deposit);
        assert!(!DerivedAuthorities::<Runtime>::contains_key(&pure));
        assert!(!EvmAliases::<Runtime>::contains_key(
            HashedAccounts::evm_alias(&pure)
        ));
        fund(&pure);
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Proxy(
                pallet_proxy::Call::proxy {
                    real: pure.clone().into(),
                    force_proxy_type: Some(ProxyType::Any),
                    call: Box::new(transfer(&destination, 1_000_000_000)),
                },
            )))
            .unwrap()
        );
        assert_eq!(
            Balances::free_balance(&destination),
            TaoBalance::new(2_000_000_000)
        );
        // Move funds before killing the pure, just as for the legacy lifecycle.
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Proxy(
                pallet_proxy::Call::proxy {
                    real: pure.clone().into(),
                    force_proxy_type: Some(ProxyType::Any),
                    call: Box::new(RuntimeCall::Balances(BalancesCall::transfer_all {
                        dest: wallet.account.clone().into(),
                        keep_alive: false,
                    })),
                },
            )))
            .unwrap()
        );
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Proxy(
                pallet_proxy::Call::proxy {
                    real: pure.clone().into(),
                    force_proxy_type: Some(ProxyType::Any),
                    call: Box::new(RuntimeCall::Proxy(pallet_proxy::Call::kill_safe_pure {
                        spawner: wallet.account.clone().into(),
                        proxy_type: ProxyType::Any,
                        index: 8,
                        height,
                        ext_index,
                    })),
                },
            )))
            .unwrap()
        );
        assert!(Proxy::proxies(pure.clone()).0.is_empty());
        assert_registrationless(&wallet.account);
        assert_registrationless(&pure);
    });
}

#[test]
fn native_evm_keeps_ordinary_separate_backing_balance_and_nonce() {
    use pallet_evm::{AddressMapping, FeeCalculator};
    use sp_core::{H160, U256};
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(98);
        fund(&wallet.account);
        let source = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&wallet.account)[..20]);
        let backing = evm_origin::HashedAddressMapping::into_account_id(source);
        assert_eq!(
            backing,
            pallet_evm::HashedAddressMapping::<sp_runtime::traits::BlakeTwo256>::into_account_id(
                source
            )
        );
        assert_ne!(backing, wallet.account);
        // Ordinary native funding of the historical EVM backing address.
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(transfer(&backing, 10_000_000_000))).unwrap()
        );
        assert_eq!(System::account_nonce(&wallet.account), 1);
        assert_eq!(EVM::account_basic(&source).0.nonce, U256::zero());
        let target = H160::repeat_byte(0x42);
        let destination = evm_origin::HashedAddressMapping::into_account_id(target);
        let before = Balances::free_balance(&backing);
        pallet_evm::DisableWhitelistCheck::<Runtime>::put(true);
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::EVM(pallet_evm::Call::call {
                source,
                target,
                input: vec![],
                value: U256::from(1_000_000_000_u64) * U256::from(EVM_TO_SUBSTRATE_DECIMALS),
                gas_limit: 100_000,
                max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
                max_priority_fee_per_gas: None,
                nonce: Some(U256::zero()),
                access_list: vec![],
                authorization_list: vec![],
            },)))
            .unwrap()
        );
        assert_eq!(
            Balances::free_balance(destination),
            TaoBalance::new(1_000_000_000)
        );
        assert!(Balances::free_balance(&backing) < before - TaoBalance::new(1_000_000_000));
        assert_eq!(System::account_nonce(&wallet.account), 2);
        assert_eq!(EVM::account_basic(&source).0.nonce, U256::one());
        assert!(evm_origin::HashedAddressMapping::is_ethereum_authority_allowed(source));
        assert_registrationless(&wallet.account);
    });
}

#[test]
fn rotating_profile_still_requires_registration_and_keeps_generation_state() {
    with_profiles(|| {
        setup();
        let descriptor = descriptor(99);
        let account = AccountId::new(mldsa::account_id(&descriptor));
        fund(&account);
        let before = Balances::free_balance(&account);
        let unregistered = sign_with_extra(99, 0, call(), extra(0));
        assert!(Executive::apply_extrinsic(unregistered).is_err());
        assert_eq!(Balances::free_balance(&account), before);
        assert_eq!(System::account_nonce(&account), 0);
        let account = register(99);
        let alias = HashedAccounts::evm_alias(&account);
        assert_eq!(EvmAliases::<Runtime>::get(alias), Some(account.clone()));
        assert_ok!(Executive::apply_extrinsic(sign(99, call())).unwrap());
        assert_eq!(
            MlDsaAccounts::<Runtime>::get(&account).unwrap().generation,
            1
        );
        assert_eq!(System::account_nonce(&account), 2);
        assert_eq!(EvmAliases::<Runtime>::get(alias), Some(account.clone()));
        assert!(HashedAccounts::is_protected(&account));
    });
}

#[test]
fn unfunded_fixed_pq_is_rejected_before_stateless_curve_or_signature_checks() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(112);
        // Corrupt the header account/pubkey binding AND signature so that if
        // `is_valid_stateless` or ML-DSA verification ran, it would return `BadProof`.
        let forge_for = |call: RuntimeCall| {
            let mut tx = wallet.sign(call);
            let UncheckedExtrinsic::Legacy(ref mut legacy) = tx;
            let Preamble::Signed(Address::Raw(raw), _, _) = &mut legacy.0.preamble else {
                panic!("raw fixed ML-DSA signer");
            };
            // Mutate public key bytes (offset 42..1994) and signature tail without changing account[0..32].
            raw[100] ^= 0xff;
            *raw.last_mut().unwrap() ^= 0xff;
            tx
        };

        // 1. Unfunded Pays::Yes call fails with Payment before `is_valid_stateless` (which would return BadProof).
        assert_eq!(
            forge_for(call()).check(&ChainContext::default()).err(),
            Some(InvalidTransaction::Payment.into())
        );

        // 2. Unfunded unbacked Pays::No calls (unregistered set_weights, empty batch, inherent) are rejected before BadProof.
        let unbacked_set_weights =
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_weights {
                netuid: NetUid::from(1),
                dests: vec![0],
                weights: vec![1],
                version_key: 0,
            });
        assert!(matches!(
            forge_for(unbacked_set_weights)
                .check(&ChainContext::default())
                .err(),
            Some(
                sp_runtime::transaction_validity::TransactionValidityError::Invalid(
                    InvalidTransaction::Custom(_) | InvalidTransaction::Payment
                )
            )
        ));
        let empty_batch = RuntimeCall::Utility(pallet_utility::Call::batch { calls: vec![] });
        assert_eq!(
            forge_for(empty_batch).check(&ChainContext::default()).err(),
            Some(InvalidTransaction::Payment.into())
        );
        let inherent_call = RuntimeCall::Timestamp(pallet_timestamp::Call::set { now: 1 });
        assert_eq!(
            forge_for(inherent_call)
                .check(&ChainContext::default())
                .err(),
            Some(InvalidTransaction::Payment.into())
        );

        // 3. Oversized call exceeding BlockLength fails with ExhaustsResources before crypto even when funded.
        fund(&wallet.account);
        let max_len = *<Runtime as frame_system::Config>::BlockLength::get()
            .max
            .get(frame_support::dispatch::DispatchClass::Normal) as usize;
        let oversized = RuntimeCall::System(SystemCall::remark {
            remark: vec![0u8; max_len],
        });
        assert_eq!(
            forge_for(oversized).check(&ChainContext::default()).err(),
            Some(InvalidTransaction::ExhaustsResources.into())
        );
    });
}

#[test]
fn fixed_pq_zero_tao_real_pays_fee_and_registered_hotkey_still_admit() {
    ext().execute_with(|| {
        setup();
        // A fixed PQ delegate with zero TAO (existing sufficient reference) can execute via RealPaysFee.
        let delegate = Wallet::new(113);
        let real = AccountId::from(pair(114).public());
        fund(&real);
        System::inc_sufficients(&delegate.account);
        assert_eq!(
            Balances::free_balance(&delegate.account),
            TaoBalance::new(0)
        );
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(real.clone()),
            delegate.account.clone().into(),
            ProxyType::Any,
            0
        ));
        assert_ok!(Proxy::set_real_pays_fee(
            RuntimeOrigin::signed(real.clone()),
            delegate.account.clone().into(),
            true
        ));
        let proxied = RuntimeCall::Proxy(pallet_proxy::Call::proxy {
            real: real.clone().into(),
            force_proxy_type: None,
            call: Box::new(call()),
        });
        assert_ok!(Executive::apply_extrinsic(delegate.sign(proxied)).unwrap());
        assert_eq!(System::account_nonce(&delegate.account), 1);

        // An unfunded delegate lacking providers, sufficients, and StakingHotkeys must be
        // rejected with Payment before PQ verification even when real pays the fee.
        let unbacked_delegate = Wallet::new(129);
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(real.clone()),
            unbacked_delegate.account.clone().into(),
            ProxyType::Any,
            0
        ));
        assert_ok!(Proxy::set_real_pays_fee(
            RuntimeOrigin::signed(real.clone()),
            unbacked_delegate.account.clone().into(),
            true
        ));
        let mut forged_sponsored =
            unbacked_delegate.sign(RuntimeCall::Proxy(pallet_proxy::Call::proxy {
                real: real.clone().into(),
                force_proxy_type: None,
                call: Box::new(call()),
            }));
        let UncheckedExtrinsic::Legacy(ref mut legacy) = forged_sponsored;
        let Preamble::Signed(Address::Raw(raw), _, _) = &mut legacy.0.preamble else {
            panic!("raw fixed ML-DSA signer");
        };
        *raw.last_mut().unwrap() ^= 0xff;
        assert_eq!(
            forged_sponsored.check(&ChainContext::default()).err(),
            Some(InvalidTransaction::Payment.into())
        );

        // A zero-TAO fixed PQ hotkey registered on a subnet can still pass check() for `Pays::No` `serve_axon`.
        let hotkey = Wallet::new(115);
        let netuid = NetUid::from(7);
        SubtensorModule::init_new_network(netuid, 100);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &real,
            &hotkey.account
        ));
        assert_ok!(SubtensorModule::register_neuron(netuid, &hotkey.account));
        assert_eq!(Balances::free_balance(&hotkey.account), TaoBalance::new(0));
        let serve = RuntimeCall::SubtensorModule(pallet_subtensor::Call::serve_axon {
            netuid,
            version: 1,
            ip: 0x0102_0304u128,
            port: 8080,
            ip_type: 4,
            protocol: 0,
            placeholder1: 0,
            placeholder2: 0,
        });
        assert!(hotkey.sign(serve).check(&ChainContext::default()).is_ok());
    });
}

#[test]
fn drained_fixed_pq_with_nonce_retention_still_enforces_fee_free_guards() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(116);
        let sink = AccountId::new([117; 32]);
        fund(&wallet.account);
        // Drain the account completely; its nonce-retention `sufficients` ref remains > 0.
        assert_ok!(
            Executive::apply_extrinsic(wallet.sign(RuntimeCall::Balances(
                BalancesCall::transfer_all {
                    dest: sink.into(),
                    keep_alive: false,
                },
            )))
            .unwrap()
        );
        assert_eq!(Balances::free_balance(&wallet.account), TaoBalance::new(0));
        assert!(System::account(&wallet.account).sufficients > 0);
        assert_eq!(System::account_nonce(&wallet.account), 1);

        let forge_for = |call: RuntimeCall| {
            let mut tx = wallet.sign(call);
            let UncheckedExtrinsic::Legacy(ref mut legacy) = tx;
            let Preamble::Signed(Address::Raw(raw), _, _) = &mut legacy.0.preamble else {
                panic!("raw fixed ML-DSA signer");
            };
            raw[100] ^= 0xff;
            *raw.last_mut().unwrap() ^= 0xff;
            tx
        };

        // Empty batch (`Pays::No`) must be rejected BEFORE PQ verification even with sufficients > 0.
        let empty_batch = RuntimeCall::Utility(pallet_utility::Call::batch { calls: vec![] });
        assert_eq!(
            forge_for(empty_batch).check(&ChainContext::default()).err(),
            Some(InvalidTransaction::Payment.into())
        );

        // Unguarded inherent (`Pays::No`) must be rejected BEFORE PQ verification.
        let inherent_call = RuntimeCall::Timestamp(pallet_timestamp::Call::set { now: 1 });
        assert_eq!(
            forge_for(inherent_call)
                .check(&ChainContext::default())
                .err(),
            Some(InvalidTransaction::Payment.into())
        );

        // Unauthorized `set_weights` (`Pays::No`) must be rejected BEFORE PQ verification.
        let unbacked_set_weights =
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_weights {
                netuid: NetUid::from(1),
                dests: vec![0],
                weights: vec![1],
                version_key: 0,
            });
        assert!(matches!(
            forge_for(unbacked_set_weights)
                .check(&ChainContext::default())
                .err(),
            Some(
                sp_runtime::transaction_validity::TransactionValidityError::Invalid(
                    InvalidTransaction::Custom(_) | InvalidTransaction::Payment
                )
            )
        ));

        // Non-sudo caller submitting `Sudo::sudo` must fail with BadSigner before BadProof.
        let bad_sudo = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
            call: Box::new(call()),
        });
        assert_eq!(
            forge_for(bad_sudo).check(&ChainContext::default()).err(),
            Some(InvalidTransaction::BadSigner.into())
        );
    });
}

#[test]
fn fixed_pq_alpha_fallback_checks_usable_alpha_affordability_before_verification() {
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(118);
        let hotkey = AccountId::new([119; 32]);
        let other_hotkey = AccountId::new([120; 32]);
        let netuid = NetUid::from(9);
        SubtensorModule::init_new_network(netuid, 100);
        pallet_subtensor::SubtokenEnabled::<Runtime>::insert(netuid, true);
        pallet_subtensor::SubnetTAO::<Runtime>::insert(netuid, TaoBalance::new(100_000_000_000));
        pallet_subtensor::SubnetAlphaIn::<Runtime>::insert(
            netuid,
            subtensor_runtime_common::AlphaBalance::from(100_000_000_000u64),
        );
        // Zero TAO balance, but `StakingHotkeys` populated with only 1 rao of dust alpha.
        assert_eq!(Balances::free_balance(&wallet.account), TaoBalance::new(0));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &wallet.account,
            &hotkey
        ));
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &wallet.account,
            netuid,
            subtensor_runtime_common::AlphaBalance::from(1u64),
        );
        assert!(
            pallet_subtensor::StakingHotkeys::<Runtime>::decode_len(&wallet.account).unwrap_or(0)
                > 0
        );

        let forge_for = |call: RuntimeCall| {
            let mut tx = wallet.sign(call);
            let UncheckedExtrinsic::Legacy(ref mut legacy) = tx;
            let Preamble::Signed(Address::Raw(raw), _, _) = &mut legacy.0.preamble else {
                panic!("raw fixed ML-DSA signer");
            };
            // Flip only the signature tail so public-key/account binding passes and PQ verify runs.
            *raw.last_mut().unwrap() ^= 0xff;
            tx
        };

        // 1. Dust alpha cannot cover `min_fee`: rejected with Payment before BadProof.
        let remove_dust = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey: hotkey.clone(),
            netuid,
            amount_unstaked: subtensor_runtime_common::AlphaBalance::from(1u64),
        });
        assert_eq!(
            forge_for(remove_dust.clone())
                .check(&ChainContext::default())
                .err(),
            Some(InvalidTransaction::Payment.into())
        );
        let unstake_all_dust = RuntimeCall::SubtensorModule(pallet_subtensor::Call::unstake_all {
            hotkey: hotkey.clone(),
        });
        assert_eq!(
            forge_for(unstake_all_dust.clone())
                .check(&ChainContext::default())
                .err(),
            Some(InvalidTransaction::Payment.into())
        );

        // 2. Targeting an unrelated hotkey also fails with Payment before BadProof.
        let remove_wrong_hk = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey: other_hotkey,
            netuid,
            amount_unstaked: subtensor_runtime_common::AlphaBalance::from(1u64),
        });
        assert_eq!(
            forge_for(remove_wrong_hk)
                .check(&ChainContext::default())
                .err(),
            Some(InvalidTransaction::Payment.into())
        );

        // 3. Once the position has enough usable alpha to cover `min_fee`, pre-admission
        // passes and the corrupted proof reaches PQ verification (`BadProof`).
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &wallet.account,
            netuid,
            subtensor_runtime_common::AlphaBalance::from(10_000_000_000u64),
        );
        assert_eq!(
            forge_for(remove_dust).check(&ChainContext::default()).err(),
            Some(InvalidTransaction::BadProof.into())
        );
        assert_eq!(
            forge_for(unstake_all_dust)
                .check(&ChainContext::default())
                .err(),
            Some(InvalidTransaction::BadProof.into())
        );
    });
}

#[test]
fn fixed_pq_pre_admission_prices_exact_validation_fee_and_caps_alpha_scan() {
    use frame_support::traits::Currency;
    ext().execute_with(|| {
        setup();
        let wallet = Wallet::new(126);
        let test_call = call();
        let tx = wallet.sign(test_call.clone());
        let encoded_len = u32::try_from(tx.encode().len()).unwrap();
        let info = tx.get_dispatch_info();
        let discount = <Runtime as crate::transaction_payment_wrapper::FeeWeightDiscount<
            RuntimeCall,
        >>::fee_weight_discount(&test_call, &info);
        let fee_info = crate::transaction_payment_wrapper::fee_dispatch_info(&info, discount);
        let exact_fee = pallet_transaction_payment::Pallet::<Runtime>::compute_fee(
            encoded_len,
            &fee_info,
            TaoBalance::new(0),
        );
        assert!(exact_fee > TaoBalance::new(0));
        let ed = <Runtime as pallet_balances::Config>::ExistentialDeposit::get();

        let forge = || {
            let mut forged = tx.clone();
            let UncheckedExtrinsic::Legacy(ref mut legacy) = forged;
            let Preamble::Signed(Address::Raw(raw), _, _) = &mut legacy.0.preamble else {
                panic!("raw fixed ML-DSA signer");
            };
            // Flip only the signature tail so public-key/account binding passes and PQ verify runs.
            *raw.last_mut().unwrap() ^= 0xff;
            forged
        };

        // 1 rao short of the exact validation fee must fail with Payment BEFORE BadProof.
        let _ = Balances::make_free_balance_be(
            &wallet.account,
            ed.saturating_add(exact_fee)
                .saturating_sub(TaoBalance::new(1)),
        );
        assert_eq!(
            forge().check(&ChainContext::default()).err(),
            Some(InvalidTransaction::Payment.into())
        );

        // With the exact validation fee + ED, pre-admission passes and reaches PQ verification.
        let _ = Balances::make_free_balance_be(&wallet.account, ed.saturating_add(exact_fee));
        assert_eq!(
            forge().check(&ChainContext::default()).err(),
            Some(InvalidTransaction::BadProof.into())
        );

        // Alpha scan cap: when a hotkey has more than MAX_ALPHA_PRE_ADMIT_SCAN
        // disabled-subtoken entries plus one eligible subnet, pre-admission stops
        // lazily at the cap and defers to authenticated validation so:
        // - forged submissions still fail PQ verification (`BadProof`) without a
        //   full pre-auth storage walk, AND
        // - validly signed alpha-funded `unstake_all` calls are NOT blocked.
        let alpha_wallet = Wallet::new(127);
        let hotkey = AccountId::new([128; 32]);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &alpha_wallet.account,
            &hotkey
        ));
        let cap = subtensor_transaction_fee::MAX_ALPHA_PRE_ADMIT_SCAN as u16;
        for i in 0..=cap {
            let netuid = NetUid::from(20u16.saturating_add(i));
            SubtensorModule::init_new_network(netuid, 100);
            pallet_subtensor::SubtokenEnabled::<Runtime>::insert(netuid, false);
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &alpha_wallet.account,
                netuid,
                subtensor_runtime_common::AlphaBalance::from(1u64),
            );
        }
        let active_netuid = NetUid::from(20u16.saturating_add(cap).saturating_add(1));
        SubtensorModule::init_new_network(active_netuid, 100);
        pallet_subtensor::SubtokenEnabled::<Runtime>::insert(active_netuid, true);
        if let Some(subnet_account) = SubtensorModule::get_subnet_account_id(active_netuid) {
            let _ = Balances::make_free_balance_be(
                &subnet_account,
                ed.saturating_add(TaoBalance::new(100_000_000_000)),
            );
        }
        pallet_subtensor::SubnetTAO::<Runtime>::insert(
            active_netuid,
            TaoBalance::new(100_000_000_000),
        );
        pallet_subtensor::SubnetAlphaIn::<Runtime>::insert(
            active_netuid,
            subtensor_runtime_common::AlphaBalance::from(100_000_000_000u64),
        );
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &alpha_wallet.account,
            active_netuid,
            subtensor_runtime_common::AlphaBalance::from(10_000_000_000u64),
        );

        let forge_alpha = |call: RuntimeCall| {
            let mut forged = alpha_wallet.sign(call);
            let UncheckedExtrinsic::Legacy(ref mut legacy) = forged;
            let Preamble::Signed(Address::Raw(raw), _, _) = &mut legacy.0.preamble else {
                panic!("raw fixed ML-DSA signer");
            };
            // Flip only the signature tail so public-key/account binding passes and PQ verify runs.
            *raw.last_mut().unwrap() ^= 0xff;
            forged
        };

        let unstake_all = RuntimeCall::SubtensorModule(pallet_subtensor::Call::unstake_all {
            hotkey: hotkey.clone(),
        });
        assert_eq!(
            subtensor_transaction_fee::SubtensorTxFeeHandler::<
                Balances,
                subtensor_transaction_fee::TransactionFeeHandler<Runtime>,
            >::can_pre_admit_alpha_fee::<Runtime>(
                &alpha_wallet.account, &unstake_all, exact_fee,
            ),
            subtensor_transaction_fee::AlphaPreAdmit::Inconclusive
        );
        let explicit_remove = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey,
            netuid: active_netuid,
            amount_unstaked: subtensor_runtime_common::AlphaBalance::from(1u64),
        });
        assert_eq!(
            subtensor_transaction_fee::SubtensorTxFeeHandler::<
                Balances,
                subtensor_transaction_fee::TransactionFeeHandler<Runtime>,
            >::can_pre_admit_alpha_fee::<Runtime>(
                &alpha_wallet.account,
                &explicit_remove,
                exact_fee,
            ),
            subtensor_transaction_fee::AlphaPreAdmit::Eligible
        );
        // Forged submissions hit BadProof without running full pre-auth scan.
        assert_eq!(
            forge_alpha(unstake_all.clone())
                .check(&ChainContext::default())
                .err(),
            Some(InvalidTransaction::BadProof.into())
        );
        assert_eq!(
            forge_alpha(explicit_remove)
                .check(&ChainContext::default())
                .err(),
            Some(InvalidTransaction::BadProof.into())
        );
        // Validly signed alpha-funded `unstake_all` succeeds via authenticated fallback.
        assert_ok!(Executive::apply_extrinsic(alpha_wallet.sign(unstake_all)).unwrap());
        assert!(Balances::free_balance(&alpha_wallet.account) > TaoBalance::new(0));
    });
}
