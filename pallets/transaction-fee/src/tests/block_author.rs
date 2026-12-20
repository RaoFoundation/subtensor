use super::mock::*;

use frame_support::{assert_ok, dispatch::GetDispatchInfo, pallet_prelude::Zero};
use sp_runtime::traits::{AccountIdConversion, DispatchTransaction};
use subtensor_runtime_common::{AlphaBalance, NetUid};

/// Dispatches a TAO-paid `remark` from `payer` with `tip` and returns the TAO charged.
fn dispatch_tao_paid_remark(payer: U256, tip: u64) -> TaoBalance {
    let payer_balance_before = Balances::free_balance(payer);
    let call = RuntimeCall::System(frame_system::Call::remark {
        remark: vec![0; 32],
    });
    let info = call.get_dispatch_info();
    let ext =
        pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(TaoBalance::from(tip));
    assert_ok!(ext.dispatch_transaction(RuntimeOrigin::signed(payer).into(), call, &info, 0, 0,));
    payer_balance_before.saturating_sub(Balances::free_balance(payer))
}

/// Returns the net TAO reported by the `TransactionFeePaidWithAlpha` event of `who`.
fn alpha_fee_event_tao(who: &U256, netuid: NetUid, alpha_fee: AlphaBalance) -> TaoBalance {
    System::events()
        .iter()
        .find_map(|event_record| match &event_record.event {
            RuntimeEvent::SubtensorModule(SubtensorEvent::TransactionFeePaidWithAlpha {
                who: event_who,
                netuid: event_netuid,
                alpha_fee: event_alpha_fee,
                tao_amount,
            }) if event_who == who && *event_netuid == netuid && *event_alpha_fee == alpha_fee => {
                Some(*tao_amount)
            }
            _ => None,
        })
        .expect("expected TransactionFeePaidWithAlpha event")
}

#[test]
fn tao_transaction_fees_and_tips_go_to_block_author() {
    new_test_ext().execute_with(|| {
        let tip = 1_000u64;
        let payer = U256::from(42u64);
        let block_builder = U256::from(MOCK_BLOCK_BUILDER);
        add_balance_to_coldkey_account(&payer, TaoBalance::from(TAO));

        let block_builder_balance_before = Balances::free_balance(block_builder);
        let balances_issuance_before = Balances::total_issuance();
        let subtensor_issuance_before = SubtensorModule::get_total_issuance();
        let burned_before = pallet_subtensor::TotalTaoBurned::<Test>::get();
        let recycled_before = pallet_subtensor::TotalTaoRecycled::<Test>::get();
        assert_eq!(balances_issuance_before, subtensor_issuance_before);

        let charged = dispatch_tao_paid_remark(payer, tip);

        assert!(charged > TaoBalance::from(tip));
        assert_eq!(
            Balances::free_balance(block_builder),
            block_builder_balance_before.saturating_add(charged)
        );
        assert_eq!(Balances::total_issuance(), balances_issuance_before);
        assert_eq!(
            SubtensorModule::get_total_issuance(),
            subtensor_issuance_before
        );
        assert_eq!(
            pallet_subtensor::TotalTaoBurned::<Test>::get(),
            burned_before
        );
        assert_eq!(
            pallet_subtensor::TotalTaoRecycled::<Test>::get(),
            recycled_before
        );
        assert!(SubtensorModule::issuance_accounting_holds());
    });
}

#[test]
fn tao_transaction_fees_without_author_follow_tao_removal_mode() {
    new_test_ext().execute_with(|| {
        // Default mode is Burn: Balances TI falls; Subtensor TI stays; TotalTaoBurned rises.
        set_mock_block_author(None);
        let payer = U256::from(42u64);
        add_balance_to_coldkey_account(&payer, TaoBalance::from(TAO));

        let balances_issuance_before = Balances::total_issuance();
        let subtensor_issuance_before = SubtensorModule::get_total_issuance();
        let burned_before = pallet_subtensor::TotalTaoBurned::<Test>::get();
        assert_eq!(balances_issuance_before, subtensor_issuance_before);

        let charged = dispatch_tao_paid_remark(payer, 1_000);

        assert!(!charged.is_zero());
        assert_eq!(
            balances_issuance_before.saturating_sub(Balances::total_issuance()),
            charged
        );
        assert_eq!(
            SubtensorModule::get_total_issuance(),
            subtensor_issuance_before
        );
        assert_eq!(
            pallet_subtensor::TotalTaoBurned::<Test>::get(),
            burned_before.saturating_add(charged)
        );
        assert!(SubtensorModule::issuance_accounting_holds());
    });
}

#[test]
fn tao_fees_without_author_lower_both_tis_in_recycle_mode() {
    new_test_ext().execute_with(|| {
        assert_ok!(SubtensorModule::set_tao_removal_mode(
            pallet_subtensor::TaoRemovalMode::Recycle
        ));
        set_mock_block_author(None);
        let payer = U256::from(42u64);
        add_balance_to_coldkey_account(&payer, TaoBalance::from(TAO));
        let balances_issuance_before = Balances::total_issuance();
        let subtensor_issuance_before = SubtensorModule::get_total_issuance();

        let charged = dispatch_tao_paid_remark(payer, 1_000);

        assert_eq!(
            balances_issuance_before.saturating_sub(Balances::total_issuance()),
            charged
        );
        assert_eq!(
            subtensor_issuance_before.saturating_sub(SubtensorModule::get_total_issuance()),
            charged
        );
        assert_eq!(pallet_subtensor::TotalTaoRecycled::<Test>::get(), charged);
    });
}

