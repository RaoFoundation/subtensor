//! End-to-end runtime coverage verifying that during `EcFrozen`, classical wallets are only
//! blocked from moving funds (including inside wrappers and WASM contracts), while PQ, hashed,
//! and rotating wallets keep full capabilities.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::arithmetic_side_effects
)]

use codec::Encode;
use frame_support::{assert_ok, traits::Contains};
use node_subtensor_runtime::{
    Address, Balances, BuildStorage, ContractCallFilter, Executive, HashedAccounts, PqKeys,
    Runtime, RuntimeCall, RuntimeEvent, RuntimeGenesisConfig, RuntimeOrigin, SignedPayload,
    SubtensorModule, System, TxExtension, UncheckedExtrinsic, check_mortality, check_nonce,
    check_nonzero_sender, sudo_wrapper, transaction_payment_wrapper,
};
use pallet_contracts::chain_extension::ChainExtension;
use pallet_evm::{AddressMapping, FeeCalculator};
use pallet_pq_keys::{
    PQ_TRANSACTION_CONTEXT, PqAuthorization, PqScheme, ml_dsa_65_public_from_seed, sign_ml_dsa_65,
    with_pq_authorization,
};
use sp_core::{H160, H256, Pair, U256, ed25519, sr25519};
use sp_runtime::{
    AccountId32 as AccountId,
    generic::Era,
    traits::TransactionExtension,
    transaction_validity::{InvalidTransaction, TransactionSource, TransactionValidityError},
};
use subtensor_chain_extensions::FreezeGatedSubtensorChainExtension;
use subtensor_hashed::{Descriptor, Scheme, SignerAddress, account_id, key_commitment, mldsa};
use subtensor_runtime_common::{AlphaBalance, NetUid, ProxyType, Signature, TaoBalance};

const FUND: TaoBalance = TaoBalance::new(10_000_000_000_000_000);
const CONTRACT_GAS: frame_support::weights::Weight =
    frame_support::weights::Weight::from_parts(100_000_000_000, 10_000_000);

fn bittensor_wasm() -> Vec<u8> {
    include_bytes!("../../ts-tests/ink/bittensor.wasm").to_vec()
}

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .expect("runtime genesis")
        .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        pallet_evm_chain_id::ChainId::<Runtime>::put(964);
        pallet_evm::DisableWhitelistCheck::<Runtime>::put(true);
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
    });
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
            transaction_payment_wrapper::ChargeTransactionPaymentWrapper::new(TaoBalance::ZERO),
            sudo_wrapper::SudoTransactionExtension::new(),
            pallet_shield::CheckShieldedTxValidity::new(),
            pallet_subtensor::SubtensorTransactionExtension::new(),
            pallet_drand::drand_priority::DrandPriority::new(),
            pallet_pq_keys::CheckPqBinding::new(),
        ),
        frame_metadata_hash_extension::CheckMetadataHash::new(false),
    )
}

fn ec_signed(pair: &sr25519::Pair, call: RuntimeCall) -> UncheckedExtrinsic {
    let signer = AccountId::from(pair.public());
    let ext = extension(System::account_nonce(&signer));
    let signature = SignedPayload::new(call.clone(), ext.clone())
        .expect("valid signed payload")
        .using_encoded(|payload| pair.sign(payload));
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer),
        Signature::Sr25519(signature),
        ext,
    )
}

fn pq_signed(signer: AccountId, seed: &[u8; 32], call: RuntimeCall) -> UncheckedExtrinsic {
    let nonce = System::account_nonce(&signer);
    let ext = extension(nonce);
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &ext,
        ext.implicit().expect("implicit"),
    )
        .encode();
    let salt = [u8::try_from(nonce).unwrap_or(1); 32];
    let sig =
        sign_ml_dsa_65(seed, &payload, PQ_TRANSACTION_CONTEXT, &salt).expect("ML-DSA signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer.clone()),
        Signature::PqMlDsa65 {
            signer,
            sig: sig.to_vec().try_into().expect("bounded sig"),
        },
        ext,
    )
}

