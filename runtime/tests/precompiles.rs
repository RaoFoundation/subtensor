#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use codec::Encode;
use fp_evm::{Context, ExitError, PrecompileFailure, PrecompileResult};
use frame_support::dispatch::DispatchClass;
use node_subtensor_runtime::{BuildStorage, Runtime, RuntimeGenesisConfig, System};
use pallet_evm::{AddressMapping, BalanceConverter, GasWeightMapping, PrecompileSet};
use precompile_utils::solidity::encode_with_selector;
use precompile_utils::testing::MockHandle;
use sp_core::{H160, H256, U256};
use sp_runtime::traits::{Hash, StaticLookup};
use std::collections::BTreeSet;
use subtensor_precompiles::{
    BalanceTransferPrecompile, NeuronPrecompile, PrecompileExt, Precompiles, ProxyPrecompile,
};
use subtensor_runtime_common::{ProxyType, TaoBalance, Token};

type AccountId = <Runtime as frame_system::Config>::AccountId;

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .unwrap()
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn add_balance_to_coldkey_account(coldkey: &sp_core::crypto::AccountId32, tao: TaoBalance) {
    let credit = pallet_subtensor::Pallet::<Runtime>::mint_tao(tao);
    let _ = pallet_subtensor::Pallet::<Runtime>::spend_tao(coldkey, credit, tao).unwrap();
}

fn execute_precompile(
    precompiles: &Precompiles<Runtime>,
    precompile_address: H160,
    caller: H160,
    input: Vec<u8>,
    apparent_value: U256,
) -> Option<PrecompileResult> {
    let mut handle = MockHandle::new(
        precompile_address,
        Context {
            address: precompile_address,
            caller,
            apparent_value,
        },
    );
    handle.input = input;
    precompiles.execute(&mut handle)
}

fn evm_apparent_value_from_substrate(amount: u64) -> U256 {
    <Runtime as pallet_evm::Config>::BalanceConverter::into_evm_balance(amount.into())
        .expect("runtime balance conversion should work for test amount")
        .into()
}

fn addr_from_index(index: u64) -> H160 {
    H160::from_low_u64_be(index)
}

fn selector_u32(signature: &str) -> u32 {
    let hash = sp_io::hashing::keccak_256(signature.as_bytes());
    u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]])
}

#[test]
fn evm_coldkey_swap_fits_the_normal_transaction_gas_limit() {
    new_test_ext().execute_with(|| {
        let caller = addr_from_index(0xa401);
        let source = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(caller);
        let destination = H256::repeat_byte(42);
        let destination_account = AccountId::from(destination.0);
        let amount = TaoBalance::new(1_000_000_000);
        let cost = pallet_subtensor::Pallet::<Runtime>::get_key_swap_cost();
        add_balance_to_coldkey_account(&source, amount);

        let precompile = addr_from_index(NeuronPrecompile::<Runtime>::INDEX);
        let mut handle = MockHandle::new(
            precompile,
            Context {
                address: precompile,
                caller,
                apparent_value: U256::zero(),
            },
        );
        handle.input = encode_with_selector(selector_u32("swapColdkey(bytes32)"), (destination,));
        let weights: frame_system::limits::BlockWeights =
            <Runtime as frame_system::Config>::BlockWeights::get();
        let max_weight = weights.get(DispatchClass::Normal).max_extrinsic.unwrap();
        let max_gas = <Runtime as pallet_evm::Config>::GasWeightMapping::weight_to_gas(max_weight);
        // Leave room for EVM transaction intrinsic and calldata gas.
        handle.gas_limit = max_gas.saturating_sub(22_000);
        assert!(
            Precompiles::<Runtime>::new()
                .execute(&mut handle)
                .unwrap()
                .is_ok()
        );
        assert_eq!(
            pallet_balances::Pallet::<Runtime>::free_balance(&destination_account),
            amount.saturating_sub(cost)
        );
    });
}

#[test]
fn precompile_registry_addresses_are_unique() {
    let addresses = Precompiles::<Runtime>::used_addresses();
    let unique: BTreeSet<_> = addresses.into_iter().collect();
    assert_eq!(unique.len(), addresses.len());
}

#[test]
fn eip2537_is_registered_in_the_production_runtime() {
    new_test_ext().execute_with(|| {
        let precompiles = <Runtime as pallet_evm::Config>::PrecompilesValue::get();
        for (address, input_len, output_len, gas) in [
            (0x0b, 256, 128, 375),
            (0x0c, 160, 128, 12_000),
            (0x0d, 512, 256, 600),
            (0x0e, 288, 256, 22_500),
            (0x0f, 384, 32, 70_300),
            (0x10, 64, 128, 5_500),
            (0x11, 128, 256, 23_800),
        ] {
            let address = addr_from_index(address);
            let mut handle = MockHandle::new(
                address,
                Context {
                    address,
                    caller: addr_from_index(0xcafe),
                    apparent_value: U256::zero(),
                },
            );
            handle.input = vec![0; input_len];
            handle.gas_limit = gas;
            handle.is_static = true;
            let output = precompiles.execute(&mut handle).unwrap().unwrap();
            assert_eq!(output.output.len(), output_len);
            assert_eq!(handle.gas_used, gas);
        }
    });
}

