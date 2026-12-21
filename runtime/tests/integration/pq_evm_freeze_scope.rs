//! EC freeze scope for EVM execution: classical Ethereum transactions keep
//! fund-neutral work but cannot move TAO or alpha anywhere in their call tree,
//! while PQ-authorized execution keeps full functionality.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::indexing_slicing)]

use bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint;
use codec::Encode;
use fp_self_contained::SelfContainedCall;
use frame_support::{
    dispatch::GetDispatchInfo,
    traits::{Contains, Currency, Get},
};
use node_subtensor_runtime::{
    Address, Balances, BuildStorage, Executive, Runtime, RuntimeCall, RuntimeEvent,
    RuntimeGenesisConfig, RuntimeOrigin, System, TxExtension, UncheckedExtrinsic, check_mortality,
    check_nonce, check_nonzero_sender, evm_origin, sudo_wrapper, transaction_payment_wrapper,
};
use pallet_evm::{AddressMapping, FeeCalculator};
use pallet_pq_keys::{
    PQ_TRANSACTION_CONTEXT, PqScheme, h160_bind_message, h160_bind_pq_payload,
    ml_dsa_65_public_from_seed, sign_ml_dsa_65,
};
use precompile_utils::solidity::encode_with_selector;
use sp_core::{H160, H256, Pair, U256, ecdsa};
use sp_runtime::{
    generic::Era,
    traits::{Dispatchable, TransactionExtension, TxBaseImplication},
    transaction_validity::{InvalidTransaction, TransactionSource},
};
use subtensor_precompiles::{PrecompileExt, StakingPrecompileV2};
use subtensor_runtime_common::{AccountId, Signature, TaoBalance};

const PQ_SEED: [u8; 32] = [61; 32];
const BALANCE: TaoBalance = TaoBalance::new(1_000_000_000_000_000);
const CONTRACT_FUNDS: u64 = 5_000_000_000;
const GAS: u64 = 3_000_000;

/// calldata = target (word) || value (word) || payload; CALLs target with value
/// and payload, reverting with the callee's return data on failure.
const FORWARDER: &[u8] = &[
    0x60, 0x40, 0x36, 0x03, 0x80, 0x60, 0x40, 0x60, 0x00, 0x37, 0x60, 0x00, 0x60, 0x00, 0x82, 0x60,
    0x00, 0x60, 0x20, 0x35, 0x60, 0x00, 0x35, 0x5a, 0xf1, 0x60, 0x26, 0x57, 0x3d, 0x60, 0x00, 0x60,
    0x00, 0x3e, 0x3d, 0x60, 0x00, 0xfd, 0x5b, 0x00,
];
/// CREATE an empty contract endowed with 10^18 wei (1 TAO); revert if CREATE fails.
const CREATOR: &[u8] = &[
    0x60, 0x00, 0x60, 0x00, 0x67, 0x0d, 0xe0, 0xb6, 0xb3, 0xa7, 0x64, 0x00, 0x00, 0xf0, 0x15, 0x60,
    0x13, 0x57, 0x00, 0x5b, 0x60, 0x00, 0x60, 0x00, 0xfd,
];
/// SELFDESTRUCT to the caller.
const DESTRUCTOR: &[u8] = &[0x33, 0xff];

fn init_code(runtime: &[u8]) -> Vec<u8> {
    let len = u8::try_from(runtime.len()).unwrap();
    let mut code = vec![
        0x60, len, 0x80, 0x60, 0x0b, 0x60, 0x00, 0x39, 0x60, 0x00, 0xf3,
    ];
    code.extend_from_slice(runtime);
    code
}

fn h160(pair: &ecdsa::Pair) -> H160 {
    let public = bip32::secp256k1::PublicKey::from_sec1_bytes(&pair.public().0).unwrap();
    let uncompressed = public.to_encoded_point(false);
    H160::from_slice(&sp_core::keccak_256(&uncompressed.as_bytes()[1..])[12..])
}