fn hashed_mldsa_signed(
    account: &AccountId,
    seed: &[u8; 32],
    algorithm: u8,
    generation: u64,
    public_key: [u8; mldsa::PUBLIC_KEY_LEN],
    next_commitment: [u8; 32],
    call: RuntimeCall,
) -> UncheckedExtrinsic {
    let ext = extension(System::account_nonce(account));
    let header = mldsa::Header {
        account: *AsRef::<[u8; 32]>::as_ref(account),
        version: mldsa::VERSION,
        algorithm,
        generation,
        public_key,
        next_commitment,
    };
    let payload = (&call, &ext, ext.implicit().expect("implicit")).encode();
    let address = header
        .sign(seed, &payload, &[0u8; 32])
        .expect("hashed ML-DSA signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Raw(address.encode()),
        Signature::Ed25519(ed25519::Signature::from_raw(mldsa::CARRIER_SIGNATURE)),
        ext,
    )
}

fn rotating_sr25519_signed(
    account: &AccountId,
    active_pair: &sr25519::Pair,
    generation: u64,
    next_commitment: [u8; 32],
    call: RuntimeCall,
) -> UncheckedExtrinsic {
    let ext = extension(System::account_nonce(account));
    let address = SignerAddress {
        account: *AsRef::<[u8; 32]>::as_ref(account),
        version: subtensor_hashed::VERSION,
        scheme: Scheme::Sr25519,
        generation,
        public_key: active_pair.public().0,
        next_commitment,
    };
    let payload = (&call, &ext, ext.implicit().expect("implicit")).encode();
    let digest = address.signing_hash(&payload);
    let sig = active_pair.sign(&digest);
    UncheckedExtrinsic::new_signed(
        call,
        Address::Raw(address.encode()),
        Signature::Sr25519(sig),
        ext,
    )
}

fn validate(
    xt: UncheckedExtrinsic,
) -> Result<sp_runtime::transaction_validity::ValidTransaction, TransactionValidityError> {
    Executive::validate_transaction(TransactionSource::External, xt, System::parent_hash())
}

fn apply_ok(xt: UncheckedExtrinsic, label: &str) {
    validate(xt.clone()).unwrap_or_else(|e| panic!("{label} validate failed: {e:?}"));
    Executive::apply_extrinsic(xt)
        .unwrap_or_else(|e| panic!("{label} apply failed: {e:?}"))
        .unwrap_or_else(|e| panic!("{label} dispatch failed: {e:?}"));
}

fn assert_invalid_call(xt: UncheckedExtrinsic, label: &str) {
    assert_eq!(
        validate(xt.clone()),
        Err(InvalidTransaction::Call.into()),
        "{label}"
    );
    assert_eq!(
        Executive::apply_extrinsic(xt),
        Err(InvalidTransaction::Call.into()),
        "{label}"
    );
}

/// Registers a fresh subnet owned by `owner` and a staked validator `hotkey`, returning
/// `(netuid, stake_amount)`.
fn setup_subnet(
    owner: &AccountId,
    owner_hotkey: &AccountId,
    hotkey_coldkey: &AccountId,
    hotkey: &AccountId,
) -> (NetUid, TaoBalance) {
    let lock_cost = SubtensorModule::get_network_lock_cost();
    let _ = Balances::make_free_balance_be(owner, FUND.saturating_add(lock_cost));
    let _ = Balances::make_free_balance_be(hotkey_coldkey, FUND);

    let netuid = SubtensorModule::get_next_netuid();
    assert_ok!(SubtensorModule::register_network(
        RuntimeOrigin::signed(owner.clone()),
        owner_hotkey.clone(),
    ));
    pallet_subtensor::NetworkRegistrationAllowed::<Runtime>::insert(netuid, true);
    pallet_subtensor::MaxRegistrationsPerBlock::<Runtime>::insert(netuid, 10);
    pallet_subtensor::SubtokenEnabled::<Runtime>::insert(netuid, true);
    pallet_subtensor::FirstEmissionBlockNumber::<Runtime>::insert(netuid, 0);

    assert_ok!(SubtensorModule::burned_register(
        RuntimeOrigin::signed(hotkey_coldkey.clone()),
        netuid,
        hotkey.clone(),
    ));

    let min_stake = pallet_subtensor::DefaultMinStake::<Runtime>::get();
    let stake_amount = TaoBalance::new(min_stake.to_u64().max(1_000_000).saturating_mul(20));
    let reserve_rao = stake_amount.to_u64().saturating_mul(10_000);
    pallet_subtensor::SubnetTAO::<Runtime>::set(netuid, TaoBalance::new(reserve_rao));
    pallet_subtensor::SubnetAlphaIn::<Runtime>::set(netuid, AlphaBalance::new(reserve_rao));
    (netuid, stake_amount)
}

