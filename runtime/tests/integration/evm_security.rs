#![allow(clippy::expect_used, clippy::unwrap_used)]

use ethereum::{
    AuthorizationListItem, EIP7702Transaction, TransactionAction, TransactionV3,
    eip2930::{MalleableTransactionSignature, TransactionSignature},
};
use node_subtensor_runtime::{Balances, BuildStorage, Runtime, RuntimeGenesisConfig, System};
use pallet_evm::{AccountProvider, AddressMapping, FeeCalculator, GasWeightMapping, Runner};
use precompile_utils::solidity::encode_with_selector;
use sp_core::{H160, H256, Pair, U256, ecdsa};
use subtensor_runtime_common::{TaoBalance, Token};

fn new_test_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .unwrap()
        .into();
    ext.execute_with(|| System::set_block_number(1));
    ext
}

fn fund(address: H160) {
    let account = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(address);
    let amount = TaoBalance::new(10_000_000_000);
    let credit = pallet_subtensor::Pallet::<Runtime>::mint_tao(amount);
    let _ = pallet_subtensor::Pallet::<Runtime>::spend_tao(&account, credit, amount).unwrap();
}

fn authorization() -> AuthorizationListItem {
    AuthorizationListItem {
        chain_id: 0,
        address: H160::from_low_u64_be(0x9000),
        nonce: U256::zero(),
        signature: MalleableTransactionSignature {
            odd_y_parity: false,
            r: H256::repeat_byte(1),
            s: H256::repeat_byte(2),
        },
    }
}

#[test]
fn transfer_all_preserves_evm_nonce_after_reaping_and_refunding() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        fund(source);
        let account = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(source);
        // Exercise an existing account, whose nonce predates the upgrade.
        frame_system::Account::<Runtime>::mutate(&account, |info| info.nonce = 7);
        let destination = H256::repeat_byte(0x44);
        let hash = sp_io::hashing::keccak_256(b"transferAll(bytes32,bool)");
        let selector = u32::from_be_bytes(hash[..4].try_into().unwrap());
        let fee = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
        let result = <Runtime as pallet_evm::Config>::Runner::call(
            source,
            H160::from_low_u64_be(2048),
            encode_with_selector(selector, (destination, false)),
            U256::zero(),
            500_000,
            Some(fee),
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
        assert!(
            Balances::free_balance(sp_runtime::AccountId32::from(destination.0))
                > TaoBalance::new(0)
        );
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::from(8)
        );

        fund(source);
        let replay = <Runtime as pallet_evm::Config>::Runner::call(
            source,
            H160::from_low_u64_be(0x8200),
            vec![],
            U256::zero(),
            21_000,
            Some(fee),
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
        .unwrap_err();
        assert!(matches!(
            replay.error,
            pallet_evm::Error::<Runtime>::InvalidNonce
        ));
    });
}

#[test]
fn oversized_authorizations_are_rejected_even_without_runner_validation() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        fund(source);
        for validate in [true, false] {
            let result = <Runtime as pallet_evm::Config>::Runner::call(
                source,
                H160::from_low_u64_be(0x8200),
                vec![],
                U256::zero(),
                21_000,
                Some(<Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0),
                None,
                None,
                vec![],
                vec![authorization(); 256],
                true,
                validate,
                None,
                None,
                <Runtime as pallet_evm::Config>::config(),
            );
            assert!(matches!(
                result.unwrap_err().error,
                pallet_evm::Error::<Runtime>::AuthorizationListTooLarge
            ));
            assert_eq!(
                System::account_nonce(
                    <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(source)
                ),
                0
            );
        }
    });
}

#[test]
fn create_and_create2_reject_oversized_authorizations_before_execution() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        fund(source);
        for validate in [true, false] {
            let fee = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
            let result = <Runtime as pallet_evm::Config>::Runner::create(
                source,
                vec![],
                U256::zero(),
                21_000,
                Some(fee),
                None,
                None,
                vec![],
                vec![],
                true,
                vec![authorization(); 256],
                true,
                validate,
                None,
                None,
                <Runtime as pallet_evm::Config>::config(),
            )
            .unwrap_err();
            assert!(matches!(
                result.error,
                pallet_evm::Error::<Runtime>::AuthorizationListTooLarge
            ));
            let result = <Runtime as pallet_evm::Config>::Runner::create2(
                source,
                vec![],
                H256::zero(),
                U256::zero(),
                21_000,
                Some(fee),
                None,
                None,
                vec![],
                vec![],
                true,
                vec![authorization(); 256],
                true,
                validate,
                None,
                None,
                <Runtime as pallet_evm::Config>::config(),
            )
            .unwrap_err();
            assert!(matches!(
                result.error,
                pallet_evm::Error::<Runtime>::AuthorizationListTooLarge
            ));
        }
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::zero()
        );
    });
}

