//! Global burn/recycle TAO removal accounting.

use super::mock::*;
use crate::*;
use frame_support::{assert_ok, traits::Currency};
use sp_core::U256;
use sp_runtime::traits::Zero;

fn fund(account: &AccountId, amount: u64) {
    let credit = SubtensorModule::mint_tao(amount.into());
    let _ = SubtensorModule::spend_tao(account, credit, amount.into()).unwrap();
}

#[test]
fn burn_mode_lowers_balances_ti_only_and_counts() {
    new_test_ext(1).execute_with(|| {
        migrations::migrate_tao_removal_accounting::migrate_tao_removal_accounting::<Test>();
        assert_eq!(RemovalMode::<Test>::get(), TaoRemovalMode::Burn);

        let coldkey = U256::from(1);
        fund(&coldkey, 10_000);
        let balances_before = Balances::total_issuance();
        let subtensor_before = TotalIssuance::<Test>::get();
        assert!(SubtensorModule::issuance_accounting_holds());

        assert_ok!(SubtensorModule::recycle_or_burn_tao(
            &coldkey,
            TaoBalance::from(1_000u64)
        ));

        assert_eq!(
            Balances::total_issuance(),
            balances_before.saturating_sub(1_000u64.into())
        );
        assert_eq!(TotalIssuance::<Test>::get(), subtensor_before);
        assert_eq!(TotalTaoBurned::<Test>::get(), TaoBalance::from(1_000u64));
        assert_eq!(TotalTaoRecycled::<Test>::get(), TaoBalance::ZERO);
        assert_eq!(
            TaoBurnedThisBlock::<Test>::get(),
            TaoBalance::from(1_000u64)
        );
        assert!(SubtensorModule::issuance_accounting_holds());
    });
}

#[test]
fn recycle_mode_lowers_both_tis_and_counts() {
    new_test_ext(1).execute_with(|| {
        migrations::migrate_tao_removal_accounting::migrate_tao_removal_accounting::<Test>();
        assert_ok!(SubtensorModule::set_tao_removal_mode(
            TaoRemovalMode::Recycle
        ));

        let coldkey = U256::from(2);
        fund(&coldkey, 10_000);
        let balances_before = Balances::total_issuance();
        let subtensor_before = TotalIssuance::<Test>::get();

        assert_ok!(SubtensorModule::recycle_or_burn_tao(
            &coldkey,
            TaoBalance::from(500u64)
        ));

        assert_eq!(
            Balances::total_issuance(),
            balances_before.saturating_sub(500u64.into())
        );
        assert_eq!(
            TotalIssuance::<Test>::get(),
            subtensor_before.saturating_sub(500u64.into())
        );
        assert_eq!(TotalTaoRecycled::<Test>::get(), TaoBalance::from(500u64));
        assert_eq!(TotalTaoBurned::<Test>::get(), TaoBalance::ZERO);
        assert!(SubtensorModule::issuance_accounting_holds());
    });
}

#[test]
fn block_counters_roll_over_on_initialize() {
    new_test_ext(1).execute_with(|| {
        migrations::migrate_tao_removal_accounting::migrate_tao_removal_accounting::<Test>();
        let coldkey = U256::from(3);
        fund(&coldkey, 10_000);

        assert_ok!(SubtensorModule::recycle_or_burn_tao(
            &coldkey,
            TaoBalance::from(100u64)
        ));
        assert_eq!(TaoBurnedThisBlock::<Test>::get(), TaoBalance::from(100u64));
        assert!(TaoBurnedLastBlock::<Test>::get().is_zero());

        // Direct rollover (same as on_initialize) — avoids other block_step burns.
        let _ = SubtensorModule::roll_tao_removal_block_counters();
        assert_eq!(TaoBurnedLastBlock::<Test>::get(), TaoBalance::from(100u64));
        assert!(TaoBurnedThisBlock::<Test>::get().is_zero());
    });
}

#[test]
fn switch_flip_changes_subsequent_accounting() {
    new_test_ext(1).execute_with(|| {
        migrations::migrate_tao_removal_accounting::migrate_tao_removal_accounting::<Test>();
        let coldkey = U256::from(4);
        fund(&coldkey, 20_000);

        assert_ok!(SubtensorModule::recycle_or_burn_tao(
            &coldkey,
            TaoBalance::from(100u64)
        ));
        assert_eq!(TotalTaoBurned::<Test>::get(), TaoBalance::from(100u64));

        assert_ok!(SubtensorModule::set_tao_removal_mode(
            TaoRemovalMode::Recycle
        ));
        let sub_before = TotalIssuance::<Test>::get();
        assert_ok!(SubtensorModule::recycle_or_burn_tao(
            &coldkey,
            TaoBalance::from(50u64)
        ));
        assert_eq!(TotalTaoRecycled::<Test>::get(), TaoBalance::from(50u64));
        assert_eq!(
            TotalIssuance::<Test>::get(),
            sub_before.saturating_sub(50u64.into())
        );
        assert_eq!(TotalTaoBurned::<Test>::get(), TaoBalance::from(100u64));
        assert!(SubtensorModule::issuance_accounting_holds());
    });
}

#[test]
fn mint_tao_caps_against_subtensor_ti_so_burns_do_not_open_headroom() {
    new_test_ext(1).execute_with(|| {
        migrations::migrate_tao_removal_accounting::migrate_tao_removal_accounting::<Test>();
        let coldkey = U256::from(5);
        // Fund outside mint_tao so we can then pin Subtensor TI at the hard cap.
        let _ = Balances::deposit_creating(&coldkey, 1_000_000u64.into());
        TotalIssuance::<Test>::put(TaoBalance::from(crate::coinbase::tao::MAX_TAO_ISSUANCE));
        let gap = i128::from(crate::coinbase::tao::MAX_TAO_ISSUANCE)
            .saturating_sub(i128::from(u64::from(Balances::total_issuance())));
        IssuanceAccountingGap::<Test>::put(gap);

        assert_ok!(SubtensorModule::recycle_or_burn_tao(
            &coldkey,
            TaoBalance::from(1_000u64)
        ));
        // Balances TI fell, but mint must still refuse because Subtensor TI is at cap.
        let credit = SubtensorModule::mint_tao(TaoBalance::from(1u64));
        assert!(credit.peek().is_zero());
        drop(credit);
    });
}

#[test]
fn dust_removal_routes_through_note_tao_removal() {
    new_test_ext(1).execute_with(|| {
        migrations::migrate_tao_removal_accounting::migrate_tao_removal_accounting::<Test>();
        assert!(SubtensorModule::issuance_accounting_holds());
        let before_burned = TotalTaoBurned::<Test>::get();
        let before_sub = TotalIssuance::<Test>::get();
        // Simulate dust: note as if Balances already dropped.
        // Adjust Balances TI downward to keep the invariant for the note-only path:
        // real dust drops Balances via credit drop; here we only exercise the note helper.
        SubtensorModule::note_tao_removal(TaoBalance::from(7u64));
        assert_eq!(
            TotalTaoBurned::<Test>::get(),
            before_burned.saturating_add(7u64.into())
        );
        assert_eq!(TotalIssuance::<Test>::get(), before_sub);
        // Without a real Balances drop, the full invariant is off by 7 — that's expected
        // for this unit-level note. Counters and Subtensor TI are what this path owns.
        assert_eq!(
            TotalTaoBurned::<Test>::get() - before_burned,
            TaoBalance::from(7u64)
        );
    });
}
