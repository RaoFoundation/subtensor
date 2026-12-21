#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
use crate::{AlphaFeeHandler, SubtensorTxFeeHandler, TransactionFeeHandler, TransactionSource};
use approx::assert_abs_diff_eq;
use frame_support::dispatch::GetDispatchInfo;
use frame_support::pallet_prelude::Zero;
use frame_support::{assert_err, assert_ok};
use pallet_subtensor::weights::WeightInfo;
use sp_runtime::{
    traits::{AccountIdConversion, DispatchTransaction, TransactionExtension, TxBaseImplication},
    transaction_validity::{InvalidTransaction, TransactionValidityError},
};
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::AlphaBalance;
use subtensor_swap_interface::SwapHandler;

use mock::*;
mod block_author;
mod mock;

#[test]
fn fee_parameters_have_spec_600_defaults_and_take_effect_immediately() {
    new_test_ext().execute_with(|| {
        use frame_support::weights::{Weight, WeightToFee};
        use pallet_transaction_payment::MultiplierUpdate;
        assert_eq!(
            crate::LinearWeightToFee::<Test>::weight_to_fee(&Weight::from_parts(1_000_000, 0)),
            TaoBalance::new(250)
        );
        assert_eq!(
            crate::LinearLengthToFee::<Test>::weight_to_fee(&Weight::from_parts(100, 0)),
            TaoBalance::new(50)
        );
        assert_eq!(
            crate::StorageFeeMultiplier::<Test>::min(),
            sp_runtime::FixedU128::from_u32(1)
        );
        crate::transaction_fee_parameters::WeightFeePerRefTime::<Test>::put(
            sp_runtime::Perbill::zero(),
        );
        crate::transaction_fee_parameters::LengthFeePerByte::<Test>::put(
            sp_runtime::Perbill::zero(),
        );
        crate::transaction_fee_parameters::MinimumFeeMultiplier::<Test>::put(
            sp_runtime::FixedU128::zero(),
        );
        assert!(
            crate::LinearWeightToFee::<Test>::weight_to_fee(&Weight::from_parts(1_000_000, 0))
                .is_zero()
        );
        assert!(
            crate::LinearLengthToFee::<Test>::weight_to_fee(&Weight::from_parts(100, 0)).is_zero()
        );
        assert_eq!(
            crate::StorageFeeMultiplier::<Test>::min(),
            sp_runtime::FixedU128::zero()
        );
    });
}

#[test]
fn runtime_fee_multiplier_clamps_floor_above_max_without_panicking() {
    new_test_ext().execute_with(|| {
        use frame_support::parameter_types;
        use frame_support::traits::Get;
        use sp_runtime::traits::Convert;
        use sp_runtime::{FixedPointNumber, Perquintill};

        parameter_types! {
            pub const TestTarget: Perquintill = Perquintill::from_percent(25);
            pub TestVariability: pallet_transaction_payment::Multiplier =
                pallet_transaction_payment::Multiplier::saturating_from_rational(5, 1_000);
            pub TestMax: pallet_transaction_payment::Multiplier =
                pallet_transaction_payment::Multiplier::saturating_from_integer(1);
        }

        type TestMultiplier =
            crate::RuntimeFeeMultiplier<Test, TestTarget, TestVariability, TestMax>;

        let above_max = pallet_transaction_payment::Multiplier::saturating_from_rational(3, 2); // 1.5
        crate::transaction_fee_parameters::MinimumFeeMultiplier::<Test>::put(above_max);

        // Below-target block weight: must not panic, clamps to max (1.0).
        System::set_block_consumed_resources(frame_support::weights::Weight::zero(), 0);
        assert_eq!(
            TestMultiplier::convert(above_max),
            pallet_transaction_payment::Multiplier::saturating_from_integer(1)
        );

        // Above-target block weight: must not panic, clamps to max (1.0).
        let block_weights: frame_system::limits::BlockWeights =
            <Test as frame_system::Config>::BlockWeights::get();
        let max_normal = block_weights
            .get(frame_support::dispatch::DispatchClass::Normal)
            .max_total
            .unwrap_or(block_weights.max_block);
        System::set_block_consumed_resources(max_normal, 0);
        assert_eq!(
            TestMultiplier::convert(above_max),
            pallet_transaction_payment::Multiplier::saturating_from_integer(1)
        );
    });
}

#[test]
fn runtime_fee_multiplier_recovers_promptly_from_zero_and_tiny_values() {
    new_test_ext().execute_with(|| {
        use frame_support::parameter_types;
        use frame_support::traits::Get;
        use pallet_transaction_payment::MultiplierUpdate;
        use sp_runtime::traits::Convert;
        use sp_runtime::{FixedPointNumber, Perquintill};

        parameter_types! {
            pub const TestTarget: Perquintill = Perquintill::from_percent(25);
            pub TestVariability: pallet_transaction_payment::Multiplier =
                pallet_transaction_payment::Multiplier::saturating_from_rational(5, 1_000);
            pub TestMax: pallet_transaction_payment::Multiplier =
                pallet_transaction_payment::Multiplier::saturating_from_integer(1);
        }

        type TestMultiplier =
            crate::RuntimeFeeMultiplier<Test, TestTarget, TestVariability, TestMax>;

        crate::transaction_fee_parameters::MinimumFeeMultiplier::<Test>::put(
            pallet_transaction_payment::Multiplier::zero(),
        );

        let block_weights: frame_system::limits::BlockWeights =
            <Test as frame_system::Config>::BlockWeights::get();
        let max_normal = block_weights
            .get(frame_support::dispatch::DispatchClass::Normal)
            .max_total
            .unwrap_or(block_weights.max_block);
        System::set_block_consumed_resources(max_normal, 0);

        // Starting from 0 or from_inner(1) (10^-18), a single full block must
        // advance by a substantial step (~0.00075x) rather than stalling at 10^-18.
        let after_one_from_zero =
            TestMultiplier::convert(pallet_transaction_payment::Multiplier::zero());
        let after_one_from_tiny =
            TestMultiplier::convert(pallet_transaction_payment::Multiplier::from_inner(1));
        let expected_min_step =
            pallet_transaction_payment::Multiplier::saturating_from_rational(1, 10_000);
        assert!(
            after_one_from_zero >= expected_min_step,
            "expected prompt step from 0, got {after_one_from_zero:?}"
        );
        assert!(
            after_one_from_tiny > after_one_from_zero,
            "expected from_inner(1) to advance past 0 step, got {after_one_from_tiny:?}"
        );

        // Sustained full blocks recover from from_inner(1) all the way to Self::min() (0.2x)
        // within 300 blocks (and to 1.0x within 800 blocks).
        let mut current = pallet_transaction_payment::Multiplier::from_inner(1);
        for _ in 0..300 {
            current = TestMultiplier::convert(current);
        }
        assert!(
            current >= TestMultiplier::min(),
            "expected recovery to Self::min() within 300 full blocks, got {current:?}"
        );
        for _ in 0..500 {
            current = TestMultiplier::convert(current);
        }
        assert_eq!(current, TestMax::get());
    });
}

fn mark_collateral(netuid: NetUid, hotkey: &U256, coldkey: &U256, locked: AlphaBalance) {
    MinerCollateral::<Test>::insert(
        (netuid, hotkey, coldkey),
        MinerCollateralState {
            locked,
            drain_ratio: U64F64::from_num(1),
            min_locked: AlphaBalance::ZERO,
            earned: AlphaBalance::ZERO,
        },
    );
    ColdkeyMinerCollateral::<Test>::insert(netuid, coldkey, locked);
}