#[test]
fn ethereum_rejects_oversized_authorizations_before_signature_validation() {
    new_test_ext().execute_with(|| {
        let transaction = TransactionV3::EIP7702(EIP7702Transaction {
            chain_id: 0,
            nonce: U256::zero(),
            max_priority_fee_per_gas: U256::zero(),
            max_fee_per_gas: U256::zero(),
            gas_limit: U256::from(21_000),
            destination: TransactionAction::Call(H160::from_low_u64_be(0x8200)),
            value: U256::zero(),
            data: vec![],
            access_list: vec![],
            authorization_list: vec![authorization(); 256],
            signature: TransactionSignature::new(false, H256::repeat_byte(1), H256::repeat_byte(2))
                .unwrap(),
        });
        let expected = sp_runtime::transaction_validity::TransactionValidityError::Invalid(
            sp_runtime::transaction_validity::InvalidTransaction::Custom(
                fp_evm::TransactionValidationError::AuthorizationListTooLarge as u8,
            ),
        );
        assert_eq!(
            pallet_ethereum::Call::<Runtime>::transact {
                transaction: transaction.clone()
            }
            .check_self_contained(),
            Some(Err(expected)),
        );
        assert_eq!(
            pallet_ethereum::Pallet::<Runtime>::validate_transaction_in_block(
                H160::zero(),
                &transaction
            ),
            Err(expected)
        );
    });
}

#[test]
fn valid_authorization_is_applied_after_validation() {
    for funded_authority in [false, true] {
        new_test_ext().execute_with(|| {
            let source = H160::from_low_u64_be(0x8100);
            fund(source);
            let mut authorization = authorization();
            let pair = ecdsa::Pair::from_seed(&[0x41; 32]);
            let signature = pair.sign_prehashed(&authorization.authorization_message_hash().0);
            authorization.signature = MalleableTransactionSignature {
                odd_y_parity: signature.0[64] != 0,
                r: H256::from_slice(&signature.0[..32]),
                s: H256::from_slice(&signature.0[32..64]),
            };
            let authority = authorization.authorizing_address().unwrap();
            if funded_authority {
                fund(authority);
            }
            let destination = authorization.address;
            let result = <Runtime as pallet_evm::Config>::Runner::call(
                source,
                H160::from_low_u64_be(0x8200),
                vec![],
                U256::zero(),
                46_000,
                Some(<Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0),
                None,
                None,
                vec![],
                vec![authorization],
                true,
                true,
                None,
                None,
                <Runtime as pallet_evm::Config>::config(),
            )
            .unwrap();
            assert!(result.exit_reason.is_succeed());
            // A nonempty authority refunds 12,500 gas, capped at one fifth of
            // the 46,000 spent. Empty authorities retain the full intrinsic cost.
            let expected_gas = U256::from(if funded_authority { 36_800 } else { 46_000 });
            assert_eq!(result.used_gas.standard, expected_gas);
            assert_eq!(result.used_gas.effective, expected_gas);
            let mut code = vec![0xef, 0x01, 0x00];
            code.extend_from_slice(destination.as_bytes());
            assert_eq!(pallet_evm::AccountCodes::<Runtime>::get(authority), code);
            assert_eq!(
                pallet_evm::Pallet::<Runtime>::account_basic(&authority)
                    .0
                    .nonce,
                U256::one()
            );
        });
    }
}

#[test]
fn maximum_authorization_count_is_accepted_and_charged() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        fund(source);
        let mut invalid = authorization();
        invalid.signature.r = H256::zero();
        invalid.signature.s = H256::zero();
        let result = <Runtime as pallet_evm::Config>::Runner::call(
            source,
            H160::from_low_u64_be(0x8200),
            vec![],
            U256::zero(),
            21_000 + 255 * 25_000,
            Some(<Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0),
            None,
            None,
            vec![],
            vec![invalid; 255],
            true,
            true,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .unwrap();
        assert!(result.exit_reason.is_succeed());
        assert_eq!(result.used_gas.standard, U256::from(21_000 + 255 * 25_000));
        assert_eq!(result.used_gas.effective, U256::from(21_000 + 255 * 25_000));
    });
}