#[test]
fn alpha_transaction_fee_tao_goes_to_block_author() {
    new_test_ext().execute_with(|| {
        let alpha_amount = AlphaBalance::from(TAO / 50);
        let setup = setup_subnets(1, 1);
        let netuid = setup.subnets[0].netuid;
        let hotkey = setup.hotkeys[0];
        setup_stake(netuid, &setup.coldkey, &hotkey, TAO);

        // Leave the signer at ED so the fee is taken in alpha.
        let current_balance = Balances::free_balance(setup.coldkey);
        remove_balance_from_coldkey_account(
            &setup.coldkey,
            current_balance - ExistentialDeposit::get(),
        );

        let block_builder = U256::from(MOCK_BLOCK_BUILDER);
        let block_builder_balance_before = Balances::free_balance(block_builder);
        let balances_issuance_before = Balances::total_issuance();
        let subtensor_issuance_before = SubtensorModule::get_total_issuance();
        let burned_before = pallet_subtensor::TotalTaoBurned::<Test>::get();
        let recycled_before = pallet_subtensor::TotalTaoRecycled::<Test>::get();
        assert_eq!(balances_issuance_before, subtensor_issuance_before);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &setup.coldkey,
            netuid,
        );

        // `recycle_alpha` does not swap, so the author's only income is the fee.
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::recycle_alpha {
            hotkey,
            amount: alpha_amount,
            netuid,
        });
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(setup.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &setup.coldkey,
            netuid,
        );
        let alpha_fee = alpha_before - alpha_after - alpha_amount;
        assert!(!alpha_fee.is_zero());
        let fee_tao = alpha_fee_event_tao(&setup.coldkey, netuid, alpha_fee);

        assert!(!fee_tao.is_zero());
        assert_eq!(
            Balances::free_balance(block_builder),
            block_builder_balance_before.saturating_add(fee_tao)
        );
        assert_eq!(Balances::total_issuance(), balances_issuance_before);
        assert_eq!(
            SubtensorModule::get_total_issuance(),
            subtensor_issuance_before
        );
        assert_eq!(
            pallet_subtensor::TotalTaoBurned::<Test>::get(),
            burned_before
        );
        assert_eq!(
            pallet_subtensor::TotalTaoRecycled::<Test>::get(),
            recycled_before
        );
        assert!(SubtensorModule::issuance_accounting_holds());
    });
}

#[test]
fn alpha_transaction_fees_without_author_counted_once_under_burn_mode() {
    new_test_ext().execute_with(|| {
        let stake_amount = TAO;
        let unstake_amount = AlphaBalance::from(TAO / 50);
        let setup = setup_subnets(1, 1);
        let netuid = setup.subnets[0].netuid;
        let hotkey = setup.hotkeys[0];
        setup_stake(netuid, &setup.coldkey, &hotkey, stake_amount);

        let current_balance = Balances::free_balance(setup.coldkey);
        remove_balance_from_coldkey_account(&setup.coldkey, current_balance);
        assert_eq!(Balances::free_balance(setup.coldkey), TaoBalance::ZERO);

        let burn_account: U256 = BurnAccountId::get().into_account_truncating();
        let burn_balance_before = Balances::free_balance(burn_account);
        let balances_issuance_before = Balances::total_issuance();
        let subtensor_issuance_before = SubtensorModule::get_total_issuance();
        let burned_before = pallet_subtensor::TotalTaoBurned::<Test>::get();
        assert_eq!(balances_issuance_before, subtensor_issuance_before);
        let alpha_before = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &setup.coldkey,
            netuid,
        );

        set_mock_block_author(None);
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::remove_stake {
            hotkey,
            netuid,
            amount_unstaked: unstake_amount,
        });
        let info = call.get_dispatch_info();
        let ext = pallet_transaction_payment::ChargeTransactionPayment::<Test>::from(0.into());
        assert_ok!(ext.dispatch_transaction(
            RuntimeOrigin::signed(setup.coldkey).into(),
            call,
            &info,
            0,
            0,
        ));

        let alpha_after = SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &setup.coldkey,
            netuid,
        );
        let alpha_fee = alpha_before - alpha_after - unstake_amount;
        assert!(!alpha_fee.is_zero());
        let removed_tao = alpha_fee_event_tao(&setup.coldkey, netuid, alpha_fee);

        assert!(!removed_tao.is_zero());
        assert_eq!(Balances::free_balance(burn_account), burn_balance_before);
        assert_eq!(
            balances_issuance_before - Balances::total_issuance(),
            removed_tao
        );
        // Alpha fee path goes through recycle_or_burn_tao once (not also OnUnbalanced).
        assert_eq!(
            SubtensorModule::get_total_issuance(),
            subtensor_issuance_before
        );
        assert_eq!(
            pallet_subtensor::TotalTaoBurned::<Test>::get(),
            burned_before.saturating_add(removed_tao)
        );
        assert!(SubtensorModule::issuance_accounting_holds());
    });
}