fn drain_coldkey_to_ed(coldkey: &U256) {
    let current = Balances::free_balance(*coldkey);
    remove_balance_from_coldkey_account(coldkey, current.saturating_sub(ExistentialDeposit::get()));
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_fees_tao --exact --show-output
#[test]
fn test_remove_stake_fees_tao() {
    new_test_ext().execute_with(|| {
        use frame_support::traits::Hooks;
        use sp_runtime::traits::SaturatedConversion;

        type BN = frame_system::pallet_prelude::BlockNumberFor<Test>;

        // Advance blocks and run hooks so staking-op rate limit windows reset.
        let jump_blocks = |delta: u64| {
            let current_bn: BN = frame_system::Pallet::<Test>::block_number();

            // Finish current block.
            <SubtensorModule as Hooks<BN>>::on_finalize(current_bn);
            <frame_system::Pallet<Test> as Hooks<BN>>::on_finalize(current_bn);

            let current_u64: u64 = current_bn.saturated_into();
            // Use a delta that won’t land on tempo boundaries (tempo is set to 10 in setup_subnets).
            let next_u64: u64 = current_u64.saturating_add(delta);
            let next_bn: BN = next_u64.saturated_into();

            frame_system::Pallet::<Test>::set_block_number(next_bn);

            // Start next block.
            <frame_system::Pallet<Test> as Hooks<BN>>::on_initialize(next_bn);
            <SubtensorModule as Hooks<BN>>::on_initialize(next_bn);
        };

        let stake_amount = TaoBalance::from(TAO);
        let unstake_amount = AlphaBalance::from(TAO / 50);

        // setup_subnets() -> register_ok_neuron() calls SubtensorModule::register(...)
        // which now requires sufficient balance to stake during registration.
        // setup_subnets() uses coldkey=10000 and first neuron hotkey=20001.
        let register_prefund = stake_amount
            .saturating_mul(10_000.into()) // generous buffer
            .saturating_add(ExistentialDeposit::get());
        add_balance_to_coldkey_account(&U256::from(10000), register_prefund);
        add_balance_to_coldkey_account(&U256::from(20001), register_prefund);

        let sn = setup_subnets(1, 1);

        // Avoid staking-op rate limit between registration and staking.
        jump_blocks(1_000_001);

        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount.into(),
        );
        add_balance_to_coldkey_account(&sn.coldkey, TaoBalance::from(TAO));

        // Avoid staking-op rate limit between add_stake and remove_stake.
        jump_blocks(1_000_001);

        // Simulate stake removal to get how much TAO should we get for unstaked Alpha
        let (expected_unstaked_tao, _swap_fee) =
            mock::swap_alpha_to_tao(sn.subnets[0].netuid, unstake_amount);

        // Remove stake
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: unstake_amount,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());

        // dispatch_transaction() is nested:
        // - Outer Result: validation / payment extension checks
        // - Inner Result: actual runtime call dispatch result
        let inner = ext
            .dispatch_transaction(RuntimeOrigin::signed(sn.coldkey).into(), call, &info, 0, 0)
            .expect("Expected Ok(_) from dispatch_transaction (validation)");
        assert_ok!(inner);

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        let actual_tao_fee =
            balance_before + TaoBalance::from(expected_unstaked_tao) - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after - unstake_amount;

        // Remove stake extrinsic should pay fees in TAO because ck has sufficient TAO balance
        assert!(actual_tao_fee > 0.into());
        assert_eq!(actual_alpha_fee, AlphaBalance::from(0));

        let events = System::events();
        assert!(events.iter().any(|event_record| {
            matches!(
                &event_record.event,
                RuntimeEvent::TransactionPayment(
                    pallet_transaction_payment::Event::TransactionFeePaid { .. }
                )
            )
        }));
        assert!(!events.iter().any(|event_record| {
            matches!(
                &event_record.event,
                RuntimeEvent::SubtensorModule(SubtensorEvent::TransactionFeePaidWithAlpha { .. })
            )
        }));
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_rejects_multi_subnet_alpha_fee_deduction --exact --show-output
#[test]
fn test_rejects_multi_subnet_alpha_fee_deduction() {
    new_test_ext().execute_with(|| {
        let sn = setup_subnets(2, 1);
        let stake_amount = TAO;
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );
        setup_stake(
            sn.subnets[1].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        let alpha_before_0 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let alpha_before_1 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[1].netuid,
        );

        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::unstake_all {
            hotkey: sn.hotkeys[0],
        });
        let alpha_vec =
            SubtensorTxFeeHandler::<Balances, TransactionFeeHandler<Test>>::fees_in_alpha::<Test>(
                &sn.coldkey,
                &call,
            );
        assert_eq!(alpha_vec.len(), 2);

        assert!(
            !<TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::can_withdraw_in_alpha(
                &sn.coldkey,
                &alpha_vec,
                1.into(),
            )
        );
        assert_eq!(
            <TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::withdraw_in_alpha(
                &sn.coldkey,
                &alpha_vec,
                1.into(),
            ),
            Err(TransactionValidityError::Invalid(
                InvalidTransaction::Payment
            ))
        );

        let alpha_after_0 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let alpha_after_1 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[1].netuid,
        );

        assert_eq!(alpha_before_0, alpha_after_0);
        assert_eq!(alpha_before_1, alpha_after_1);
    });
}