fn mapped(address: H160) -> AccountId {
    evm_origin::HashedAddressMapping::into_account_id(address)
}

fn selector(signature: &str) -> u32 {
    u32::from_be_bytes(
        sp_io::hashing::keccak_256(signature.as_bytes())[..4]
            .try_into()
            .unwrap(),
    )
}

fn staking_v2() -> H160 {
    H160::from_low_u64_be(StakingPrecompileV2::<Runtime>::INDEX)
}

fn dispatch_precompile() -> H160 {
    H160::from_low_u64_be(6)
}

fn set_reject_growth(enabled: bool) -> Vec<u8> {
    encode_with_selector(selector("setRejectStakingHotkeyGrowth(bool)"), (enabled,))
}

fn add_stake() -> Vec<u8> {
    encode_with_selector(
        selector("addStake(bytes32,uint256,uint256)"),
        (
            H256::repeat_byte(0x77),
            U256::from(1_000_000_000u64),
            U256::zero(),
        ),
    )
}

fn native_transfer(dest: &AccountId) -> RuntimeCall {
    RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
        dest: dest.clone().into(),
        value: TaoBalance::new(1_000_000_000),
    })
}

fn native_reject_growth(enabled: bool) -> RuntimeCall {
    RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_reject_staking_hotkey_growth {
        enabled,
    })
}

fn forward(target: H160, value: U256, payload: Vec<u8>) -> Vec<u8> {
    let mut input = H256::from(target).as_bytes().to_vec();
    input.extend_from_slice(&value.to_big_endian());
    input.extend(payload);
    input
}

fn new_test_ext(funded: &[H160]) -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
        balances: pallet_balances::GenesisConfig {
            // Legacy mapping, computed without storage access (no aliases at genesis).
            balances: funded
                .iter()
                .map(|a| {
                    let preimage = [b"evm:".as_slice(), a.as_bytes()].concat();
                    (AccountId::from(sp_core::blake2_256(&preimage)), BALANCE)
                })
                .collect(),
            dev_accounts: None,
        },
        ..Default::default()
    }
    .build_storage()
    .expect("runtime genesis")
    .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        let sudo = AccountId::new([10; 32]);
        pallet_sudo::Key::<Runtime>::put(&sudo);
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(
            &sudo,
            pallet_pq_keys::key_commitment(
                pallet_pq_keys::KeyAlg::MlDsa65,
                &ml_dsa_65_public_from_seed(&[12; 32]),
            ),
        );
        pallet_evm_chain_id::ChainId::<Runtime>::put(964);
        pallet_evm::DisableWhitelistCheck::<Runtime>::put(true);
    });
    ext
}

fn freeze() {
    frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
        RuntimeOrigin::root(),
        true
    ));
}

fn ethereum_tx(
    pair: &ecdsa::Pair,
    nonce: u64,
    action: ethereum::TransactionAction,
    value: U256,
    input: Vec<u8>,
) -> RuntimeCall {
    let chain_id = node_subtensor_runtime::ConfigurableChainId::get();
    let message = ethereum::LegacyTransactionMessage {
        nonce: U256::from(nonce),
        gas_price: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
        gas_limit: U256::from(GAS),
        action,
        value,
        input,
        chain_id: Some(chain_id),
    };
    let signature = pair.sign_prehashed(message.hash().as_fixed_bytes());
    RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
        transaction: ethereum::TransactionV3::Legacy(ethereum::LegacyTransaction {
            nonce: message.nonce,
            gas_price: message.gas_price,
            gas_limit: message.gas_limit,
            action: message.action,
            value: message.value,
            input: message.input,
            signature: ethereum::legacy::TransactionSignature::new(
                u64::from(signature.0[64])
                    .saturating_add(35)
                    .saturating_add(chain_id.saturating_mul(2)),
                H256::from_slice(&signature.0[..32]),
                H256::from_slice(&signature.0[32..64]),
            )
            .unwrap(),
        }),
    })
}