#[test]
fn insufficient_authorization_gas_is_rejected_without_validation() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        fund(source);
        let result = <Runtime as pallet_evm::Config>::Runner::call(
            source,
            H160::from_low_u64_be(0x8200),
            vec![],
            U256::zero(),
            21_000,
            Some(<Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0),
            None,
            None,
            vec![],
            vec![authorization(); 255],
            true,
            false,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .unwrap_err();
        assert!(matches!(
            result.error,
            pallet_evm::Error::<Runtime>::GasLimitTooLow
        ));
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::zero()
        );
    });
}

#[test]
fn retained_nonce_survives_native_reaping_and_tracks_native_increments() {
    new_test_ext().execute_with(|| {
        type Provider = <Runtime as pallet_evm::Config>::AccountProvider;
        let source = H160::from_low_u64_be(0x8100);
        fund(source);
        let account = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(source);
        Provider::inc_account_nonce(&account);
        Balances::transfer_all(
            node_subtensor_runtime::RuntimeOrigin::signed(account.clone()),
            sp_runtime::MultiAddress::Id(sp_runtime::AccountId32::from([0x44; 32])),
            false,
        )
        .unwrap();
        assert!(!frame_system::Account::<Runtime>::contains_key(&account));
        assert_eq!(Provider::account_nonce(&account), 1);
        fund(source);
        Provider::inc_account_nonce(&account);
        assert_eq!(System::account_nonce(&account), 2);
        // Native transactions can advance the shared nonce further.
        frame_system::Account::<Runtime>::mutate(&account, |info| info.nonce = 10);
        assert_eq!(Provider::account_nonce(&account), 10);
        Provider::inc_account_nonce(&account);
        assert_eq!(Provider::account_nonce(&account), 11);
        assert_eq!(System::account_nonce(&account), 11);
    });
}

#[test]
fn explicit_contract_deletion_preserves_existing_nonce_reset_semantics() {
    new_test_ext().execute_with(|| {
        type Provider = <Runtime as pallet_evm::Config>::AccountProvider;
        let address = H160::from_low_u64_be(0x8300);
        let account = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(address);
        pallet_evm::Pallet::<Runtime>::create_account(address, vec![0x00], None).unwrap();
        Provider::inc_account_nonce(&account);
        assert_eq!(Provider::account_nonce(&account), 1);
        pallet_evm::Pallet::<Runtime>::remove_account(&address);
        assert!(!pallet_evm::AccountNonces::<Runtime>::contains_key(
            &account
        ));
        assert_eq!(Provider::account_nonce(&account), 0);
    });
}

#[test]
fn retained_nonce_does_not_wrap_at_the_native_nonce_limit() {
    new_test_ext().execute_with(|| {
        type Provider = <Runtime as pallet_evm::Config>::AccountProvider;
        let address = H160::from_low_u64_be(0x8100);
        fund(address);
        let account = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(address);
        frame_system::Account::<Runtime>::mutate(&account, |info| info.nonce = u32::MAX);
        assert_eq!(
            Provider::try_inc_account_nonce(&account),
            Err(fp_evm::ExitError::MaxNonce)
        );
        assert_eq!(Provider::account_nonce(&account), u32::MAX);
        assert_eq!(System::account_nonce(&account), u32::MAX);
    });
}