// PROTECTED_REGRESSION: root register with no pending dividends fits existing evm gas limit; changes require explicit human approval.
#[test]
fn root_register_with_no_pending_dividends_fits_existing_evm_gas_limit() {
    // Exercise both admission paths with the deployment's subnet count. Reserving a
    // whole coldkey's basket flush here used to reject an otherwise sufficient gas limit.
    for validators in [0_u16, 64] {
        new_test_ext().execute_with(|| {
            type Subtensor = pallet_subtensor::Pallet<Runtime>;
            let root = subtensor_runtime_common::NetUid::ROOT;
            Subtensor::init_new_network(root, 1);
            Subtensor::set_max_allowed_uids(root, 64);
            Subtensor::set_immunity_period(root, 0);
            Subtensor::set_max_registrations_per_block(root, 100);
            Subtensor::set_target_registrations_per_interval(root, 100);
            Subtensor::set_min_burn(root, TaoBalance::ZERO);
            Subtensor::set_burn(root, TaoBalance::ZERO);
            pallet_subtensor::TotalNetworks::<Runtime>::put(128);
            for uid in 0..validators {
                let old: AccountId = H256::repeat_byte(uid.saturating_add(1) as u8).0.into();
                Subtensor::append_neuron(root, &old, 0);
            }
            let caller = addr_from_index(0xcafe);
            let coldkey = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(caller);
            add_balance_to_coldkey_account(&coldkey, TaoBalance::new(1_000_000_000));
            let hotkey = H256::repeat_byte(200);
            let address =
                addr_from_index(subtensor_precompiles::NeuronPrecompile::<Runtime>::INDEX);
            let mut handle = MockHandle::new(
                address,
                Context {
                    address,
                    caller,
                    apparent_value: U256::zero(),
                },
            );
            handle.input = encode_with_selector(selector_u32("rootRegister(bytes32)"), (hotkey,));
            handle.gas_limit = 5_000_000;
            Precompiles::<Runtime>::new()
                .execute(&mut handle)
                .unwrap()
                .unwrap();
            assert!(pallet_subtensor::Uids::<Runtime>::contains_key(
                root,
                AccountId::from(hotkey.0)
            ));
        });
    }
}

#[test]
fn balance_transfer_precompile_transfers_balance() {
    new_test_ext().execute_with(|| {
        let precompiles = Precompiles::<Runtime>::new();
        let precompile_addr = addr_from_index(BalanceTransferPrecompile::<Runtime>::INDEX);
        let dispatch_account: AccountId = BalanceTransferPrecompile::<Runtime>::account_id();
        let destination_raw = H256::repeat_byte(7);
        let destination_account: AccountId = destination_raw.0.into();

        let amount = 123_456;
        add_balance_to_coldkey_account(&dispatch_account, (amount * 2).into());

        let source_balance_before =
            pallet_balances::Pallet::<Runtime>::free_balance(&dispatch_account);
        let destination_balance_before =
            pallet_balances::Pallet::<Runtime>::free_balance(&destination_account);

        let result = execute_precompile(
            &precompiles,
            precompile_addr,
            addr_from_index(1),
            encode_with_selector(selector_u32("transfer(bytes32)"), (destination_raw,)),
            evm_apparent_value_from_substrate(amount),
        );
        let precompile_result =
            result.expect("expected precompile transfer call to be routed to a precompile");
        precompile_result.expect("expected successful precompile transfer dispatch");

        let source_balance_after =
            pallet_balances::Pallet::<Runtime>::free_balance(&dispatch_account);
        let destination_balance_after =
            pallet_balances::Pallet::<Runtime>::free_balance(&destination_account);

        assert_eq!(source_balance_after, source_balance_before - amount.into());
        assert_eq!(
            destination_balance_after,
            destination_balance_before + amount.into()
        );
    });
}