/// Apply through the production Executive and return the EVM result (debug form)
/// and the `to` (call target or created contract) of the Executed event.
fn apply_ethereum(call: RuntimeCall) -> (String, H160) {
    System::reset_events();
    let _ = Executive::apply_extrinsic(UncheckedExtrinsic::new_bare(call))
        .expect("classical Ethereum transaction is admitted during the freeze");
    last_executed()
}

fn last_executed() -> (String, H160) {
    System::events()
        .into_iter()
        .rev()
        .find_map(|record| match record.event {
            RuntimeEvent::Ethereum(pallet_ethereum::Event::Executed {
                to, exit_reason, ..
            }) => Some((format!("{exit_reason:?}"), to)),
            RuntimeEvent::EVM(pallet_evm::Event::Executed { address }) => {
                Some(("Succeed".into(), address))
            }
            RuntimeEvent::EVM(pallet_evm::Event::ExecutedFailed { address }) => {
                Some(("Failed".into(), address))
            }
            _ => None,
        })
        .expect("EVM execution event")
}

fn assert_succeeded(result: &(String, H160), what: &str) {
    assert!(result.0.starts_with("Succeed"), "{what}: {}", result.0);
}

fn assert_failed(result: &(String, H160), what: &str) {
    assert!(
        !result.0.starts_with("Succeed"),
        "{what} must fail: {}",
        result.0
    );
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

fn pq_signed(signer: AccountId, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
    let extension = extension(nonce);
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &extension,
        extension.implicit().expect("implicit"),
    )
        .encode();
    let signature = sign_ml_dsa_65(
        &PQ_SEED,
        &payload,
        PQ_TRANSACTION_CONTEXT,
        &[nonce as u8; 32],
    )
    .expect("real ML-DSA signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer.clone()),
        Signature::PqMlDsa65 {
            signer,
            sig: signature.to_vec().try_into().expect("bounded signature"),
        },
        extension,
    )
}

fn bind_h160(pair: &ecdsa::Pair) -> UncheckedExtrinsic {
    let address = h160(pair);
    let public = ml_dsa_65_public_from_seed(&PQ_SEED);
    let genesis: [u8; 32] = System::block_hash(0).into();
    let message = h160_bind_message(&genesis, &address, &public);
    let mut prefixed = b"\x19Ethereum Signed Message:\n".to_vec();
    prefixed.extend_from_slice(message.len().to_string().as_bytes());
    prefixed.extend_from_slice(&message);
    let eth = pair.sign_prehashed(&sp_core::keccak_256(&prefixed)).0;
    let pq = sign_ml_dsa_65(
        &PQ_SEED,
        &h160_bind_pq_payload(&genesis, &address),
        PQ_TRANSACTION_CONTEXT,
        &[2; 32],
    )
    .unwrap();
    UncheckedExtrinsic::new_bare(RuntimeCall::PqKeys(
        pallet_pq_keys::Call::bind_h160_with_ec_signature {
            address,
            scheme: PqScheme::MlDsa65,
            pq_public: public.to_vec().try_into().unwrap(),
            eth_signature: eth,
            pq_signature: pq.to_vec().try_into().unwrap(),
        },
    ))
}

fn pq_evm_call(source: H160, target: H160, value: U256, input: Vec<u8>) -> RuntimeCall {
    RuntimeCall::PqKeys(pallet_pq_keys::Call::evm_call {
        source,
        target,
        input,
        value,
        gas_limit: GAS,
        max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
        max_priority_fee_per_gas: None,
        access_list: vec![],
    })
}

fn deploy(pair: &ecdsa::Pair, nonce: u64, runtime: &[u8]) -> H160 {
    let created = apply_ethereum(ethereum_tx(
        pair,
        nonce,
        ethereum::TransactionAction::Create,
        U256::zero(),
        init_code(runtime),
    ));
    assert_succeeded(&created, "fund-neutral CREATE");
    assert_eq!(
        pallet_evm::AccountCodes::<Runtime>::get(created.1),
        runtime.to_vec()
    );
    created.1
}