/// A leftover raw share from a closed pool epoch must not become a second fee
/// subnet. `can_withdraw_in_alpha` requires exactly one entry; one live + one
/// retired used to refuse alpha payment and strand payers with only ED TAO.
///
/// cargo test --package subtensor-transaction-fee --lib -- tests::test_live_plus_retired_row_still_pays_alpha_fee --exact --show-output
#[test]
fn test_live_plus_retired_row_still_pays_alpha_fee() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let sn = setup_subnets(2, 1);
        let live = sn.subnets[0].netuid;
        let retired = sn.subnets[1].netuid;
        let hotkey = sn.hotkeys[0];
        setup_stake(live, &sn.coldkey, &hotkey, stake_amount);

        pallet_subtensor::migrations::migrate_alpha_v2::retired::Alpha::<Test>::insert(
            (hotkey, sn.coldkey, retired),
            U64F64::from_num(1_000_000u64),
        );
        AlphaSharePoolEpoch::<Test>::insert(hotkey, retired, 1u64);
        assert!(pallet_subtensor::SubtokenEnabled::<Test>::get(retired));
        assert!(SubtensorModule::alpha_share_is_retired(
            &hotkey,
            &sn.coldkey,
            retired
        ));
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &sn.coldkey,
                retired
            ),
            0.into()
        );
        assert_eq!(
            SubtensorModule::alpha_iter_prefix((&hotkey, &sn.coldkey)).count(),
            2,
            "raw prefix still sees the retired leftover"
        );

        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::unstake_all { hotkey });
        let alpha_vec =
            SubtensorTxFeeHandler::<Balances, TransactionFeeHandler<Test>>::fees_in_alpha::<Test>(
                &sn.coldkey,
                &call,
            );
        assert_eq!(alpha_vec, vec![(hotkey, live)]);
        let tao_fee = TaoBalance::from(1_000_000u64);
        let alpha_fee =
            pallet_subtensor_swap::Pallet::<Test>::get_alpha_amount_for_tao(live, tao_fee);
        assert!(!alpha_fee.is_zero());
        assert!(
            <TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::can_withdraw_in_alpha(
                &sn.coldkey,
                &alpha_vec,
                tao_fee,
            )
        );

        drain_coldkey_to_ed(&sn.coldkey);
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &sn.coldkey, live),
            0.into(),
            "live position paid the fee and unstaked"
        );
    });
}
// cargo test --package subtensor-transaction-fee --lib -- tests::test_swap_hotkey_fees_alpha --exact --show-output
#[test]
fn test_swap_hotkey_fees_alpha() {
    new_test_ext().execute_with(|| {
        let sn = setup_subnets(2, 2);
        let stake_amount = TAO;
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );
        setup_stake(
            sn.subnets[1].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // swap_hotkey and swap_hotkey_v2 move alpha stake off the origin hotkey,
        // so their fees must be eligible to be paid in alpha on every subnet that
        // hotkey has stake. Before the fix `fees_in_alpha` returned an empty vec
        // for these calls, forcing a TAO fee (and rejecting alpha-only callers).

        // netuid = None -> every subnet the origin hotkey has stake on (2 here).
        let call_all = RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_hotkey {
            hotkey: sn.hotkeys[0],
            new_hotkey: sn.hotkeys[1],
            netuid: None,
        });
        let alpha_vec_all =
            SubtensorTxFeeHandler::<Balances, TransactionFeeHandler<Test>>::fees_in_alpha::<Test>(
                &sn.coldkey,
                &call_all,
            );
        assert_eq!(alpha_vec_all.len(), 2);

        // netuid = Some(single) -> only that subnet.
        let call_one = RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_hotkey {
            hotkey: sn.hotkeys[0],
            new_hotkey: sn.hotkeys[1],
            netuid: Some(sn.subnets[0].netuid),
        });
        let alpha_vec_one =
            SubtensorTxFeeHandler::<Balances, TransactionFeeHandler<Test>>::fees_in_alpha::<Test>(
                &sn.coldkey,
                &call_one,
            );
        assert_eq!(alpha_vec_one.len(), 1);

        // swap_hotkey_v2 moves the same alpha and must be eligible too.
        let call_v2 = RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_hotkey_v2 {
            hotkey: sn.hotkeys[0],
            new_hotkey: sn.hotkeys[1],
            netuid: None,
            keep_stake: false,
        });
        let alpha_vec_v2 =
            SubtensorTxFeeHandler::<Balances, TransactionFeeHandler<Test>>::fees_in_alpha::<Test>(
                &sn.coldkey,
                &call_v2,
            );
        assert_eq!(alpha_vec_v2.len(), 2);
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_fees_alpha --exact --show-output
#[test]
fn test_remove_stake_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(1, 1);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Simulate stake removal to get how much TAO should we get for unstaked Alpha
        // after the alpha-fee pre-withdrawal has already moved the pool.
        let expected_unstaked_tao = mock::quote_remove_stake_after_alpha_fee(
            &sn.coldkey,
            &sn.hotkeys[0],
            sn.subnets[0].netuid,
            unstake_amount,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        let block_builder = U256::from(MOCK_BLOCK_BUILDER);
        let block_builder_balance_before = Balances::free_balance(block_builder);
        let burn_account: U256 = BurnAccountId::get().into_account_truncating();
        let burn_balance_before = Balances::free_balance(burn_account);
        let balances_issuance_before = Balances::total_issuance();
        let subtensor_issuance_before = SubtensorModule::get_total_issuance();
        assert_eq!(balances_issuance_before, subtensor_issuance_before);

        // Remove stake
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: unstake_amount,
        });

        System::reset_events();

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        let actual_tao_fee =
            balance_before + TaoBalance::from(expected_unstaked_tao) - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after - unstake_amount;

        // Remove stake extrinsic should pay fees in Alpha
        assert_abs_diff_eq!(actual_tao_fee, 0.into(), epsilon = 10.into());
        assert!(actual_alpha_fee > 0.into());

        let events = System::events();
        let (alpha_event, fee_tao) = events
            .iter()
            .enumerate()
            .find_map(|(index, event_record)| match &event_record.event {
                RuntimeEvent::SubtensorModule(SubtensorEvent::TransactionFeePaidWithAlpha {
                    who,
                    netuid,
                    alpha_fee,
                    tao_amount,
                }) if who == &sn.coldkey
                    && *alpha_fee == actual_alpha_fee
                    && *netuid == sn.subnets[0].netuid =>
                {
                    Some((index, *tao_amount))
                }
                _ => None,
            })
            .expect("expected TransactionFeePaidWithAlpha event");
        assert!(!fee_tao.is_zero());
        // The block author receives the TAO from the alpha fee on top of the unstake's
        // AMM swap fee; nothing is burned or recycled.
        assert!(Balances::free_balance(block_builder) >= block_builder_balance_before + fee_tao);
        assert_eq!(Balances::free_balance(burn_account), burn_balance_before);
        assert_eq!(Balances::total_issuance(), balances_issuance_before);
        assert_eq!(
            SubtensorModule::get_total_issuance(),
            subtensor_issuance_before
        );
        assert!(SubtensorModule::issuance_accounting_holds());
        let tao_event = events
            .iter()
            .position(|event_record| {
                matches!(
                    &event_record.event,
                    RuntimeEvent::TransactionPayment(
                        pallet_transaction_payment::Event::TransactionFeePaid { who, .. }
                    ) if who == &sn.coldkey
                )
            })
            .expect("expected TransactionFeePaid event");

        assert!(
            alpha_event < tao_event,
            "expected TransactionFeePaidWithAlpha before TransactionFeePaid"
        );
    });
}

#[test]
fn test_alpha_fee_withdraw_failure_aborts_and_rolls_back() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(1, 1);
        let netuid = sn.subnets[0].netuid;
        let hotkey = sn.hotkeys[0];

        setup_stake(netuid, &sn.coldkey, &hotkey, stake_amount);

        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Force the alpha-fee unstake to fail after AMM bookkeeping by draining
        // the subnet account used by transfer_tao_from_subnet.
        let subnet_account = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let subnet_balance = Balances::free_balance(subnet_account);
        assert_ok!(SubtensorModule::burn_tao(&subnet_account, subnet_balance));

        let block_builder = U256::from(MOCK_BLOCK_BUILDER);
        let burn_account: U256 = BurnAccountId::get().into_account_truncating();
        let block_builder_balance_before = Balances::free_balance(block_builder);
        let burn_balance_before = Balances::free_balance(burn_account);
        let balances_issuance_before = Balances::total_issuance();
        let subtensor_issuance_before = SubtensorModule::get_total_issuance();
        assert_eq!(balances_issuance_before, subtensor_issuance_before);
        let signer_balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &sn.coldkey,
            netuid,
        );
        let subnet_alpha_in_before = SubnetAlphaIn::<Test>::get(netuid);
        let subnet_alpha_out_before = SubnetAlphaOut::<Test>::get(netuid);
        let subnet_tao_before = SubnetTAO::<Test>::get(netuid);
        let total_stake_before = TotalStake::<Test>::get();
        let subnet_volume_before = SubnetVolume::<Test>::get(netuid);

        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey,
            netuid,
            amount_unstaked: unstake_amount,
        });
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());

        let result =
            ext.dispatch_transaction(RuntimeOrigin::signed(sn.coldkey).into(), call, &info, 0, 0);

        assert_eq!(
            result.unwrap_err(),
            TransactionValidityError::Invalid(InvalidTransaction::Payment)
        );
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &sn.coldkey,
                netuid,
            ),
            alpha_before
        );
        assert_eq!(SubnetAlphaIn::<Test>::get(netuid), subnet_alpha_in_before);
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid), subnet_alpha_out_before);
        assert_eq!(SubnetTAO::<Test>::get(netuid), subnet_tao_before);
        assert_eq!(TotalStake::<Test>::get(), total_stake_before);
        assert_eq!(SubnetVolume::<Test>::get(netuid), subnet_volume_before);
        assert_eq!(Balances::free_balance(sn.coldkey), signer_balance_before);
        assert_eq!(
            Balances::free_balance(block_builder),
            block_builder_balance_before
        );
        assert_eq!(Balances::free_balance(burn_account), burn_balance_before);
        assert_eq!(Balances::total_issuance(), balances_issuance_before);
        assert_eq!(
            SubtensorModule::get_total_issuance(),
            subtensor_issuance_before
        );
        assert_eq!(
            Balances::total_issuance(),
            SubtensorModule::get_total_issuance()
        );

        assert!(!System::events().iter().any(|event_record| {
            matches!(
                &event_record.event,
                RuntimeEvent::SubtensorModule(SubtensorEvent::TransactionFeePaidWithAlpha { .. })
            )
        }));
    });
}