fn deployed_contract_from_events() -> AccountId {
    System::events()
        .into_iter()
        .find_map(|record| match record.event {
            RuntimeEvent::Contracts(pallet_contracts::Event::Instantiated { contract, .. }) => {
                Some(contract)
            }
            _ => None,
        })
        .expect("contract Instantiated event")
}

fn evm_call(source: H160, target: H160, value: U256) -> RuntimeCall {
    RuntimeCall::EVM(pallet_evm::Call::call {
        source,
        target,
        input: Vec::new(),
        value,
        gas_limit: 50_000,
        max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
        max_priority_fee_per_gas: None,
        nonce: None,
        access_list: Vec::new(),
        authorization_list: Vec::new(),
    })
}

fn contract_add_stake_data(hotkey: &AccountId, netuid: NetUid, amount: TaoBalance) -> Vec<u8> {
    let mut data = vec![0x3a, 0x65, 0x6e, 0x31];
    data.extend((hotkey.clone(), netuid, amount).encode());
    data
}

fn contract_get_alpha_price_data(netuid: NetUid) -> Vec<u8> {
    let mut data = vec![0x08, 0xad, 0xc2, 0xe2];
    data.extend(netuid.encode());
    data
}

#[test]
fn classical_non_fund_calls_and_subnet_admin_continue_working_during_freeze() {
    new_test_ext().execute_with(|| {
        let owner_pair = sr25519::Pair::from_seed(&[1; 32]);
        let owner = AccountId::from(owner_pair.public());
        let delegate_pair = sr25519::Pair::from_seed(&[2; 32]);
        let delegate = AccountId::from(delegate_pair.public());
        let owner_hotkey = AccountId::new([3; 32]);
        let new_owner_hotkey = AccountId::new([4; 32]);
        let proxied_owner_hotkey = AccountId::new([5; 32]);
        let hotkey_coldkey = AccountId::new([6; 32]);
        let hotkey = AccountId::new([7; 32]);

        let _ = Balances::make_free_balance_be(&delegate, FUND);
        let (netuid, _) = setup_subnet(&owner, &owner_hotkey, &hotkey_coldkey, &hotkey);

        let owner_alias = H160::repeat_byte(0x11);
        pallet_hashed_accounts::EvmAliases::<Runtime>::insert(owner_alias.0, &owner);

        // Advance past SN-owner hotkey rate limit and keep block outside epoch freeze window.
        System::set_block_number(100_000);
        pallet_subtensor::LastEpochBlock::<Runtime>::insert(netuid, 100_000);
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));

        // 1. Remarks and non-fund Utility batches work for classical keys during freeze.
        apply_ok(
            ec_signed(
                &owner_pair,
                RuntimeCall::System(frame_system::Call::remark {
                    remark: b"classical-remark".to_vec(),
                }),
            ),
            "remark",
        );
        apply_ok(
            ec_signed(
                &owner_pair,
                RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
                    calls: vec![
                        RuntimeCall::System(frame_system::Call::remark_with_event {
                            remark: b"batch-remark".to_vec(),
                        }),
                        RuntimeCall::AdminUtils(
                            pallet_admin_utils::Call::sudo_set_immunity_period {
                                netuid,
                                immunity_period: 77,
                            },
                        ),
                    ],
                }),
            ),
            "non-fund batch with hparam",
        );
        assert_eq!(pallet_subtensor::ImmunityPeriod::<Runtime>::get(netuid), 77);

        // 2. Direct subnet owner admin call keeps working.
        apply_ok(
            ec_signed(
                &owner_pair,
                RuntimeCall::AdminUtils(pallet_admin_utils::Call::sudo_set_sn_owner_hotkey {
                    netuid,
                    hotkey: new_owner_hotkey.clone(),
                }),
            ),
            "sudo_set_sn_owner_hotkey",
        );
        assert_eq!(
            pallet_subtensor::SubnetOwnerHotkey::<Runtime>::get(netuid),
            new_owner_hotkey
        );

        // 3. Adding and exercising a non-fund Owner proxy keeps working.
        apply_ok(
            ec_signed(
                &owner_pair,
                RuntimeCall::Proxy(pallet_subtensor_proxy::Call::add_proxy {
                    delegate: delegate.clone().into(),
                    proxy_type: ProxyType::Owner,
                    delay: 0,
                }),
            ),
            "add Owner proxy",
        );
        System::set_block_number(160_000);
        pallet_subtensor::LastEpochBlock::<Runtime>::insert(netuid, 160_000);
        apply_ok(
            ec_signed(
                &delegate_pair,
                RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                    real: owner.clone().into(),
                    force_proxy_type: None,
                    call: Box::new(RuntimeCall::AdminUtils(
                        pallet_admin_utils::Call::sudo_set_sn_owner_hotkey {
                            netuid,
                            hotkey: proxied_owner_hotkey.clone(),
                        },
                    )),
                }),
            ),
            "proxied sudo_set_sn_owner_hotkey",
        );
        assert_eq!(
            pallet_subtensor::SubnetOwnerHotkey::<Runtime>::get(netuid),
            proxied_owner_hotkey
        );

        // 4. Zero-value EVM call works for classical keys.
        apply_ok(
            ec_signed(
                &owner_pair,
                evm_call(owner_alias, H160::repeat_byte(0x99), U256::zero()),
            ),
            "zero-value EVM::call",
        );

        // 5. Zero-value Contracts deploy and read-only WASM call keep working.
        System::reset_events();
        apply_ok(
            ec_signed(
                &owner_pair,
                RuntimeCall::Contracts(pallet_contracts::Call::instantiate_with_code {
                    value: TaoBalance::ZERO,
                    gas_limit: CONTRACT_GAS,
                    storage_deposit_limit: None,
                    code: bittensor_wasm(),
                    data: vec![0x9b, 0xae, 0x9d, 0x5e],
                    salt: vec![1],
                }),
            ),
            "zero-value instantiate_with_code",
        );
        let contract = deployed_contract_from_events();
        apply_ok(
            ec_signed(
                &owner_pair,
                RuntimeCall::Contracts(pallet_contracts::Call::call {
                    dest: contract.into(),
                    value: TaoBalance::ZERO,
                    gas_limit: CONTRACT_GAS,
                    storage_deposit_limit: None,
                    data: contract_get_alpha_price_data(netuid),
                }),
            ),
            "zero-value contract read call",
        );
    });
}