fn fund_contract(address: H160) -> AccountId {
    let account = mapped(address);
    let _ = Balances::deposit_creating(&account, TaoBalance::new(CONTRACT_FUNDS));
    account
}

fn assert_rejected_221(call: &RuntimeCall, source: H160) {
    let info = call.get_dispatch_info();
    let len = call.encoded_size();
    assert_eq!(
        call.check_self_contained().unwrap(),
        Err(InvalidTransaction::Custom(221).into())
    );
    assert_eq!(
        call.validate_self_contained(&source, &info, len).unwrap(),
        Err(InvalidTransaction::Custom(221).into())
    );
    assert!(Executive::apply_extrinsic(UncheckedExtrinsic::new_bare(call.clone())).is_err());
}

// PROTECTED_REGRESSION: the EC freeze stops classical EVM fund movement only; changes require explicit human approval.
#[test]
fn frozen_classical_ethereum_keeps_fund_neutral_work_and_rejects_value() {
    let pair = ecdsa::Pair::from_seed(&[62; 32]);
    let source = h160(&pair);
    let recipient = H160::repeat_byte(0x42);
    new_test_ext(&[source]).execute_with(|| {
        freeze();
        let account = mapped(source);
        let mut nonce = 0;

        // Zero-value transfer-free call is admitted and executes.
        let plain = ethereum_tx(
            &pair,
            nonce,
            ethereum::TransactionAction::Call(recipient),
            U256::zero(),
            vec![],
        );
        assert_eq!(plain.check_self_contained().unwrap(), Ok(source));
        assert_succeeded(&apply_ethereum(plain), "zero-value call");
        nonce += 1;

        // Value-carrying call and value-endowed CREATE are refused before admission.
        assert_rejected_221(
            &ethereum_tx(
                &pair,
                nonce,
                ethereum::TransactionAction::Call(recipient),
                U256::from(1),
                vec![],
            ),
            source,
        );
        assert_rejected_221(
            &ethereum_tx(
                &pair,
                nonce,
                ethereum::TransactionAction::Create,
                U256::from(1),
                init_code(DESTRUCTOR),
            ),
            source,
        );
        assert_eq!(Balances::free_balance(mapped(recipient)), 0.into());

        // A fund-neutral precompile call through the shared dispatch helper works.
        assert!(
            !pallet_subtensor::Pallet::<Runtime>::account_rejects_staking_hotkey_growth(&account)
        );
        let result = apply_ethereum(ethereum_tx(
            &pair,
            nonce,
            ethereum::TransactionAction::Call(staking_v2()),
            U256::zero(),
            set_reject_growth(true),
        ));
        assert_succeeded(&result, "setRejectStakingHotkeyGrowth");
        assert!(
            pallet_subtensor::Pallet::<Runtime>::account_rejects_staking_hotkey_growth(&account)
        );
        nonce += 1;

        // A fund-moving precompile call through the same helper is filtered.
        let result = apply_ethereum(ethereum_tx(
            &pair,
            nonce,
            ethereum::TransactionAction::Call(staking_v2()),
            U256::zero(),
            add_stake(),
        ));
        assert!(result.0.contains("CallFiltered"), "addStake: {}", result.0);
        nonce += 1;

        // The generic Dispatch precompile is filtered by the same allowlist.
        let before = Balances::free_balance(&account);
        let result = apply_ethereum(ethereum_tx(
            &pair,
            nonce,
            ethereum::TransactionAction::Call(dispatch_precompile()),
            U256::zero(),
            native_transfer(&AccountId::new([0x55; 32])).encode(),
        ));
        assert!(
            result.0.contains("CallFiltered"),
            "Dispatch transfer: {}",
            result.0
        );
        assert_eq!(Balances::free_balance(AccountId::new([0x55; 32])), 0.into());
        assert!(Balances::free_balance(&account) <= before);
        nonce += 1;
        let result = apply_ethereum(ethereum_tx(
            &pair,
            nonce,
            ethereum::TransactionAction::Call(dispatch_precompile()),
            U256::zero(),
            native_reject_growth(false).encode(),
        ));
        assert_succeeded(&result, "Dispatch setRejectStakingHotkeyGrowth");
        assert!(
            !pallet_subtensor::Pallet::<Runtime>::account_rejects_staking_hotkey_growth(&account)
        );
        nonce += 1;

        // EC verification keeps working for classical execution (ecrecover on empty input).
        let result = apply_ethereum(ethereum_tx(
            &pair,
            nonce,
            ethereum::TransactionAction::Call(H160::from_low_u64_be(1)),
            U256::zero(),
            vec![],
        ));
        assert_succeeded(&result, "classical ecrecover");
    });
}