// Test that unstaking on root with no free balance results in charging fees from
// staked amount
//
// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_root --exact --show-output
#[test]
fn test_remove_stake_root() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = TAO / 10;
        let netuid = NetUid::from(0);
        let coldkey = U256::from(100000);
        let hotkey = U256::from(100001);

        // Root stake
        add_network(netuid, 10);
        pallet_subtensor::Owner::<Test>::insert(hotkey, coldkey);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(NetUid::from(0), true);
        setup_stake(netuid, &coldkey, &hotkey, stake_amount);

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(coldkey);
        remove_balance_from_coldkey_account(&coldkey, current_balance - ExistentialDeposit::get());

        // Remove stake
        let balance_before = Balances::free_balance(coldkey);
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey,
            netuid,
            amount_unstaked: unstake_amount.into(),
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(coldkey);
        let alpha_after =
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &coldkey, netuid);

        let actual_tao_fee = balance_before + unstake_amount.into() - final_balance;
        let actual_alpha_fee =
            AlphaBalance::from(stake_amount) - alpha_after - unstake_amount.into();

        // Remove stake extrinsic should pay fees in Alpha (withdrawn from staked TAO)
        assert_eq!(actual_tao_fee, 0.into());
        assert!(actual_alpha_fee > 0.into());
    });
}

// Test that unstaking 100% of stake on root is possible with no free balance
//
// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_completely_root --exact --show-output
#[test]
fn test_remove_stake_completely_root() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = TAO;
        let netuid = NetUid::from(0);
        let coldkey = U256::from(100000);
        let hotkey = U256::from(100001);

        // Root stake
        add_network(netuid, 10);
        pallet_subtensor::Owner::<Test>::insert(hotkey, coldkey);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(NetUid::from(0), true);
        setup_stake(netuid, &coldkey, &hotkey, stake_amount);

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(coldkey);
        remove_balance_from_coldkey_account(&coldkey, current_balance - ExistentialDeposit::get());

        // Remove stake
        let balance_before = Balances::free_balance(coldkey);
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey,
            netuid,
            amount_unstaked: unstake_amount.into(),
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(coldkey);
        let alpha_after =
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &coldkey, netuid);

        assert_eq!(alpha_after, 0.into());
        assert!(final_balance > balance_before);
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_completely_fees_alpha --exact --show-output
#[test]
fn test_remove_stake_completely_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let sn = setup_subnets(1, 1);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Simulate stake removal to get how much TAO should we get for unstaked Alpha
        let unstake_amount = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let (expected_unstaked_tao, _swap_fee) =
            mock::swap_alpha_to_tao(sn.subnets[0].netuid, unstake_amount);

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Remove stake
        let balance_before = Balances::free_balance(sn.coldkey);
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: unstake_amount,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        // Effectively, the fee is paid in TAO in this case because user receives less TAO,
        // and all Alpha is gone, and it is not measurable in Alpha
        let actual_fee = balance_before + expected_unstaked_tao.into() - final_balance;
        assert_eq!(alpha_after, 0.into());
        assert!(actual_fee > 0.into());
    });
}

// Validation should fail if both TAO and Alpha balance are lower than tx fees,
// so that transaction is not included in the block
#[test]
fn test_remove_stake_not_enough_balance_for_fees() {
    new_test_ext().execute_with(|| {
        let stake_amount = TaoBalance::from(TAO);
        let sn = setup_subnets(1, 1);

        add_balance_to_coldkey_account(
            &sn.coldkey,
            stake_amount
                .saturating_mul(2.into()) // buffer so staking doesn't attempt to drain the account
                .saturating_add(ExistentialDeposit::get()),
        );
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(sn.coldkey),
            sn.hotkeys[0],
            sn.subnets[0].netuid,
            stake_amount.into(),
        ));

        // Simulate stake removal to get how much TAO should we get for unstaked Alpha
        let current_stake = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // For-set Alpha balance to low
        let new_current_stake = AlphaBalance::from(1_000);
        SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
            current_stake - new_current_stake,
        );

        // Remove stake
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: new_current_stake,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        let result = ext.validate(
            RuntimeOrigin::signed(sn.coldkey).into(),
            &call.clone(),
            &info,
            10,
            (),
            &TxBaseImplication(()),
            TransactionSource::External,
        );

        assert_eq!(
            result.unwrap_err(),
            TransactionValidityError::Invalid(InvalidTransaction::Payment)
        );
    });
}

// No TAO balance, Alpha fees. If Alpha price is high, it is enough to pay fees, but when Alpha price
// is low, the validation fails
//
// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_edge_alpha --exact --show-output
#[test]
fn test_remove_stake_edge_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let sn = setup_subnets(1, 1);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Simulate stake removal to get how much TAO should we get for unstaked Alpha
        let current_stake = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // For-set Alpha balance to low, but enough to pay tx fees at the current Alpha price
        let new_current_stake = AlphaBalance::from(2_000_000);
        SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
            current_stake - new_current_stake,
        );

        // Remove stake
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: new_current_stake,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        let result = ext.validate(
            RuntimeOrigin::signed(sn.coldkey).into(),
            &call.clone(),
            &info,
            10,
            (),
            &TxBaseImplication(()),
            TransactionSource::External,
        );

        // Ok - Validation passed
        assert_ok!(result);

        // Lower Alpha price to 0.0001 so that there is not enough alpha to cover tx fees
        SubnetTAO::<Test>::insert(sn.subnets[0].netuid, TaoBalance::from(1_000_000));
        SubnetAlphaIn::<Test>::insert(sn.subnets[0].netuid, AlphaBalance::from(10_000_000_000_u64));

        let result_low_alpha_price = ext.validate(
            RuntimeOrigin::signed(sn.coldkey).into(),
            &call.clone(),
            &info,
            10,
            (),
            &TxBaseImplication(()),
            TransactionSource::External,
        );
        assert_eq!(
            result_low_alpha_price.unwrap_err(),
            TransactionValidityError::Invalid(InvalidTransaction::Payment)
        );
    });
}

// Validation passes, but transaction fails => TAO fees are paid
//
// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_failing_transaction_tao_fees --exact --show-output
#[test]
fn test_remove_stake_failing_transaction_tao_fees() {
    new_test_ext().execute_with(|| {
        let stake_amount = TaoBalance::from(TAO);
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(1, 1);

        add_balance_to_coldkey_account(
            &sn.coldkey,
            stake_amount
                .saturating_mul(2.into()) // buffer so staking doesn't attempt to drain the account
                .saturating_add(ExistentialDeposit::get()),
        );
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(sn.coldkey),
            sn.hotkeys[0],
            sn.subnets[0].netuid,
            stake_amount.into(),
        ));

        add_balance_to_coldkey_account(&sn.coldkey, TAO.into());

        // Make unstaking fail by reducing liquidity to critical
        SubnetTAO::<Test>::insert(sn.subnets[0].netuid, TaoBalance::from(1));

        // Remove stake
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: unstake_amount,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        let actual_tao_fee = balance_before - final_balance;

        // Remove stake extrinsic should pay fees in TAO because ck has sufficient TAO balance
        assert!(actual_tao_fee > 0.into());
        assert_eq!(alpha_before, alpha_after);
    });
}

