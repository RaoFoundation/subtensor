#![allow(clippy::unwrap_used)]

use codec::Encode;
use frame_support::{
    dispatch::DispatchClass,
    traits::{Currency, ReservableCurrency},
};
use node_subtensor_runtime::{
    Address, Balances, BuildStorage, Executive, Runtime, RuntimeCall, RuntimeGenesisConfig,
    SignedPayload, System, SystemCall, TransactionPayment, UncheckedExtrinsic, check_mortality,
    check_nonce, check_nonzero_sender, sudo_wrapper, transaction_payment_wrapper,
};
use pallet_evm::{
    AddressMapping, BalanceConverter, EvmBalance, FeeCalculator, GasWeightMapping, Runner,
};
use precompile_utils::solidity::encode_with_selector;
use sp_core::{H160, H256, Pair, U256, sr25519};
use sp_runtime::generic::Era;
use subtensor_precompiles::{NeuronPrecompile, PrecompileExt};
use subtensor_runtime_common::{AccountId, Signature, TaoBalance, Token};

type Subtensor = pallet_subtensor::Pallet<Runtime>;

const FUNDS: TaoBalance = TaoBalance::new(10_000_000_000);
const RESERVED: TaoBalance = TaoBalance::new(200_000_000);

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .unwrap()
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn fund(account: &AccountId) {
    let credit = Subtensor::mint_tao(FUNDS);
    let _ = Subtensor::spend_tao(account, credit, FUNDS).unwrap();
}

fn swap(destination: AccountId) -> RuntimeCall {
    RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_coldkey {
        destination_coldkey: destination,
    })
}

fn signed_tx(pair: &sr25519::Pair, call: RuntimeCall) -> UncheckedExtrinsic {
    let account = AccountId::from(pair.public());
    let extra: node_subtensor_runtime::TxExtension = (
        (
            check_nonzero_sender::CheckNonZeroSender::new(),
            frame_system::CheckSpecVersion::new(),
            frame_system::CheckTxVersion::new(),
            frame_system::CheckGenesis::new(),
            check_mortality::CheckMortality::from(Era::Immortal),
            check_nonce::CheckNonce::from(System::account_nonce(&account)),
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
    );
    let signature = SignedPayload::new(call.clone(), extra.clone())
        .unwrap()
        .using_encoded(|payload| pair.sign(payload));
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(account),
        Signature::Sr25519(signature),
        extra,
    )
}

// PROTECTED_REGRESSION: successful coldkey swaps deliver unused fees to their destination;
// changes require explicit human approval.
#[test]
fn native_swap_refunds_the_destination_with_or_without_a_source_reserve() {
    for reserve in [TaoBalance::ZERO, RESERVED] {
        new_test_ext().execute_with(|| {
            let pair = sr25519::Pair::from_seed(&[31; 32]);
            let source = AccountId::from(pair.public());
            let destination = AccountId::from([32; 32]);
            fund(&source);
            Balances::reserve(&source, reserve).unwrap();

            let initial = Balances::total_issuance();
            let tx = signed_tx(&pair, swap(destination.clone()));
            let estimated_fee =
                TransactionPayment::query_info(tx.clone(), tx.encoded_size() as u32).partial_fee;
            Executive::apply_extrinsic(tx).unwrap().unwrap();
            let actual_fee = System::events()
                .iter()
                .find_map(|record| match &record.event {
                    node_subtensor_runtime::RuntimeEvent::TransactionPayment(
                        pallet_transaction_payment::Event::TransactionFeePaid {
                            actual_fee, ..
                        },
                    ) => Some(*actual_fee),
                    _ => None,
                })
                .unwrap();
            assert!(actual_fee < estimated_fee);
            let cost = Subtensor::get_key_swap_cost();
            let source_free = if reserve == TaoBalance::ZERO {
                TaoBalance::ZERO
            } else {
                Balances::minimum_balance()
            };
            assert_eq!(Balances::free_balance(&source), source_free);
            assert_eq!(Balances::reserved_balance(&source), reserve);
            assert_eq!(
                Balances::free_balance(&destination),
                FUNDS
                    .saturating_sub(source_free)
                    .saturating_sub(reserve)
                    .saturating_sub(cost)
                    .saturating_sub(actual_fee),
            );
            assert_eq!(
                Balances::total_issuance(),
                initial.saturating_sub(cost).saturating_sub(actual_fee)
            );
        });
    }
}