// PROTECTED_REGRESSION: contracts cannot launder classical authorization into fund movement during the freeze; changes require explicit human approval.
#[test]
fn frozen_classical_ethereum_cannot_move_funds_through_contracts() {
    let pair = ecdsa::Pair::from_seed(&[63; 32]);
    let source = h160(&pair);
    let recipient = H160::repeat_byte(0x43);
    new_test_ext(&[source]).execute_with(|| {
        freeze();
        let forwarder = deploy(&pair, 0, FORWARDER);
        let creator = deploy(&pair, 1, CREATOR);
        let destructor = deploy(&pair, 2, DESTRUCTOR);
        let forwarder_account = fund_contract(forwarder);
        let creator_account = fund_contract(creator);
        let destructor_account = fund_contract(destructor);
        let funds = TaoBalance::new(CONTRACT_FUNDS);
        let mut nonce = 3;
        let mut call = |target: H160, input: Vec<u8>| {
            let result = apply_ethereum(ethereum_tx(
                &pair,
                nonce,
                ethereum::TransactionAction::Call(target),
                U256::zero(),
                input,
            ));
            nonce += 1;
            result
        };

        // Internal CALL with value from a contract the signer controls.
        let one_unit = U256::from(1_000_000_000u64) * U256::from(1_000_000_000u64);
        let result = call(forwarder, forward(recipient, one_unit, vec![]));
        assert_failed(&result, "contract value CALL");
        assert_eq!(Balances::free_balance(mapped(recipient)), 0.into());
        assert_eq!(Balances::free_balance(&forwarder_account), funds);

        // Contract calling a fund-moving precompile (msg.sender = contract).
        let result = call(forwarder, forward(staking_v2(), U256::zero(), add_stake()));
        assert_failed(&result, "contract addStake");
        // Contract calling the generic Dispatch precompile with a transfer.
        let result = call(
            forwarder,
            forward(
                dispatch_precompile(),
                U256::zero(),
                native_transfer(&AccountId::new([0x56; 32])).encode(),
            ),
        );
        assert_failed(&result, "contract Dispatch transfer");
        assert_eq!(Balances::free_balance(AccountId::new([0x56; 32])), 0.into());
        assert_eq!(Balances::free_balance(&forwarder_account), funds);

        // CREATE with an endowment from inside a contract.
        assert_failed(&call(creator, vec![]), "contract CREATE with value");
        assert_eq!(Balances::free_balance(&creator_account), funds);

        // SELFDESTRUCT paying the contract balance out.
        assert_failed(&call(destructor, vec![]), "SELFDESTRUCT payout");
        assert_eq!(Balances::free_balance(&destructor_account), funds);

        // Fund-neutral work through a contract still works.
        assert!(
            !pallet_subtensor::Pallet::<Runtime>::account_rejects_staking_hotkey_growth(
                &forwarder_account
            )
        );
        let result = call(
            forwarder,
            forward(staking_v2(), U256::zero(), set_reject_growth(true)),
        );
        assert_succeeded(&result, "contract setRejectStakingHotkeyGrowth");
        assert!(
            pallet_subtensor::Pallet::<Runtime>::account_rejects_staking_hotkey_growth(
                &forwarder_account
            )
        );
        let result = call(forwarder, forward(recipient, U256::zero(), vec![]));
        assert_succeeded(&result, "contract zero-value CALL");
    });
}