// Validation passes, but transaction fails (artificially disable subtoken) =>
// Alpha fees are still paid
//
// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_failing_transaction_alpha_fees --exact --show-output
#[test]
fn test_remove_stake_failing_transaction_alpha_fees() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(1, 1);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Provide adequate TAO reserve so that sim swap works ok in validation
        SubnetTAO::<Test>::insert(sn.subnets[0].netuid, TaoBalance::from(1_000_000_000_u64));

        // Provide Alpha reserve so that price is about 1.0
        SubnetAlphaIn::<Test>::insert(sn.subnets[0].netuid, AlphaBalance::from(1_000_000_000_u64));

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Since spec 469 a subtoken-disabled subnet cannot pay fees in alpha at all, so
        // disabling the subtoken is no longer a way to make the call fail after validation.

        // Remove stake
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        // A limit price the pool cannot meet fails the sell at dispatch (`SlippageTooHigh`)
        // while validation still passes.
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake_limit {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: alpha_before / 2.into(),
            limit_price: TaoBalance::from(u64::MAX / 4),
            allow_partial: false,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        let actual_tao_fee = balance_before - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after;

        // Remove stake extrinsic should pay fees in Alpha
        assert_eq!(actual_tao_fee, 0.into());
        assert!(actual_alpha_fee > 0.into());
        assert!(actual_alpha_fee < unstake_amount);
    });
}

/// Spec 469: an alpha payer is refunded like a TAO payer. A `remove_stake_limit` that fails
/// at `SlippageTooHigh` reports base + its real `StakingHotkeys` walk, far below the declared
/// 256-key envelope; the alpha sold for the envelope stays sold, and the TAO the call did
/// not use comes back to the payer's free balance.
// cargo test --package subtensor-transaction-fee --lib -- tests::test_failed_alpha_fee_is_refunded_to_actual_weight --exact --show-output
#[test]
fn test_failed_alpha_fee_is_refunded_to_actual_weight() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let sn = setup_subnets(1, 1);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );
        SubnetTAO::<Test>::insert(sn.subnets[0].netuid, TaoBalance::from(1_000_000_000_u64));
        SubnetAlphaIn::<Test>::insert(sn.subnets[0].netuid, AlphaBalance::from(1_000_000_000_u64));
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let tao_before = Balances::free_balance(sn.coldkey);
        let block_builder = U256::from(MOCK_BLOCK_BUILDER);
        let block_builder_balance_before = Balances::free_balance(block_builder);
        let issuance_before = pallet_subtensor::TotalIssuance::<Test>::get();
        let balances_issuance_before = Balances::total_issuance();
        // A limit price the pool cannot meet fails the sell at dispatch (`SlippageTooHigh`)
        // while validation still passes.
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake_limit {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: alpha_before / 2.into(),
            limit_price: TaoBalance::from(u64::MAX / 4),
            allow_partial: false,
        });
        // The mock prices every read and benchmark at zero, so stand in for the runtime's
        // declaration (base + 256-key scan bound, ~92 G ref_time) explicitly. The call's
        // reported actual weight is base + its real one-key walk, zero in this mock.
        let info = frame_support::dispatch::DispatchInfo {
            call_weight: frame_support::weights::Weight::from_parts(92_000_000_000, 0),
            ..call.get_dispatch_info()
        };
        let len = 0;
        let declared_fee = TransactionPayment::compute_fee(len, &info, 0.into());
        let actual_weight = <Test as pallet_subtensor::Config>::WeightInfo::remove_stake_limit()
            .saturating_add(SubtensorModule::staking_hotkeys_walk_actual(&sn.coldkey));
        let actual_fee = TransactionPayment::compute_actual_fee(
            len,
            &info,
            &frame_support::dispatch::PostDispatchInfo {
                actual_weight: Some(actual_weight),
                pays_fee: frame_support::dispatch::Pays::Yes,
            },
            0.into(),
        );
        assert!(
            actual_fee * 4.into() < declared_fee,
            "the refund is the point"
        );
        let declared_alpha = pallet_subtensor_swap::Pallet::<Test>::get_alpha_amount_for_tao(
            sn.subnets[0].netuid,
            declared_fee.into(),
        );

        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            len as usize,
            0,
        ));

        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let charged_alpha = alpha_before - alpha_after;
        assert!(
            charged_alpha > 0.into(),
            "the declared fee was sold in alpha"
        );
        assert_abs_diff_eq!(charged_alpha, declared_alpha, epsilon = 2.into());
        // The unused part comes back as TAO: what the alpha sale realised minus the
        // actual fee. The sale's own slippage stays with the payer, so the refund sits
        // just under declared minus actual.
        let refund = Balances::free_balance(sn.coldkey) - tao_before;
        let full_refund = declared_fee - actual_fee;
        assert!(refund > 0.into());
        assert!(refund <= full_refund);
        assert!(
            refund > full_refund * 9.into() / 10.into(),
            "{refund:?} vs {full_refund:?}"
        );
        // The block author receives the actual fee; issuance does not move.
        assert_eq!(
            Balances::free_balance(block_builder),
            block_builder_balance_before + actual_fee
        );
        assert_eq!(Balances::total_issuance(), balances_issuance_before);
        assert_eq!(
            pallet_subtensor::TotalIssuance::<Test>::get(),
            issuance_before
        );
        assert!(SubtensorModule::issuance_accounting_holds());
        // The event reports the net TAO charge.
        let (event_alpha, event_tao) = System::events()
            .into_iter()
            .find_map(|record| match record.event {
                RuntimeEvent::SubtensorModule(
                    pallet_subtensor::Event::TransactionFeePaidWithAlpha {
                        alpha_fee,
                        tao_amount,
                        ..
                    },
                ) => Some((alpha_fee, tao_amount)),
                _ => None,
            })
            .expect("alpha fee event");
        assert_eq!(event_alpha, charged_alpha);
        assert_eq!(event_tao, actual_fee);
    });
}