#[test]
fn ordinary_transfer_uses_21000_gas_with_external_weight_metering() {
    for gas_limit in [21_000, 100_000] {
        new_test_ext().execute_with(|| {
            let source = H160::from_low_u64_be(0x8100);
            let destination = H160::from_low_u64_be(0x8200);
            fund(source);
            fund(destination);
            let source_account =
                <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(source);
            let destination_account =
                <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(destination);
            let source_before = Balances::free_balance(&source_account).to_u64();
            let destination_before = Balances::free_balance(&destination_account).to_u64();
            let price = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
            let result = <Runtime as pallet_evm::Config>::Runner::call(
                source,
                destination,
                vec![],
                U256::from(1_000_000_000u64),
                gas_limit,
                Some(price),
                None,
                None,
                vec![],
                vec![],
                true,
                true,
                Some(
                    <Runtime as pallet_evm::Config>::GasWeightMapping::gas_to_weight(
                        gas_limit, true,
                    ),
                ),
                Some(0),
                <Runtime as pallet_evm::Config>::config(),
            )
            .unwrap();
            assert!(result.exit_reason.is_succeed(), "{:?}", result.exit_reason);
            assert_eq!(result.used_gas.standard, U256::from(21_000));
            assert_eq!(result.used_gas.effective, U256::from(21_000));
            let fee = U256::from(21_000)
                .checked_mul(price)
                .unwrap()
                .checked_div(U256::from(1_000_000_000))
                .unwrap()
                .as_u64();
            assert_eq!(
                Balances::free_balance(&source_account).to_u64(),
                source_before
                    .checked_sub(fee)
                    .unwrap()
                    .checked_sub(1)
                    .unwrap()
            );
            assert_eq!(
                Balances::free_balance(&destination_account).to_u64(),
                destination_before.checked_add(1).unwrap()
            );
            let weight = result.weight_info.unwrap();
            assert!(weight.ref_time_usage.unwrap() > 0);
            assert!(weight.proof_size_usage.unwrap() > 0);
            assert_eq!(
                pallet_evm::Pallet::<Runtime>::account_basic(&source)
                    .0
                    .nonce,
                U256::one()
            );
            assert_eq!(
                pallet_evm::AccountNonces::<Runtime>::get(&source_account),
                1
            );
        });
    }
}

#[test]
fn ordinary_transfer_preserves_intrinsic_boundary_and_rpc_weight_fallback() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        let destination = H160::from_low_u64_be(0x8200);
        fund(source);
        fund(destination);
        let source_account =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(source);
        let balance_before = Balances::free_balance(&source_account);
        let price = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
        let call = |gas_limit, is_transactional| {
            <Runtime as pallet_evm::Config>::Runner::call(
                source,
                destination,
                vec![],
                U256::zero(),
                gas_limit,
                Some(price),
                None,
                None,
                vec![],
                vec![],
                is_transactional,
                true,
                None,
                None,
                <Runtime as pallet_evm::Config>::config(),
            )
        };
        let error = call(20_999, true).unwrap_err();
        assert!(matches!(
            error.error,
            pallet_evm::Error::<Runtime>::GasLimitTooLow
        ));
        assert_eq!(Balances::free_balance(&source_account), balance_before);
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::zero()
        );

        // RPC calls omit an explicit external weight limit; the runner must
        // still meter alias lookups while retaining the standard gas schedule.
        let result = call(21_000, false).unwrap();
        assert!(result.exit_reason.is_succeed(), "{:?}", result.exit_reason);
        assert_eq!(result.used_gas.standard, U256::from(21_000));
        assert_eq!(result.used_gas.effective, U256::from(21_000));
        assert!(result.weight_info.unwrap().ref_time_usage.unwrap() > 0);
        assert_eq!(Balances::free_balance(&source_account), balance_before);
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::one()
        );
    });
}

#[test]
fn ordinary_21000_gas_transfer_credits_registered_alias_owner() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        let destination = H160::repeat_byte(0x82);
        let mut owner_bytes = [42; 32];
        owner_bytes[..20].copy_from_slice(destination.as_bytes());
        let owner = sp_runtime::AccountId32::new(owner_bytes);
        let legacy_destination =
            pallet_evm::HashedAddressMapping::<sp_runtime::traits::BlakeTwo256>::into_account_id(
                destination,
            );
        // Model a permanent binding established before the transfer. The
        // recipient's full native account must receive the EVM value.
        pallet_hashed_accounts::EvmAliases::<Runtime>::insert(destination.0, &owner);
        fund(source);
        fund(destination);
        let owner_before = Balances::free_balance(&owner).to_u64();
        let owner_nonce = System::account_nonce(&owner);
        let legacy_before = Balances::free_balance(&legacy_destination);
        let result = <Runtime as pallet_evm::Config>::Runner::call(
            source,
            destination,
            vec![],
            U256::from(1_000_000_000u64),
            21_000,
            Some(<Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0),
            None,
            None,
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
        assert_eq!(result.used_gas.standard, U256::from(21_000));
        assert_eq!(result.used_gas.effective, U256::from(21_000));
        assert_eq!(
            Balances::free_balance(&owner).to_u64(),
            owner_before.checked_add(1).unwrap()
        );
        assert_eq!(Balances::free_balance(&legacy_destination), legacy_before);
        assert_eq!(System::account_nonce(&owner), owner_nonce);
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::one()
        );
    });
}