// PROTECTED_REGRESSION: PQ-authorized EVM execution keeps full use during the freeze, including fund movement and EC verification; changes require explicit human approval.
#[test]
fn frozen_pq_evm_call_moves_funds_and_keeps_ec_verification() {
    let classical = ecdsa::Pair::from_seed(&[64; 32]);
    let bound = ecdsa::Pair::from_seed(&[65; 32]);
    let deployer = h160(&classical);
    let source = h160(&bound);
    let recipient = H160::repeat_byte(0x44);
    new_test_ext(&[deployer, source]).execute_with(|| {
        let signer = mapped(source);
        Executive::apply_extrinsic(bind_h160(&bound))
            .expect("binding applies")
            .expect("binding dispatches");
        freeze();
        let forwarder = deploy(&classical, 0, FORWARDER);
        let forwarder_account = fund_contract(forwarder);
        let one_unit = U256::from(1_000_000_000u64) * U256::from(1_000_000_000u64);

        // PQ-authorized call into a contract that sends value internally.
        System::reset_events();
        Executive::apply_extrinsic(pq_signed(
            signer.clone(),
            pq_evm_call(
                source,
                forwarder,
                U256::zero(),
                forward(recipient, one_unit, vec![]),
            ),
            System::account_nonce(&signer),
        ))
        .expect("PQ transaction applies")
        .expect("PQ evm_call dispatches");
        assert_succeeded(&last_executed(), "PQ contract value CALL");
        assert_eq!(
            Balances::free_balance(mapped(recipient)),
            TaoBalance::new(1_000_000_000)
        );
        assert_eq!(
            Balances::free_balance(&forwarder_account),
            TaoBalance::new(CONTRACT_FUNDS - 1_000_000_000)
        );

        // PQ-authorized direct value transfer.
        System::reset_events();
        Executive::apply_extrinsic(pq_signed(
            signer.clone(),
            pq_evm_call(source, recipient, one_unit, vec![]),
            System::account_nonce(&signer),
        ))
        .expect("PQ transaction applies")
        .expect("PQ evm_call dispatches");
        assert_eq!(
            Balances::free_balance(mapped(recipient)),
            TaoBalance::new(2_000_000_000)
        );

        // EC verification keeps working inside PQ-authorized execution.
        System::reset_events();
        let nonce = System::account_nonce(&signer);
        Executive::apply_extrinsic(pq_signed(
            signer,
            pq_evm_call(source, H160::from_low_u64_be(1), U256::zero(), vec![]),
            nonce,
        ))
        .expect("PQ transaction applies")
        .expect("PQ evm_call dispatches");
        assert_succeeded(&last_executed(), "PQ ecrecover");
    });
}

fn native_classical_allows(signer: &AccountId, call: &RuntimeCall) -> bool {
    pallet_pq_keys::CheckPqBinding::<Runtime>::new()
        .validate(
            RuntimeOrigin::signed(signer.clone()),
            call,
            &call.get_dispatch_info(),
            0,
            (),
            &TxBaseImplication(()),
            TransactionSource::External,
        )
        .is_ok()
}

#[test]
fn freeze_blocks_classical_lease_termination_in_native_and_evm_calls() {
    new_test_ext(&[]).execute_with(|| {
        let signer = AccountId::new([0x61; 32]);
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::terminate_lease {
            lease_id: 1,
            hotkey: AccountId::new([0x62; 32]),
        });
        let evm_allows = || {
            subtensor_runtime_common::with_evm_context(|| {
                <Runtime as frame_system::Config>::BaseCallFilter::contains(&call)
            })
        };

        assert!(native_classical_allows(&signer, &call));
        assert!(evm_allows());
        freeze();
        assert!(!native_classical_allows(&signer, &call));
        assert!(!evm_allows());
    });
}