/// Spec 469: with the unused fee refunded in TAO, the alpha fee sale must obey the same
/// exit rules as `remove_stake`: no sale from a subtoken-disabled subnet, no sale of root
/// stake still inside `RootStakeUnlockInterval`. Otherwise the fee path would be a
/// fee-free, hold-exempt exit.
// cargo test --package subtensor-transaction-fee --lib -- tests::test_alpha_fee_sale_obeys_root_hold_and_subtoken --exact --show-output
#[test]
fn test_alpha_fee_sale_obeys_root_hold_and_subtoken() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let root = NetUid::ROOT;
        let coldkey = U256::from(100000);
        let hotkey = U256::from(100001);
        add_network(root, 10);
        pallet_subtensor::Owner::<Test>::insert(hotkey, coldkey);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(root, true);
        setup_stake(root, &coldkey, &hotkey, stake_amount);
        let alpha_vec = vec![(hotkey, root)];
        let tao_fee = TaoBalance::from(1_000_000u64);
        let can_pay = || {
            <TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::can_withdraw_in_alpha(
                &coldkey, &alpha_vec, tao_fee,
            )
        };
        assert!(can_pay(), "free root stake pays fees");

        // Fresh root stake under a non-zero hold: refused at validation and at withdraw.
        pallet_subtensor::RootStakeUnlockInterval::<Test>::put(1_000);
        SubtensorModule::touch_root_stake_age(&coldkey, &hotkey);
        assert!(!can_pay(), "held root stake does not pay fees");
        assert_err!(
            <TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::withdraw_in_alpha(
                &coldkey, &alpha_vec, tao_fee,
            ),
            TransactionValidityError::Invalid(InvalidTransaction::Payment)
        );
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &coldkey, root),
            stake_amount.into(),
            "nothing sold"
        );
        // Once the hold has aged out the position pays again.
        pallet_subtensor::RootStakeUnlockInterval::<Test>::put(0);
        assert!(can_pay());

        // A subtoken-disabled subnet cannot pay either.
        pallet_subtensor::SubtokenEnabled::<Test>::insert(root, false);
        assert!(!can_pay(), "disabled subtoken does not pay fees");
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_remove_stake_limit_fees_alpha --exact --show-output
#[test]
fn test_remove_stake_limit_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(1, 1);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Remove stake limit
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake_limit {
            hotkey: sn.hotkeys[0],
            netuid: sn.subnets[0].netuid,
            amount_unstaked: unstake_amount,
            limit_price: 1_000.into(),
            allow_partial: false,
        });

        System::reset_events();

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        let expected_unstaked_tao = System::events()
            .iter()
            .rev()
            .find_map(|event_record| match &event_record.event {
                RuntimeEvent::SubtensorModule(SubtensorEvent::StakeRemoved(
                    coldkey,
                    hotkey,
                    tao_amount,
                    alpha_amount,
                    netuid,
                    fee_paid,
                )) if coldkey == &sn.coldkey
                    && hotkey == &sn.hotkeys[0]
                    && *netuid == sn.subnets[0].netuid
                    && (*alpha_amount + AlphaBalance::from(*fee_paid) == unstake_amount) =>
                {
                    Some(*tao_amount)
                }
                _ => None,
            })
            .expect("expected StakeRemoved event for remove_stake_limit");

        let actual_tao_fee = balance_before + expected_unstaked_tao - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after - unstake_amount;

        // Remove stake extrinsic should pay fees in Alpha
        assert_abs_diff_eq!(actual_tao_fee, 0.into(), epsilon = 100.into());
        assert!(actual_alpha_fee > 0.into());
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_unstake_all_fees_alpha --exact --show-output
#[test]
fn test_unstake_all_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let sn = setup_subnets(10, 1);
        let coldkey = U256::from(100000);
        for i in 0..10 {
            setup_stake(sn.subnets[i].netuid, &coldkey, &sn.hotkeys[0], stake_amount);
        }

        // Root stake
        add_network(NetUid::from(0), 10);
        pallet_subtensor::SubtokenEnabled::<Test>::insert(NetUid::from(0), true);
        setup_stake(0.into(), &coldkey, &sn.hotkeys[0], stake_amount);

        // Simulate stake removal to get how much TAO should we get for unstaked Alpha
        let mut expected_unstaked_tao = 0;
        for i in 0..10 {
            let unstake_amount = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &sn.hotkeys[0],
                &coldkey,
                sn.subnets[i].netuid,
            );

            let (tao, _swap_fee) = mock::swap_alpha_to_tao(sn.subnets[i].netuid, unstake_amount);
            expected_unstaked_tao += tao;
        }

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(coldkey);
        remove_balance_from_coldkey_account(&coldkey, current_balance - ExistentialDeposit::get());

        // Unstake all
        let balance_before = Balances::free_balance(sn.coldkey);
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::unstake_all {
            hotkey: sn.hotkeys[0],
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        // Get invalid payment because we cannot pay fees in multiple alphas
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_err!(
            ext.clone().dispatch_transaction(
                RuntimeOrigin::signed(coldkey).into(),
                call.clone(),
                &info,
                0,
                0,
            ),
            TransactionValidityError::Invalid(InvalidTransaction::Payment),
        );

        // Give the coldkey TAO balance - now should unstake ok
        add_balance_to_coldkey_account(&coldkey, 1_000_000_000_u64.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);

        // Effectively, the fee is paid in TAO in this case because user receives less TAO,
        // and all Alpha is gone, and it is not measurable in Alpha
        let actual_fee = balance_before + expected_unstaked_tao.into() - final_balance;
        assert!(actual_fee > 0.into());

        // Check that all subnets got unstaked
        for i in 0..10 {
            let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &sn.hotkeys[0],
                &sn.coldkey,
                sn.subnets[i].netuid,
            );
            assert_eq!(alpha_after, 0.into());
        }
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_unstake_all_alpha_fees_alpha --exact --show-output
#[test]
fn test_unstake_all_alpha_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let sn = setup_subnets(10, 1);
        let coldkey = U256::from(100000);
        for i in 0..10 {
            setup_stake(sn.subnets[i].netuid, &coldkey, &sn.hotkeys[0], stake_amount);
        }

        // Simulate stake removal to get how much TAO should we get for unstaked Alpha
        let mut expected_unstaked_tao = 0;
        for i in 0..10 {
            let unstake_amount = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &sn.hotkeys[0],
                &coldkey,
                sn.subnets[i].netuid,
            );

            let (tao, _swap_fee) = mock::swap_alpha_to_tao(sn.subnets[i].netuid, unstake_amount);
            expected_unstaked_tao += tao;
        }

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(coldkey);
        remove_balance_from_coldkey_account(&coldkey, current_balance - ExistentialDeposit::get());

        // Unstake all
        let balance_before = Balances::free_balance(sn.coldkey);
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::unstake_all_alpha {
            hotkey: sn.hotkeys[0],
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        // Get invalid payment because we cannot pay fees in multiple alphas
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_err!(
            ext.clone().dispatch_transaction(
                RuntimeOrigin::signed(coldkey).into(),
                call.clone(),
                &info,
                0,
                0,
            ),
            TransactionValidityError::Invalid(InvalidTransaction::Payment),
        );

        // Give the coldkey TAO balance - now should unstake ok
        add_balance_to_coldkey_account(&coldkey, 1_000_000_000_u64.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);

        // Effectively, the fee is paid in TAO in this case because user receives less TAO,
        // and all Alpha is gone, and it is not measurable in Alpha
        let actual_fee = balance_before + expected_unstaked_tao.into() - final_balance;
        assert!(actual_fee > 0.into());

        // Check that all subnets got unstaked
        for i in 0..10 {
            let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &sn.hotkeys[0],
                &sn.coldkey,
                sn.subnets[i].netuid,
            );
            assert_eq!(alpha_after, 0.into());
        }
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_move_stake_fees_alpha --exact --show-output
#[test]
fn test_move_stake_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(2, 2);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Move stake
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::move_stake {
            origin_hotkey: sn.hotkeys[0],
            destination_hotkey: sn.hotkeys[1],
            origin_netuid: sn.subnets[0].netuid,
            destination_netuid: sn.subnets[1].netuid,
            alpha_amount: unstake_amount,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after_0 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        // Ensure stake was moved
        let alpha_after_1 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[1],
            &sn.coldkey,
            sn.subnets[1].netuid,
        );
        assert!(alpha_after_1 > 0.into());

        let actual_tao_fee = balance_before - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after_0 - unstake_amount;

        // Extrinsic should pay fees in Alpha
        assert_eq!(actual_tao_fee, 0.into());
        assert!(actual_alpha_fee > 0.into());
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_move_stake_limit_fees_alpha --exact --show-output
#[test]
fn test_move_stake_limit_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let move_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(2, 2);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::move_stake_limit {
            origin_hotkey: sn.hotkeys[0],
            destination_hotkey: sn.hotkeys[1],
            origin_netuid: sn.subnets[0].netuid,
            destination_netuid: sn.subnets[1].netuid,
            alpha_amount: move_amount,
            limit_price: TaoBalance::from(1_000_u64),
            allow_partial: false,
        });

        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let destination_alpha = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[1],
            &sn.coldkey,
            sn.subnets[1].netuid,
        );
        assert!(destination_alpha > AlphaBalance::ZERO);
        assert_eq!(balance_before, Balances::free_balance(sn.coldkey));
        assert!(alpha_before - alpha_after - move_amount > AlphaBalance::ZERO);
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_transfer_stake_fees_alpha --exact --show-output
#[test]
fn test_transfer_stake_fees_alpha() {
    new_test_ext().execute_with(|| {
        let destination_coldkey = U256::from(100000);
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(2, 2);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Transfer stake
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::transfer_stake {
            destination_coldkey,
            hotkey: sn.hotkeys[0],
            origin_netuid: sn.subnets[0].netuid,
            destination_netuid: sn.subnets[1].netuid,
            alpha_amount: unstake_amount,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after_0 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        // Ensure stake was transferred
        let alpha_after_1 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &destination_coldkey,
            sn.subnets[1].netuid,
        );
        assert!(alpha_after_1 > 0.into());

        let actual_tao_fee = balance_before - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after_0 - unstake_amount;

        // Extrinsic should pay fees in Alpha
        assert_eq!(actual_tao_fee, 0.into());
        assert!(actual_alpha_fee > 0.into());
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_transfer_stake_full_amount_fails_when_alpha_fee_reduces_available_stake --exact --show-output
#[test]
fn test_transfer_stake_full_amount_fails_when_alpha_fee_reduces_available_stake() {
    new_test_ext().execute_with(|| {
        let destination_coldkey = U256::from(100000);
        let stake_amount = TAO;
        let sn = setup_subnets(2, 2);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(&sn.coldkey, current_balance);
        assert_eq!(Balances::free_balance(sn.coldkey), TaoBalance::ZERO);

        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::transfer_stake {
            destination_coldkey,
            hotkey: sn.hotkeys[0],
            origin_netuid: sn.subnets[0].netuid,
            destination_netuid: sn.subnets[1].netuid,
            alpha_amount: alpha_before,
        });
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());

        let inner = ext
            .dispatch_transaction(RuntimeOrigin::signed(sn.coldkey).into(), call, &info, 0, 0)
            .expect("alpha fee payment should validate");
        assert_eq!(
            inner.unwrap_err().error,
            Error::<Test>::NotEnoughStakeToWithdraw.into()
        );

        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let actual_alpha_fee = alpha_before - alpha_after;
        assert!(actual_alpha_fee > AlphaBalance::ZERO);
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &sn.hotkeys[0],
                &destination_coldkey,
                sn.subnets[1].netuid,
            ),
            AlphaBalance::ZERO
        );
    });

    new_test_ext().execute_with(|| {
        let destination_coldkey = U256::from(100000);
        let stake_amount = TAO;
        let sn = setup_subnets(2, 2);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(&sn.coldkey, current_balance);
        assert_eq!(Balances::free_balance(sn.coldkey), TaoBalance::ZERO);

        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let full_amount_call =
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::transfer_stake {
                destination_coldkey,
                hotkey: sn.hotkeys[0],
                origin_netuid: sn.subnets[0].netuid,
                destination_netuid: sn.subnets[1].netuid,
                alpha_amount: alpha_before,
            });
        let info = full_amount_call.get_dispatch_info();
        let tao_fee = pallet_transaction_payment::Pallet::<Test>::compute_fee(0, &info, 0.into());
        let alpha_fee = pallet_subtensor_swap::Pallet::<Test>::get_alpha_amount_for_tao(
            sn.subnets[0].netuid,
            tao_fee,
        );
        assert!(alpha_fee > AlphaBalance::ZERO);

        let transfer_amount = alpha_before - alpha_fee;
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::transfer_stake {
            destination_coldkey,
            hotkey: sn.hotkeys[0],
            origin_netuid: sn.subnets[0].netuid,
            destination_netuid: sn.subnets[1].netuid,
            alpha_amount: transfer_amount,
        });
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());

        let inner = ext
            .dispatch_transaction(RuntimeOrigin::signed(sn.coldkey).into(), call, &info, 0, 0)
            .expect("alpha fee payment should validate");
        assert_ok!(inner);

        assert_eq!(Balances::free_balance(sn.coldkey), TaoBalance::ZERO);
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &sn.hotkeys[0],
                &sn.coldkey,
                sn.subnets[0].netuid,
            ),
            AlphaBalance::ZERO
        );
        assert!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &sn.hotkeys[0],
                &destination_coldkey,
                sn.subnets[1].netuid,
            ) > AlphaBalance::ZERO
        );
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_swap_stake_fees_alpha --exact --show-output
#[test]
fn test_swap_stake_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(2, 2);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Swap stake
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_stake {
            hotkey: sn.hotkeys[0],
            origin_netuid: sn.subnets[0].netuid,
            destination_netuid: sn.subnets[1].netuid,
            alpha_amount: unstake_amount,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after_0 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        // Ensure stake was transferred
        let alpha_after_1 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[1].netuid,
        );
        assert!(alpha_after_1 > 0.into());

        let actual_tao_fee = balance_before - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after_0 - unstake_amount;

        // Extrinsic should pay fees in Alpha
        assert_eq!(actual_tao_fee, 0.into());
        assert!(actual_alpha_fee > 0.into());
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_swap_stake_limit_fees_alpha --exact --show-output
#[test]
fn test_swap_stake_limit_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(2, 2);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Swap stake limit
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::swap_stake_limit {
            hotkey: sn.hotkeys[0],
            origin_netuid: sn.subnets[0].netuid,
            destination_netuid: sn.subnets[1].netuid,
            alpha_amount: unstake_amount,
            limit_price: 1_000.into(),
            allow_partial: false,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after_0 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        // Ensure stake was transferred
        let alpha_after_1 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[1].netuid,
        );
        assert!(alpha_after_1 > 0.into());

        let actual_tao_fee = balance_before - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after_0 - unstake_amount;

        // Extrinsic should pay fees in Alpha
        assert_eq!(actual_tao_fee, 0.into());
        assert!(actual_alpha_fee > 0.into());
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_burn_alpha_fees_alpha --exact --show-output
#[test]
fn test_burn_alpha_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let alpha_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(1, 1);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Burn alpha
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::burn_alpha {
            hotkey: sn.hotkeys[0],
            amount: alpha_amount,
            netuid: sn.subnets[0].netuid,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after_0 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        let actual_tao_fee = balance_before - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after_0 - alpha_amount;

        // Extrinsic should pay fees in Alpha
        assert_eq!(actual_tao_fee, 0.into());
        assert!(actual_alpha_fee > 0.into());
    });
}