#[test]
fn empty_create_and_create2_preserve_53000_intrinsic_gas() {
    for create2 in [false, true] {
        for is_transactional in [false, true] {
            new_test_ext().execute_with(|| {
                let source = H160::from_low_u64_be(0x8100);
                fund(source);
                let price = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
                let config = <Runtime as pallet_evm::Config>::config();
                // The whitelist is disabled explicitly for this deployment
                // fixture. Empty init code has no execution or calldata cost.
                let result = if create2 {
                    <Runtime as pallet_evm::Config>::Runner::create2(
                        source,
                        vec![],
                        H256::zero(),
                        U256::zero(),
                        53_000,
                        Some(price),
                        None,
                        None,
                        vec![],
                        vec![],
                        true,
                        vec![],
                        is_transactional,
                        true,
                        None,
                        None,
                        config,
                    )
                } else {
                    <Runtime as pallet_evm::Config>::Runner::create(
                        source,
                        vec![],
                        U256::zero(),
                        53_000,
                        Some(price),
                        None,
                        None,
                        vec![],
                        vec![],
                        true,
                        vec![],
                        is_transactional,
                        true,
                        None,
                        None,
                        config,
                    )
                }
                .unwrap();
                assert!(result.exit_reason.is_succeed(), "{:?}", result.exit_reason);
                assert_eq!(result.used_gas.standard, U256::from(53_000));
                assert_eq!(result.used_gas.effective, U256::from(53_000));
                assert!(result.weight_info.unwrap().ref_time_usage.unwrap() > 0);
                assert_eq!(
                    pallet_evm::Pallet::<Runtime>::account_basic(&source)
                        .0
                        .nonce,
                    U256::one()
                );
                assert_eq!(
                    pallet_evm::Pallet::<Runtime>::account_basic(&result.value)
                        .0
                        .nonce,
                    U256::one()
                );
                assert!(pallet_evm::AccountCodes::<Runtime>::get(result.value).is_empty());
            });
        }
    }
}

fn run_evm_call(
    source: H160,
    target: H160,
    gas_limit: u64,
    nonce: Option<U256>,
    auths: Vec<AuthorizationListItem>,
) -> pallet_evm::CallInfo {
    let price = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0;
    <Runtime as pallet_evm::Config>::Runner::call(
        source,
        target,
        vec![],
        U256::zero(),
        gas_limit,
        Some(price),
        None,
        nonce,
        vec![],
        auths,
        true,
        true,
        None,
        None,
        <Runtime as pallet_evm::Config>::config(),
    )
    .unwrap()
}