#[test]
fn classical_value_moves_and_contract_exits_are_blocked_during_freeze() {
    new_test_ext().execute_with(|| {
        let caller_pair = sr25519::Pair::from_seed(&[11; 32]);
        let caller = AccountId::from(caller_pair.public());
        let owner_hotkey = AccountId::new([12; 32]);
        let hotkey_coldkey = AccountId::new([13; 32]);
        let hotkey = AccountId::new([14; 32]);
        let recipient = AccountId::new([15; 32]);

        let (netuid, stake_amount) = setup_subnet(&caller, &owner_hotkey, &hotkey_coldkey, &hotkey);

        System::reset_events();
        apply_ok(
            ec_signed(
                &caller_pair,
                RuntimeCall::Contracts(pallet_contracts::Call::instantiate_with_code {
                    value: TaoBalance::ZERO,
                    gas_limit: CONTRACT_GAS,
                    storage_deposit_limit: None,
                    code: bittensor_wasm(),
                    data: vec![0x9b, 0xae, 0x9d, 0x5e],
                    salt: vec![2],
                }),
            ),
            "deploy bittensor.wasm pre-freeze",
        );
        let contract = deployed_contract_from_events();
        let _ = Balances::make_free_balance_be(&contract, FUND);

        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));

        let alias = H160::repeat_byte(0x22);
        let one_tao_wei = U256::from(1_000_000_000_000_000_000u128);
        let one_tao = TaoBalance::new(1_000_000_000);
        let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: recipient.clone().into(),
            value: one_tao,
        });
        let add_stake = RuntimeCall::SubtensorModule(pallet_subtensor::Call::add_stake {
            hotkey: hotkey.clone(),
            netuid,
            amount_staked: stake_amount,
        });
        let transfer_stake = RuntimeCall::SubtensorModule(pallet_subtensor::Call::transfer_stake {
            destination_coldkey: recipient.clone(),
            hotkey: hotkey.clone(),
            origin_netuid: netuid,
            destination_netuid: netuid,
            alpha_amount: AlphaBalance::new(1),
        });
        let terminate_lease =
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::terminate_lease {
                lease_id: 1,
                hotkey: hotkey.clone(),
            });
        let nonzero_evm = evm_call(alias, H160::repeat_byte(0x88), one_tao_wei);
        let nonzero_contract = RuntimeCall::Contracts(pallet_contracts::Call::call {
            dest: contract.clone().into(),
            value: one_tao,
            gas_limit: CONTRACT_GAS,
            storage_deposit_limit: None,
            data: Vec::new(),
        });
        let remark = RuntimeCall::System(frame_system::Call::remark {
            remark: b"ok".to_vec(),
        });

        for (label, call) in [
            ("transfer_keep_alive", transfer.clone()),
            ("add_stake", add_stake.clone()),
            ("transfer_stake", transfer_stake.clone()),
            ("terminate_lease", terminate_lease),
            ("nonzero EVM::call", nonzero_evm.clone()),
            (
                "EVM::withdraw",
                RuntimeCall::EVM(pallet_evm::Call::withdraw {
                    address: alias,
                    value: one_tao,
                }),
            ),
            ("nonzero Contracts::call", nonzero_contract),
            (
                "Proxy::add_proxy(Transfer)",
                RuntimeCall::Proxy(pallet_subtensor_proxy::Call::add_proxy {
                    delegate: recipient.clone().into(),
                    proxy_type: ProxyType::Transfer,
                    delay: 0,
                }),
            ),
            (
                "Proxy::add_proxy(NonFungible)",
                RuntimeCall::Proxy(pallet_subtensor_proxy::Call::add_proxy {
                    delegate: recipient.clone().into(),
                    proxy_type: ProxyType::NonFungible,
                    delay: 0,
                }),
            ),
            (
                "Proxy::announce",
                RuntimeCall::Proxy(pallet_subtensor_proxy::Call::announce {
                    real: recipient.clone().into(),
                    call_hash: H256::zero(),
                }),
            ),
            (
                "Proxy::set_real_pays_fee(true)",
                RuntimeCall::Proxy(pallet_subtensor_proxy::Call::set_real_pays_fee {
                    delegate: recipient.clone().into(),
                    pays_fee: true,
                }),
            ),
            (
                "Multisig::approve_as_multi",
                RuntimeCall::Multisig(pallet_multisig::Call::approve_as_multi {
                    threshold: 2,
                    other_signatories: vec![recipient.clone()],
                    maybe_timepoint: None,
                    call_hash: [0u8; 32],
                    max_weight: CONTRACT_GAS,
                }),
            ),
            (
                "MevShield::store_encrypted",
                RuntimeCall::MevShield(pallet_shield::Call::store_encrypted {
                    encrypted_call: Default::default(),
                }),
            ),
            (
                "batch hidden transfer",
                RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
                    calls: vec![remark.clone(), transfer.clone()],
                }),
            ),
            (
                "force_batch hidden stake",
                RuntimeCall::Utility(pallet_subtensor_utility::Call::force_batch {
                    calls: vec![add_stake.clone()],
                }),
            ),
            (
                "if_else fallback hidden evm",
                RuntimeCall::Utility(pallet_subtensor_utility::Call::if_else {
                    main: Box::new(remark.clone()),
                    fallback: Box::new(nonzero_evm),
                }),
            ),
            (
                "as_derivative hidden transfer",
                RuntimeCall::Utility(pallet_subtensor_utility::Call::as_derivative {
                    index: 0,
                    call: Box::new(transfer.clone()),
                }),
            ),
            (
                "proxy hidden transfer",
                RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                    real: recipient.clone().into(),
                    force_proxy_type: None,
                    call: Box::new(transfer.clone()),
                }),
            ),
            (
                "multisig hidden stake",
                RuntimeCall::Multisig(pallet_multisig::Call::as_multi_threshold_1 {
                    other_signatories: vec![recipient],
                    call: Box::new(add_stake),
                }),
            ),
        ] {
            assert_invalid_call(ec_signed(&caller_pair, call), label);
        }

        // A zero-value Contracts::call from a classical caller enters WASM, but the chain
        // extension gate stops `add_stake` before any contract funds can be moved.
        let contract_xt = ec_signed(
            &caller_pair,
            RuntimeCall::Contracts(pallet_contracts::Call::call {
                dest: contract.clone().into(),
                value: TaoBalance::ZERO,
                gas_limit: CONTRACT_GAS,
                storage_deposit_limit: None,
                data: contract_add_stake_data(&hotkey, netuid, stake_amount),
            }),
        );
        validate(contract_xt.clone()).expect("zero-value contract extrinsic validates");
        let dispatch_outcome =
            Executive::apply_extrinsic(contract_xt).expect("contract extrinsic is included");
        assert!(
            dispatch_outcome.is_err(),
            "contract add_stake must fail under classical freeze"
        );
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &contract, netuid),
            AlphaBalance::ZERO
        );
        assert_eq!(Balances::free_balance(&contract), FUND);

        let proxy_transfer = RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
            real: recipient.clone().into(),
            force_proxy_type: None,
            call: Box::new(transfer.clone()),
        });
        let proxy_remark = RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
            real: recipient.clone().into(),
            force_proxy_type: None,
            call: Box::new(remark.clone()),
        });
        // Runtime WASM guards respect outer authorization.
        assert!(!<FreezeGatedSubtensorChainExtension<Runtime, Runtime> as ChainExtension<
            Runtime,
        >>::is_value_transfer_allowed());
        assert!(!ContractCallFilter::contains(&transfer_stake));
        assert!(!ContractCallFilter::contains(&proxy_transfer));
        assert!(ContractCallFilter::contains(&proxy_remark));
        for auth in [
            PqAuthorization::PqKeys,
            PqAuthorization::HashedPq,
            PqAuthorization::HashedRotating,
        ] {
            with_pq_authorization(auth, || {
                assert!(
                    <FreezeGatedSubtensorChainExtension<Runtime, Runtime> as ChainExtension<
                        Runtime,
                    >>::is_value_transfer_allowed()
                );
                assert!(ContractCallFilter::contains(&transfer_stake));
                assert!(ContractCallFilter::contains(&proxy_transfer));
                assert!(ContractCallFilter::contains(&proxy_remark));
            });
        }
    });
}