// cargo test --package subtensor-transaction-fee --lib -- tests::test_recycle_alpha_fees_alpha --exact --show-output
#[test]
fn test_recycle_alpha_fees_alpha() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let alpha_amount = AlphaBalance::from(TAO / 50);
        let sn = setup_subnets(1, 1);
        setup_stake(
            sn.subnets[0].netuid,
            &sn.coldkey,
            &sn.hotkeys[0],
            stake_amount,
        );

        // Forse-set signer balance to ED
        let current_balance = Balances::free_balance(sn.coldkey);
        remove_balance_from_coldkey_account(
            &sn.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        // Recycle alpha
        let balance_before = Balances::free_balance(sn.coldkey);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::recycle_alpha {
            hotkey: sn.hotkeys[0],
            amount: alpha_amount,
            netuid: sn.subnets[0].netuid,
        });

        // Dispatch the extrinsic with ChargeTransactionPayment extension
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(sn.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let final_balance = Balances::free_balance(sn.coldkey);
        let alpha_after_0 = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &sn.hotkeys[0],
            &sn.coldkey,
            sn.subnets[0].netuid,
        );

        let actual_tao_fee = balance_before - final_balance;
        let actual_alpha_fee = alpha_before - alpha_after_0 - alpha_amount;

        // Extrinsic should pay fees in Alpha
        assert_eq!(actual_tao_fee, 0.into());
        assert!(actual_alpha_fee > 0.into());
    });
}