#[test]
fn eip1153_tstore_reverts_when_subcall_reverts_and_persists_on_success() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        let reverting_callee = H160::from_low_u64_be(0x9100);
        let succeeding_callee = H160::from_low_u64_be(0x9102);
        let caller_rev = H160::from_low_u64_be(0x9101);
        let caller_ok = H160::from_low_u64_be(0x9103);
        fund(source);

        // PUSH1 0x42, PUSH1 0x00, TSTORE, PUSH1 0x00, PUSH1 0x00, REVERT
        pallet_evm::AccountCodes::<Runtime>::insert(
            reverting_callee,
            vec![0x60, 0x42, 0x60, 0x00, 0x5d, 0x60, 0x00, 0x60, 0x00, 0xfd],
        );
        // PUSH1 0x42, PUSH1 0x00, TSTORE, STOP
        pallet_evm::AccountCodes::<Runtime>::insert(
            succeeding_callee,
            vec![0x60, 0x42, 0x60, 0x00, 0x5d, 0x00],
        );
        // DELEGATECALL(50_000, callee, 0, 0, 0, 0), POP, PUSH1 0, TLOAD, PUSH1 0, MSTORE, RETURN(0, 32)
        let make_caller = |hi: u8, lo: u8| {
            vec![
                0x60, 0x00, 0x60, 0x00, 0x60, 0x00, 0x60, 0x00, 0x61, hi, lo, 0x61, 0xc3, 0x50,
                0xf4, 0x50, 0x60, 0x00, 0x5c, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xf3,
            ]
        };
        pallet_evm::AccountCodes::<Runtime>::insert(caller_rev, make_caller(0x91, 0x00));
        pallet_evm::AccountCodes::<Runtime>::insert(caller_ok, make_caller(0x91, 0x02));

        let rev_res = run_evm_call(source, caller_rev, 200_000, None, vec![]);
        assert!(
            rev_res.exit_reason.is_succeed(),
            "{:?}",
            rev_res.exit_reason
        );
        assert_eq!(rev_res.value, vec![0u8; 32]);

        let ok_res = run_evm_call(source, caller_ok, 200_000, None, vec![]);
        assert!(ok_res.exit_reason.is_succeed(), "{:?}", ok_res.exit_reason);
        assert_eq!(ok_res.value, U256::from(0x42).to_big_endian().to_vec());

        // Multi-level: parent sets slot 0 = 0x11, calls mid which commits a child write (0x42),
        // overwrites twice (0x55 -> 0x66) in the same frame, then reverts -> parent still sees 0x11.
        let mid_rev = H160::from_low_u64_be(0x9104);
        let outer_nested = H160::from_low_u64_be(0x9105);
        pallet_evm::AccountCodes::<Runtime>::insert(
            mid_rev,
            vec![
                0x60, 0x00, 0x60, 0x00, 0x60, 0x00, 0x60, 0x00, 0x61, 0x91, 0x02, 0x61, 0x9c, 0x40,
                0xf4, 0x50, // DELEGATECALL(40_000, succeeding_callee) -> commits 0x42
                0x60, 0x55, 0x60, 0x00, 0x5d, // TSTORE(0, 0x55)
                0x60, 0x66, 0x60, 0x00, 0x5d, // TSTORE(0, 0x66) (same frame overwrite)
                0x60, 0x00, 0x60, 0x00, 0xfd, // REVERT
            ],
        );
        let mut nested_code = vec![0x60, 0x11, 0x60, 0x00, 0x5d]; // TSTORE(0, 0x11)
        nested_code.extend_from_slice(&make_caller(0x91, 0x04));
        pallet_evm::AccountCodes::<Runtime>::insert(outer_nested, nested_code);
        let nested_res = run_evm_call(source, outer_nested, 300_000, None, vec![]);
        assert!(
            nested_res.exit_reason.is_succeed(),
            "{:?}",
            nested_res.exit_reason
        );
        assert_eq!(nested_res.value, U256::from(0x11).to_big_endian().to_vec());
    });
}