#[test]
fn pq_hashed_and_rotating_wallets_retain_full_functionality_during_freeze() {
    new_test_ext().execute_with(|| {
        let sponsor_pair = sr25519::Pair::from_seed(&[20; 32]);
        let sponsor = AccountId::from(sponsor_pair.public());
        let owner_hotkey = AccountId::new([21; 32]);
        let hotkey_coldkey = AccountId::new([22; 32]);
        let hotkey = AccountId::new([23; 32]);

        let (netuid, stake_amount) =
            setup_subnet(&sponsor, &owner_hotkey, &hotkey_coldkey, &hotkey);

        // Deploy bittensor.wasm before freeze and fund the contract so PQ contract calls can stake.
        System::reset_events();
        apply_ok(
            ec_signed(
                &sponsor_pair,
                RuntimeCall::Contracts(pallet_contracts::Call::instantiate_with_code {
                    value: TaoBalance::ZERO,
                    gas_limit: CONTRACT_GAS,
                    storage_deposit_limit: None,
                    code: bittensor_wasm(),
                    data: vec![0x9b, 0xae, 0x9d, 0x5e],
                    salt: vec![3],
                }),
            ),
            "deploy bittensor.wasm",
        );
        let contract = deployed_contract_from_events();
        let _ = Balances::make_free_balance_be(&contract, FUND);

        // 1. Bind a PqMlDsa65 account.
        let pq_pair = sr25519::Pair::from_seed(&[30; 32]);
        let pq_who = AccountId::from(pq_pair.public());
        let _ = Balances::make_free_balance_be(&pq_who, FUND);
        let pq_seed = [31u8; 32];
        let pq_public = ml_dsa_65_public_from_seed(&pq_seed);
        let bind_payload = (System::block_hash(0), &pq_who, b"bittensor/pq-bind").encode();
        let possession = sign_ml_dsa_65(&pq_seed, &bind_payload, PQ_TRANSACTION_CONTEXT, &[9; 32])
            .expect("possession signature");
        apply_ok(
            ec_signed(
                &pq_pair,
                RuntimeCall::PqKeys(pallet_pq_keys::Call::bind_with_ec_signature {
                    scheme: PqScheme::MlDsa65,
                    pq_public: pq_public.to_vec().try_into().expect("bounded pk"),
                    pq_signature: possession.to_vec().try_into().expect("bounded sig"),
                }),
            ),
            "bind PQ key",
        );
        let pq_alias = H160::repeat_byte(0xa1);
        pallet_hashed_accounts::EvmAliases::<Runtime>::insert(pq_alias.0, &pq_who);

        // 2. Register a Hashed ML-DSA account.
        let mldsa_seed0 = [41u8; 32];
        let mldsa_seed1 = [42u8; 32];
        let mldsa_pk0 = mldsa::public_key_from_seed(&mldsa_seed0).expect("pk0");
        let mldsa_pk1 = mldsa::public_key_from_seed(&mldsa_seed1).expect("pk1");
        let mldsa_desc = mldsa::Descriptor {
            version: mldsa::VERSION,
            algorithm: mldsa::ALGORITHM,
            initial_commitment: mldsa::commitment(&mldsa_pk0),
        };
        let hashed_who = AccountId::new(mldsa::account_id(&mldsa_desc));
        assert_ok!(HashedAccounts::register(
            RuntimeOrigin::signed(sponsor.clone()),
            mldsa_desc.into(),
        ));
        let _ = Balances::make_free_balance_be(&hashed_who, FUND);
        let hashed_alias = H160::repeat_byte(0xa2);
        pallet_hashed_accounts::EvmAliases::<Runtime>::insert(hashed_alias.0, &hashed_who);

        // 3. Register a V1 Rotating (Sr25519) hashed account.
        let rot_p0 = sr25519::Pair::from_seed(&[51; 32]);
        let rot_p1 = sr25519::Pair::from_seed(&[52; 32]);
        let rot_p2 = sr25519::Pair::from_seed(&[53; 32]);
        let rot_desc = Descriptor {
            version: subtensor_hashed::VERSION,
            scheme: Scheme::Sr25519,
            initial_commitment: key_commitment(Scheme::Sr25519, &rot_p0.public().0),
        };
        let rot_who = AccountId::new(account_id(&rot_desc));
        assert_ok!(HashedAccounts::register(
            RuntimeOrigin::signed(sponsor),
            rot_desc.into(),
        ));
        let _ = Balances::make_free_balance_be(&rot_who, FUND);
        let rot_alias = H160::repeat_byte(0xa3);
        pallet_hashed_accounts::EvmAliases::<Runtime>::insert(rot_alias.0, &rot_who);

        // Engage freeze.
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        System::set_block_number(100_000);

        let transfer_tao = TaoBalance::new(1_000_000_000);
        let one_tao_wei = U256::from(1_000_000_000_000_000_000u128);

        // PQ wallet: TAO transfer + add_stake + EVM value send in one batch, plus transfer_stake
        // and WASM contract add_stake.
        let pq_tao_dest = AccountId::new([0x61; 32]);
        let pq_evm_dest = H160::repeat_byte(0xb1);
        apply_ok(
            pq_signed(
                pq_who.clone(),
                &pq_seed,
                RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
                    calls: vec![
                        RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                            dest: pq_tao_dest.clone().into(),
                            value: transfer_tao,
                        }),
                        RuntimeCall::SubtensorModule(pallet_subtensor::Call::add_stake {
                            hotkey: hotkey.clone(),
                            netuid,
                            amount_staked: stake_amount,
                        }),
                        evm_call(pq_alias, pq_evm_dest, one_tao_wei),
                    ],
                }),
            ),
            "PQ fund-moving batch",
        );
        assert_eq!(Balances::free_balance(&pq_tao_dest), transfer_tao);
        let pq_alpha =
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &pq_who, netuid);
        assert!(pq_alpha > AlphaBalance::ZERO);
        let pq_evm_dest_acc =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(pq_evm_dest);
        assert_eq!(Balances::free_balance(&pq_evm_dest_acc), transfer_tao);

        let pq_stake_dest = AccountId::new([0x64; 32]);
        let half_alpha = AlphaBalance::from(pq_alpha.to_u64().checked_div(2).unwrap());
        apply_ok(
            pq_signed(
                pq_who.clone(),
                &pq_seed,
                RuntimeCall::SubtensorModule(pallet_subtensor::Call::transfer_stake {
                    destination_coldkey: pq_stake_dest.clone(),
                    hotkey: hotkey.clone(),
                    origin_netuid: netuid,
                    destination_netuid: netuid,
                    alpha_amount: half_alpha,
                }),
            ),
            "PQ transfer_stake",
        );
        assert!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &pq_stake_dest,
                netuid,
            ) > AlphaBalance::ZERO
        );

        apply_ok(
            pq_signed(
                pq_who,
                &pq_seed,
                RuntimeCall::Contracts(pallet_contracts::Call::call {
                    dest: contract.clone().into(),
                    value: TaoBalance::ZERO,
                    gas_limit: CONTRACT_GAS,
                    storage_deposit_limit: None,
                    data: contract_add_stake_data(&hotkey, netuid, stake_amount),
                }),
            ),
            "PQ WASM add_stake",
        );
        assert!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &contract, netuid)
                > AlphaBalance::ZERO
        );

        // Hashed ML-DSA wallet: full batch + key rotation.
        let hashed_tao_dest = AccountId::new([0x62; 32]);
        let hashed_evm_dest = H160::repeat_byte(0xb2);
        apply_ok(
            hashed_mldsa_signed(
                &hashed_who,
                &mldsa_seed0,
                mldsa_desc.algorithm,
                0,
                mldsa_pk0,
                mldsa::commitment(&mldsa_pk1),
                RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
                    calls: vec![
                        RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                            dest: hashed_tao_dest.clone().into(),
                            value: transfer_tao,
                        }),
                        RuntimeCall::SubtensorModule(pallet_subtensor::Call::add_stake {
                            hotkey: hotkey.clone(),
                            netuid,
                            amount_staked: stake_amount,
                        }),
                        evm_call(hashed_alias, hashed_evm_dest, one_tao_wei),
                    ],
                }),
            ),
            "Hashed ML-DSA fund-moving batch",
        );
        assert_eq!(Balances::free_balance(&hashed_tao_dest), transfer_tao);
        assert!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &hashed_who,
                netuid,
            ) > AlphaBalance::ZERO
        );
        let hashed_evm_dest_acc =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(hashed_evm_dest);
        assert_eq!(Balances::free_balance(&hashed_evm_dest_acc), transfer_tao);

        let hashed_rotated_dest = AccountId::new([0x65; 32]);
        apply_ok(
            hashed_mldsa_signed(
                &hashed_who,
                &mldsa_seed1,
                mldsa_desc.algorithm,
                1,
                mldsa_pk1,
                [0xaa; 32],
                RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                    dest: hashed_rotated_dest.clone().into(),
                    value: transfer_tao,
                }),
            ),
            "Hashed ML-DSA post-rotation transfer",
        );
        assert_eq!(Balances::free_balance(&hashed_rotated_dest), transfer_tao);

        // Rotating V1 wallet: full batch + key rotation.
        let rot_tao_dest = AccountId::new([0x63; 32]);
        let rot_evm_dest = H160::repeat_byte(0xb3);
        apply_ok(
            rotating_sr25519_signed(
                &rot_who,
                &rot_p0,
                0,
                key_commitment(Scheme::Sr25519, &rot_p1.public().0),
                RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
                    calls: vec![
                        RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                            dest: rot_tao_dest.clone().into(),
                            value: transfer_tao,
                        }),
                        RuntimeCall::SubtensorModule(pallet_subtensor::Call::add_stake {
                            hotkey: hotkey.clone(),
                            netuid,
                            amount_staked: stake_amount,
                        }),
                        evm_call(rot_alias, rot_evm_dest, one_tao_wei),
                    ],
                }),
            ),
            "Rotating V1 fund-moving batch",
        );
        assert_eq!(Balances::free_balance(&rot_tao_dest), transfer_tao);
        assert!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &rot_who, netuid,)
                > AlphaBalance::ZERO
        );
        let rot_evm_dest_acc =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(rot_evm_dest);
        assert_eq!(Balances::free_balance(&rot_evm_dest_acc), transfer_tao);

        let rot_rotated_dest = AccountId::new([0x66; 32]);
        apply_ok(
            rotating_sr25519_signed(
                &rot_who,
                &rot_p1,
                1,
                key_commitment(Scheme::Sr25519, &rot_p2.public().0),
                RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                    dest: rot_rotated_dest.clone().into(),
                    value: transfer_tao,
                }),
            ),
            "Rotating V1 post-rotation transfer",
        );
        assert_eq!(Balances::free_balance(&rot_rotated_dest), transfer_tao);
    });
}