// Fully collateral-bonded stake must not pay alpha fees. Regression for the
// phantom-bond bug where fee unstake stripped stake while MinerCollateral.locked
// stayed unchanged.
//
// cargo test --package subtensor-transaction-fee --lib -- tests::test_alpha_fee_rejects_fully_collateralized_stake --exact --show-output
#[test]
fn test_alpha_fee_rejects_fully_collateralized_stake() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let sn = setup_subnets(1, 1);
        let netuid = sn.subnets[0].netuid;
        let hotkey = sn.hotkeys[0];

        setup_stake(netuid, &sn.coldkey, &hotkey, stake_amount);
        let alpha = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &sn.coldkey,
            netuid,
        );
        assert!(!alpha.is_zero());
        mark_collateral(netuid, &hotkey, &sn.coldkey, alpha);
        drain_coldkey_to_ed(&sn.coldkey);

        let alpha_vec = vec![(hotkey, netuid)];
        assert_eq!(
            SubtensorModule::available_to_unstake_from_hotkey(&sn.coldkey, &hotkey, netuid),
            AlphaBalance::ZERO
        );
        assert!(
            !<TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::can_withdraw_in_alpha(
                &sn.coldkey,
                &alpha_vec,
                1.into(),
            )
        );

        let subnet_tao_before = SubnetTAO::<Test>::get(netuid);
        let subnet_alpha_in_before = SubnetAlphaIn::<Test>::get(netuid);
        let subnet_alpha_out_before = SubnetAlphaOut::<Test>::get(netuid);
        let collateral_before =
            MinerCollateral::<Test>::get((netuid, hotkey, sn.coldkey)).expect("collateral entry");
        let aggregate_before = ColdkeyMinerCollateral::<Test>::get(netuid, sn.coldkey);

        assert_eq!(
            <TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::withdraw_in_alpha(
                &sn.coldkey,
                &alpha_vec,
                1.into(),
            ),
            Err(TransactionValidityError::Invalid(
                InvalidTransaction::Payment
            ))
        );

        // Also reject through the full charge-extension path.
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey,
            netuid,
            amount_unstaked: AlphaBalance::from(1u64),
        });
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        let result =
            ext.dispatch_transaction(RuntimeOrigin::signed(sn.coldkey).into(), call, &info, 0, 0);
        assert_eq!(
            result.unwrap_err(),
            TransactionValidityError::Invalid(InvalidTransaction::Payment)
        );

        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &sn.coldkey,
                netuid,
            ),
            alpha
        );
        assert_eq!(SubnetTAO::<Test>::get(netuid), subnet_tao_before);
        assert_eq!(SubnetAlphaIn::<Test>::get(netuid), subnet_alpha_in_before);
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid), subnet_alpha_out_before);
        let collateral_after =
            MinerCollateral::<Test>::get((netuid, hotkey, sn.coldkey)).expect("collateral entry");
        assert_eq!(collateral_after.locked, collateral_before.locked);
        assert_eq!(
            ColdkeyMinerCollateral::<Test>::get(netuid, sn.coldkey),
            aggregate_before
        );
    });
}

// Only the free (non-collateral) slice of a position may fund alpha fees.
//
// cargo test --package subtensor-transaction-fee --lib -- tests::test_alpha_fee_only_from_free_stake_above_collateral --exact --show-output
#[test]
fn test_alpha_fee_only_from_free_stake_above_collateral() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO * 10;
        let sn = setup_subnets(1, 1);
        let netuid = sn.subnets[0].netuid;
        let hotkey = sn.hotkeys[0];

        setup_stake(netuid, &sn.coldkey, &hotkey, stake_amount);
        let alpha = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &sn.coldkey,
            netuid,
        );
        let locked = alpha / 2.into();
        let free = alpha.saturating_sub(locked);
        assert!(!free.is_zero());
        mark_collateral(netuid, &hotkey, &sn.coldkey, locked);
        drain_coldkey_to_ed(&sn.coldkey);

        assert_eq!(
            SubtensorModule::available_to_unstake_from_hotkey(&sn.coldkey, &hotkey, netuid),
            free
        );

        let alpha_vec = vec![(hotkey, netuid)];

        // A fee larger than the free slice must be rejected up front.
        let large_tao_fee = TaoBalance::from(TAO.saturating_mul(20));
        let alpha_for_large =
            pallet_subtensor_swap::Pallet::<Test>::get_alpha_amount_for_tao(netuid, large_tao_fee);
        assert!(
            alpha_for_large > free,
            "test needs a TAO fee quote larger than free stake (got {alpha_for_large:?} vs free {free:?})"
        );
        assert!(
            !<TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::can_withdraw_in_alpha(
                &sn.coldkey,
                &alpha_vec,
                large_tao_fee,
            )
        );

        // A small fee that fits in the free slice succeeds and never touches
        // the locked collateral accounting.
        let small_tao_fee = TaoBalance::from(1_000_000u64); // 0.001 TAO
        let alpha_for_small =
            pallet_subtensor_swap::Pallet::<Test>::get_alpha_amount_for_tao(netuid, small_tao_fee);
        assert!(!alpha_for_small.is_zero());
        assert!(alpha_for_small <= free);
        assert!(
            <TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::can_withdraw_in_alpha(
                &sn.coldkey,
                &alpha_vec,
                small_tao_fee,
            )
        );

        let block_builder = U256::from(MOCK_BLOCK_BUILDER);
        let burn_account: U256 = BurnAccountId::get().into_account_truncating();
        let block_builder_balance_before = Balances::free_balance(block_builder);
        let burn_balance_before = Balances::free_balance(burn_account);
        let balances_issuance_before = Balances::total_issuance();
        let subtensor_issuance_before = SubtensorModule::get_total_issuance();
        assert_eq!(balances_issuance_before, subtensor_issuance_before);
        let collateral_before = MinerCollateral::<Test>::get((netuid, hotkey, sn.coldkey))
            .expect("collateral entry")
            .locked;
        let (taken, tao_out, fee_netuid) =
            <TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::withdraw_in_alpha(
                &sn.coldkey,
                &alpha_vec,
                small_tao_fee,
            )
            .expect("free-slice fee should withdraw");
        assert_eq!(fee_netuid, netuid);
        assert_eq!(taken, alpha_for_small);
        assert!(!tao_out.is_zero());
        // The sale leaves the TAO on the subnet account until the fee is settled.
        assert_eq!(Balances::free_balance(block_builder), block_builder_balance_before);
        <TransactionFeeHandler<Test> as AlphaFeeHandler<Test>>::deposit_alpha_fee(netuid, tao_out);
        assert_eq!(
            Balances::free_balance(block_builder),
            block_builder_balance_before + tao_out
        );
        assert_eq!(Balances::free_balance(burn_account), burn_balance_before);
        assert_eq!(Balances::total_issuance(), balances_issuance_before);
        assert_eq!(
            SubtensorModule::get_total_issuance(),
            subtensor_issuance_before
        );
        assert!(SubtensorModule::issuance_accounting_holds());

        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &sn.coldkey,
            netuid,
        );
        assert_eq!(alpha_after, alpha.saturating_sub(taken));
        assert!(alpha_after >= locked);
        assert_eq!(
            MinerCollateral::<Test>::get((netuid, hotkey, sn.coldkey))
                .expect("collateral entry")
                .locked,
            collateral_before
        );
        assert_eq!(
            ColdkeyMinerCollateral::<Test>::get(netuid, sn.coldkey),
            locked
        );
    });
}