// PROTECTED_REGRESSION: precompile dispatch and native classical signing share one freeze allowlist; changes require explicit human approval.
#[test]
fn precompile_dispatch_filter_matches_native_freeze_allowlist() {
    let pair = ecdsa::Pair::from_seed(&[66; 32]);
    new_test_ext(&[h160(&pair)]).execute_with(|| {
        freeze();
        let signer = AccountId::new([0x61; 32]);
        let hotkey = AccountId::new([0x62; 32]);
        let calls = vec![
            native_transfer(&hotkey),
            native_reject_growth(true),
            RuntimeCall::Balances(pallet_balances::Call::transfer_all {
                dest: hotkey.clone().into(),
                keep_alive: false,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::add_stake {
                hotkey: hotkey.clone(),
                netuid: 1.into(),
                amount_staked: TaoBalance::new(1),
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_weights {
                netuid: 1.into(),
                dests: vec![0],
                weights: vec![1],
                version_key: 0,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::burned_register {
                netuid: 1.into(),
                hotkey: hotkey.clone(),
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::decrease_take {
                hotkey: hotkey.clone(),
                take: Default::default(),
            }),
            RuntimeCall::System(frame_system::Call::remark { remark: vec![1] }),
            RuntimeCall::Utility(pallet_subtensor_utility::Call::batch {
                calls: vec![native_reject_growth(true), native_transfer(&hotkey)],
            }),
            RuntimeCall::Utility(pallet_subtensor_utility::Call::batch {
                calls: vec![native_reject_growth(true), native_reject_growth(false)],
            }),
        ];
        let base = |call: &RuntimeCall| {
            <<Runtime as frame_system::Config>::BaseCallFilter as Contains<RuntimeCall>>::contains(
                call,
            )
        };
        let mut allowed = 0;
        for call in &calls {
            let native = native_classical_allows(&signer, call);
            allowed += usize::from(native);
            // Outside the EVM the base filter is unchanged by the freeze.
            assert!(base(call), "{call:?}");
            // Classical EVM execution: identical to the native classical allowlist.
            subtensor_runtime_common::with_evm_context(|| {
                assert_eq!(base(call), native, "{call:?}");
                // And it is what an actual precompile-style dispatch enforces.
                let filtered = matches!(
                    call.clone().dispatch(RuntimeOrigin::signed(signer.clone())),
                    Err(e) if e.error == frame_system::Error::<Runtime>::CallFiltered.into()
                );
                assert_eq!(filtered, !native, "{call:?}");
            });
            // PQ-authorized EVM execution keeps full functionality.
            pallet_pq_keys::with_pq_authorization(pallet_pq_keys::PqAuthorization::PqKeys, || {
                subtensor_runtime_common::with_evm_context(|| assert!(base(call), "{call:?}"));
            });
        }
        // The fixture exercises both sides of the allowlist.
        assert!(allowed > 0 && allowed < calls.len());

        // Unfrozen: classical EVM dispatch is not filtered.
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            RuntimeOrigin::root(),
            false
        ));
        for call in &calls {
            subtensor_runtime_common::with_evm_context(|| assert!(base(call), "{call:?}"));
        }
    });
}

#[test]
fn ec_freeze_rpc_gas_estimate_treats_pq_users_as_pq() {
    use fp_rpc::runtime_decl_for_ethereum_runtime_rpc_api::EthereumRuntimeRPCApiV6 as EthereumApi;

    let classical = ecdsa::Pair::from_seed(&[77; 32]);
    let bound = ecdsa::Pair::from_seed(&[78; 32]);
    let classical_h160 = h160(&classical);
    let pq_h160 = h160(&bound);
    let stateless_alias = H160::repeat_byte(0x91);
    let stateless_owner = AccountId::new([0x91; 32]);
    let recovered_alias = H160::repeat_byte(0x92);
    let recovered_owner = AccountId::new([0x92; 32]);
    let recipient = H160::repeat_byte(0x84);

    new_test_ext(&[classical_h160, pq_h160]).execute_with(|| {
        Executive::apply_extrinsic(bind_h160(&bound))
            .expect("binding applies")
            .expect("binding dispatches");
        let forwarder = deploy(&classical, 0, FORWARDER);
        let _ = fund_contract(forwarder);

        // Register a StatelessPqAuthorities EvmAlias owner and a natively PQ-bound EvmAlias owner.
        let _ = Balances::deposit_creating(&stateless_owner, BALANCE);
        pallet_hashed_accounts::EvmAliases::<Runtime>::insert(stateless_alias.0, &stateless_owner);
        pallet_hashed_accounts::StatelessPqAuthorities::<Runtime>::insert(&stateless_owner, ());

        let _ = Balances::deposit_creating(&recovered_owner, BALANCE);
        pallet_hashed_accounts::EvmAliases::<Runtime>::insert(recovered_alias.0, &recovered_owner);
        let key = ml_dsa_65_public_from_seed(&[79; 32]);
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::governance_recover(
            RuntimeOrigin::root(),
            pallet_pq_keys::RecoveryTarget::Native(recovered_owner.clone()),
            PqScheme::MlDsa65,
            key.to_vec().try_into().unwrap(),
        ));

        freeze();

        let one_unit = U256::from(1_000_000_000u64) * U256::from(1_000_000_000u64);
        let payload = forward(recipient, one_unit, vec![]);

        // Bound PQ H160, stateless PQ EvmAlias, and natively PQ-bound EvmAlias all estimate as PQ.
        for pq_from in [pq_h160, stateless_alias, recovered_alias] {
            let call_info = <Runtime as EthereumApi<node_subtensor_runtime::Block>>::call(
                pq_from,
                forwarder,
                payload.clone(),
                U256::zero(),
                U256::from(GAS),
                None,
                None,
                None,
                true,
                None,
                None,
            )
            .expect("PQ RPC gas estimate call");
            assert!(
                matches!(call_info.exit_reason, fp_evm::ExitReason::Succeed(_)),
                "PQ gas estimate for {pq_from:?} must succeed: {:?}",
                call_info.exit_reason
            );
            assert!(call_info.used_gas.effective > U256::zero());

            let create_info = <Runtime as EthereumApi<node_subtensor_runtime::Block>>::create(
                pq_from,
                init_code(FORWARDER),
                one_unit,
                U256::from(GAS),
                None,
                None,
                None,
                true,
                None,
                None,
            )
            .expect("PQ RPC gas estimate create");
            assert!(
                matches!(create_info.exit_reason, fp_evm::ExitReason::Succeed(_)),
                "PQ create estimate for {pq_from:?} must succeed: {:?}",
                create_info.exit_reason
            );
        }

        // Classical user estimating gas for value-moving call still sees freeze rejection,
        // while 0-value contract call succeeds.
        let classical_value_info = <Runtime as EthereumApi<node_subtensor_runtime::Block>>::call(
            classical_h160,
            forwarder,
            payload,
            U256::zero(),
            U256::from(GAS),
            None,
            None,
            None,
            true,
            None,
            None,
        )
        .expect("classical RPC gas estimate");
        assert!(
            !matches!(
                classical_value_info.exit_reason,
                fp_evm::ExitReason::Succeed(_)
            ),
            "classical value call estimate must fail under freeze"
        );

        let classical_nonvalue_info =
            <Runtime as EthereumApi<node_subtensor_runtime::Block>>::call(
                classical_h160,
                forwarder,
                forward(recipient, U256::zero(), vec![]),
                U256::zero(),
                U256::from(GAS),
                None,
                None,
                None,
                true,
                None,
                None,
            )
            .expect("classical 0-value RPC estimate");
        assert!(
            matches!(
                classical_nonvalue_info.exit_reason,
                fp_evm::ExitReason::Succeed(_)
            ),
            "classical non-value call estimate must succeed: {:?}",
            classical_nonvalue_info.exit_reason
        );
    });
}