#[test]
fn eip7702_delegated_eoa_transacts_and_zero_revocation_clears_code_preserving_nonce() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        let dest = H160::from_low_u64_be(0x8200);
        let pair = ecdsa::Pair::from_seed(&[0x52; 32]);
        let sign_auth = |signer: &ecdsa::Pair, address: H160, nonce: u64| {
            let mut auth = AuthorizationListItem {
                chain_id: 0,
                address,
                nonce: U256::from(nonce),
                signature: MalleableTransactionSignature {
                    odd_y_parity: false,
                    r: H256::zero(),
                    s: H256::zero(),
                },
            };
            let sig = signer.sign_prehashed(&auth.authorization_message_hash().0);
            auth.signature = MalleableTransactionSignature {
                odd_y_parity: sig.0[64] != 0,
                r: H256::from_slice(&sig.0[..32]),
                s: H256::from_slice(&sig.0[32..64]),
            };
            auth
        };

        let delegate = H160::from_low_u64_be(0x9000);
        let delegate_auth = sign_auth(&pair, delegate, 0);
        let authority = delegate_auth.authorizing_address().unwrap();
        let authority_account =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(authority);
        fund(source);
        fund(authority);

        let res = run_evm_call(source, dest, 60_000, None, vec![delegate_auth]);
        assert!(res.exit_reason.is_succeed());
        assert!(evm::is_delegation_designator(&pallet_evm::AccountCodes::<
            Runtime,
        >::get(authority)));
        assert_eq!(
            pallet_evm::AccountNonces::<Runtime>::get(&authority_account),
            1
        );

        // Delegated EOA must pass EIP-3607 and be able to originate transactions.
        let eoa_tx = run_evm_call(authority, dest, 21_000, Some(U256::from(1)), vec![]);
        assert!(eoa_tx.exit_reason.is_succeed());
        assert_eq!(
            pallet_evm::AccountNonces::<Runtime>::get(&authority_account),
            2
        );

        // Revoking to 0x0 must remove AccountCodes/AccountCodesMetadata while preserving nonce.
        let rev = run_evm_call(
            source,
            dest,
            60_000,
            None,
            vec![sign_auth(&pair, H160::zero(), 2)],
        );
        assert!(rev.exit_reason.is_succeed());
        assert!(!pallet_evm::AccountCodes::<Runtime>::contains_key(
            authority
        ));
        assert!(!pallet_evm::AccountCodesMetadata::<Runtime>::contains_key(
            authority
        ));
        assert_eq!(
            pallet_evm::AccountNonces::<Runtime>::get(&authority_account),
            3
        );
        // Funded EOA (providers > 0) must not leak `sufficients` across delegate/revoke cycles.
        assert_eq!(
            frame_system::Pallet::<Runtime>::sufficients(&authority_account),
            0
        );

        // Zero-provider pre-migration authority (sufficients = 1, providers = 0, no AccountNonces,
        // system nonce = 2): revoking to 0x0 must not reap the account and reset its nonce to 1.
        let legacy_pair = ecdsa::Pair::from_seed(&[0x53; 32]);
        let legacy_rev_auth = sign_auth(&legacy_pair, H160::zero(), 2);
        let legacy_addr = legacy_rev_auth.authorizing_address().unwrap();
        let legacy_account =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(legacy_addr);
        pallet_evm::AccountCodes::<Runtime>::insert(
            legacy_addr,
            [&[0xef, 0x01, 0x00][..], delegate.as_bytes()].concat(),
        );
        frame_system::Pallet::<Runtime>::inc_sufficients(&legacy_account);
        frame_system::Pallet::<Runtime>::inc_account_nonce(&legacy_account);
        frame_system::Pallet::<Runtime>::inc_account_nonce(&legacy_account);
        assert_eq!(
            frame_system::Pallet::<Runtime>::providers(&legacy_account),
            0
        );
        assert_eq!(
            pallet_evm::AccountNonces::<Runtime>::get(&legacy_account),
            0
        );

        let legacy_rev = run_evm_call(source, dest, 60_000, None, vec![legacy_rev_auth]);
        assert!(legacy_rev.exit_reason.is_succeed());
        assert!(!pallet_evm::AccountCodes::<Runtime>::contains_key(
            legacy_addr
        ));
        assert_eq!(
            pallet_evm::AccountNonces::<Runtime>::get(&legacy_account),
            3
        );
    });
}

#[test]
fn self_call_cannot_forge_msg_value_exceeding_balance() {
    new_test_ext().execute_with(|| {
        let source = H160::from_low_u64_be(0x8100);
        let target = H160::from_low_u64_be(0x9200);
        fund(source);

        // If CALLVALUE != 0 -> STOP; else self-CALL with value = 1e18 and return CALL status.
        pallet_evm::AccountCodes::<Runtime>::insert(
            target,
            vec![
                0x34, 0x15, 0x60, 0x06, 0x57, 0x00, 0x5b, // guard on CALLVALUE
                0x60, 0x00, 0x60, 0x00, 0x60, 0x00, 0x60, 0x00, // args/ret offsets & sizes
                0x67, 0x0d, 0xe0, 0xb6, 0xb3, 0xa7, 0x64, 0x00, 0x00, // value = 1e18
                0x30, // ADDRESS
                0x61, 0xc3, 0x50, // gas = 50_000
                0xf1, // CALL
                0x60, 0x00, 0x52, // MSTORE(0, success)
                0x60, 0x20, 0x60, 0x00, 0xf3, // RETURN(0, 32)
            ],
        );

        let res = run_evm_call(source, target, 200_000, None, vec![]);
        assert!(res.exit_reason.is_succeed(), "{:?}", res.exit_reason);
        assert_eq!(
            res.value,
            vec![0u8; 32],
            "self-CALL forged msg.value on 0-balance contract"
        );
    });
}