#[test]
fn balance_transfer_precompile_respects_dispatch_guard_policy() {
    new_test_ext().execute_with(|| {
        let precompiles = Precompiles::<Runtime>::new();
        let precompile_addr = addr_from_index(BalanceTransferPrecompile::<Runtime>::INDEX);
        let dispatch_account: AccountId = BalanceTransferPrecompile::<Runtime>::account_id();
        let caller = addr_from_index(1);
        let caller_account =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(caller);
        let destination_raw = H256::repeat_byte(8);
        let destination_account: AccountId = destination_raw.0.into();

        let amount = 1_000;
        add_balance_to_coldkey_account(&dispatch_account, 1_000_000_u64.into());

        let replacement_coldkey = AccountId::from([9u8; 32]);
        let replacement_hash =
            <Runtime as frame_system::Config>::Hashing::hash_of(&replacement_coldkey);
        pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::insert(
            &caller_account,
            (System::block_number(), replacement_hash),
        );

        let source_balance_before =
            pallet_balances::Pallet::<Runtime>::free_balance(&dispatch_account);
        let destination_balance_before =
            pallet_balances::Pallet::<Runtime>::free_balance(&destination_account);

        let result = execute_precompile(
            &precompiles,
            precompile_addr,
            caller,
            encode_with_selector(selector_u32("transfer(bytes32)"), (destination_raw,)),
            evm_apparent_value_from_substrate(amount),
        );
        let precompile_result =
            result.expect("expected precompile transfer call to be routed to a precompile");
        let failure = precompile_result
            .expect_err("expected transaction extension rejection on precompile dispatch");
        let message = match failure {
            PrecompileFailure::Error {
                exit_status: ExitError::Other(message),
            } => message,
            other => panic!("unexpected precompile failure: {other:?}"),
        };
        assert!(
            message.contains("dispatch execution failed: ColdkeySwapAnnounced"),
            "unexpected precompile failure: {message}"
        );

        let source_balance_after =
            pallet_balances::Pallet::<Runtime>::free_balance(&dispatch_account);
        let destination_balance_after =
            pallet_balances::Pallet::<Runtime>::free_balance(&destination_account);
        assert_eq!(source_balance_after, source_balance_before);
        assert_eq!(destination_balance_after, destination_balance_before);
    });
}

#[test]
fn proxy_precompile_preserves_outer_filter_across_nested_proxy() {
    new_test_ext().execute_with(|| {
        let precompiles = Precompiles::<Runtime>::new();
        let precompile_addr = addr_from_index(ProxyPrecompile::<Runtime>::INDEX);
        let caller = addr_from_index(2);
        let attacker = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(caller);
        let intermediate = AccountId::from([0x11; 32]);
        let victim = AccountId::from([0x22; 32]);
        let recipient = AccountId::from([0x33; 32]);

        add_balance_to_coldkey_account(&intermediate, 1_000_000_000_000_u64.into());
        add_balance_to_coldkey_account(&victim, 1_000_000_000_000_u64.into());
        pallet_subtensor_proxy::Pallet::<Runtime>::add_proxy_delegate(
            &intermediate,
            attacker,
            ProxyType::NonTransfer,
            0,
        )
        .unwrap();
        pallet_subtensor_proxy::Pallet::<Runtime>::add_proxy_delegate(
            &victim,
            intermediate.clone(),
            ProxyType::Any,
            0,
        )
        .unwrap();

        let amount = TaoBalance::from(10_000_u64);
        let transfer = node_subtensor_runtime::RuntimeCall::Balances(pallet_balances::Call::<
            Runtime,
        >::transfer_allow_death {
            dest: recipient.clone().into(),
            value: amount,
        });
        let nested = node_subtensor_runtime::RuntimeCall::Proxy(pallet_subtensor_proxy::Call::<
            Runtime,
        >::proxy {
            real: <<Runtime as frame_system::Config>::Lookup as StaticLookup>::Source::from(
                victim.clone(),
            ),
            force_proxy_type: Some(ProxyType::Any),
            call: Box::new(transfer),
        });
        let intermediate_word = H256::from_slice(intermediate.as_ref());
        let victim_before = pallet_balances::Pallet::<Runtime>::free_balance(&victim);
        let recipient_before = pallet_balances::Pallet::<Runtime>::free_balance(&recipient);

        let result = execute_precompile(
            &precompiles,
            precompile_addr,
            caller,
            encode_with_selector(
                selector_u32("proxyCall(bytes32,uint8[],uint8[])"),
                (
                    intermediate_word,
                    vec![u8::from(ProxyType::NonTransfer)],
                    nested.encode(),
                ),
            ),
            U256::zero(),
        )
        .expect("expected proxy call to route to the precompile");
        result.expect("the outer proxy dispatch itself should complete");

        assert_eq!(
            pallet_balances::Pallet::<Runtime>::free_balance(&victim),
            victim_before
        );
        assert_eq!(
            pallet_balances::Pallet::<Runtime>::free_balance(&recipient),
            recipient_before
        );
        assert_eq!(
            pallet_subtensor_proxy::LastCallResult::<Runtime>::get(&victim),
            Some(Err(frame_system::Error::<Runtime>::CallFiltered.into()))
        );
    });
}