#[test]
fn batch_rollback_keeps_native_swap_refund_with_the_payer() {
    new_test_ext().execute_with(|| {
        let pair = sr25519::Pair::from_seed(&[33; 32]);
        let source = AccountId::from(pair.public());
        let destination = AccountId::from([34; 32]);
        fund(&source);
        let call = RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
            calls: vec![
                swap(destination.clone()),
                RuntimeCall::System(SystemCall::set_heap_pages { pages: 64 }),
            ],
        });
        let tx = signed_tx(&pair, call);
        let estimated_fee =
            TransactionPayment::query_info(tx.clone(), tx.encoded_size() as u32).partial_fee;
        assert!(Executive::apply_extrinsic(tx).unwrap().is_err());
        assert_eq!(Balances::free_balance(&destination), TaoBalance::ZERO);
        let remaining = Balances::free_balance(&source);
        assert!(remaining > FUNDS.saturating_sub(estimated_fee));
        assert!(remaining < FUNDS);
    });
}

// PROTECTED_REGRESSION: EVM coldkey swaps deliver unused gas to the destination and
// preserve the sender's EVM nonce across reaping; changes require explicit human approval.
#[test]
fn evm_swap_refunds_the_destination_and_preserves_the_sender_nonce() {
    new_test_ext().execute_with(|| {
        let sender = H160::from_low_u64_be(0x8113);
        let source = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(sender);
        let destination = H256::repeat_byte(0x45);
        let destination_account = AccountId::from(destination.0);
        fund(&source);
        frame_system::Account::<Runtime>::mutate(&source, |info| info.nonce = 7);
        let hash = sp_io::hashing::keccak_256(b"swapColdkey(bytes32)");
        let selector = u32::from_be_bytes(hash[..4].try_into().unwrap());
        let min_gas_price = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
        let max_weight = <Runtime as frame_system::Config>::BlockWeights::get()
            .get(DispatchClass::Normal)
            .max_extrinsic
            .unwrap();
        let gas_limit =
            <Runtime as pallet_evm::Config>::GasWeightMapping::weight_to_gas(max_weight)
                .saturating_sub(22_000);
        let result = <Runtime as pallet_evm::Config>::Runner::call(
            sender,
            H160::from_low_u64_be(NeuronPrecompile::<Runtime>::INDEX.into()),
            encode_with_selector(selector, (destination,)),
            U256::zero(),
            gas_limit,
            Some(min_gas_price),
            None,
            Some(U256::from(7)),
            vec![],
            vec![],
            true,
            true,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .unwrap();
        assert!(result.exit_reason.is_succeed(), "{:?}", result.exit_reason);
        assert!(result.used_gas.effective < U256::from(gas_limit));
        let evm_fee = EvmBalance::new(result.used_gas.effective.saturating_mul(min_gas_price));
        let actual_fee =
            <Runtime as pallet_evm::Config>::BalanceConverter::into_substrate_balance(evm_fee)
                .unwrap();
        let cost = Subtensor::get_key_swap_cost();
        assert!(!frame_system::Account::<Runtime>::contains_key(&source));
        assert_eq!(
            Balances::free_balance(&destination_account),
            FUNDS
                .saturating_sub(cost)
                .saturating_sub(TaoBalance::new(actual_fee.into_u64_saturating())),
        );
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&sender)
                .0
                .nonce,
            U256::from(8)
        );
    });
}
