//! Partial and full basket share redemption directly to free TAO (`redeem_basket`) and
//! slice-exact preview (`get_basket_redeem_preview`).
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use crate::tests::claim_root::{
    escrow_alpha, fund_pool, fund_shares, register_on_root, root_stake_of, zero_claim_threshold,
};
use crate::tests::mock::*;
use crate::{
    BasketClaimForfeitCapTao, BasketClaimRowDustBps, BasketClaimRowDustCapTao,
    BasketClaimSliceDustTao, BasketClaimed, BasketRedeemedTao, BasketShares,
    DeferredBasketCashClaimed, DeferredBasketCashReserve, Error, Event, HotkeySwapBasketCredits,
    LastColdkeyHotkeyStakeBlock, PendingBasketDeposits, RootClaimableThreshold,
    RootStakeUnlockInterval, StakingHotkeys, SubnetAlphaOut, SubnetTAO, TotalStake,
};
use frame_support::dispatch::{DispatchResultWithPostInfo, GetDispatchInfo};
use frame_support::{assert_err_ignore_postinfo, assert_ok};
use sp_core::U256;
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

fn setup_env() -> (U256, U256, NetUid) {
    let owner = U256::from(1001);
    let hotkey = U256::from(1002);
    add_network(NetUid::ROOT, 1, 0);
    let netuid = add_dynamic_network(&hotkey, &owner);
    remove_owner_registration_stake(netuid);
    fund_pool(netuid);
    SubtensorModule::set_tao_weight(u64::MAX);
    zero_claim_threshold();
    register_on_root(&hotkey, 0);
    (owner, hotkey, netuid)
}

fn seed_opening_alpha(hotkey: &U256, netuid: NetUid, alpha: u64) {
    let escrow = SubtensorModule::get_beta_escrow_account_id();
    SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
        hotkey,
        &escrow,
        netuid,
        alpha.into(),
    );
    SubtensorModule::increase_basket_sell_basis(hotkey, netuid, alpha);
}

fn seed_root_cash(hotkey: &U256, tao: u64) {
    let escrow = SubtensorModule::get_beta_escrow_account_id();
    let root_account = SubtensorModule::get_subnet_account_id(NetUid::ROOT).unwrap();
    add_balance_to_coldkey_account(&root_account, tao.into());
    SubtensorModule::credit_root_slot(hotkey, &escrow, tao.into());
}

fn redeem(
    who: U256,
    hotkey: U256,
    shares: Option<u64>,
    min_tao_out: u64,
) -> DispatchResultWithPostInfo {
    SubtensorModule::redeem_basket(
        RuntimeOrigin::signed(who),
        hotkey,
        shares,
        min_tao_out.into(),
    )
}

fn buy_shares(who: U256, hotkey: U256, fund: u64, deposit: u64) -> u64 {
    add_balance_to_coldkey_account(&who, fund.into());
    assert_ok!(SubtensorModule::stake_into_basket(
        RuntimeOrigin::signed(who),
        hotkey,
        deposit.into(),
    ));
    SubtensorModule::get_basket_owed_shares(&hotkey, &who)
}

fn assert_root_reserve_conservation() {
    let root_account = SubtensorModule::get_subnet_account_id(NetUid::ROOT).unwrap();
    let root_tao = SubnetTAO::<Test>::get(NetUid::ROOT);
    assert_eq!(
        SubtensorModule::get_coldkey_balance(&root_account),
        root_tao
    );
    assert_eq!(
        root_tao.to_u64(),
        SubnetAlphaOut::<Test>::get(NetUid::ROOT).to_u64()
    );
}

#[test]
fn pure_buyer_partial_and_full_redeem_to_wallet_cleans_up_state() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 100);
        seed_root_cash(&hotkey, 5_000_000);

        let bob = U256::from(2001);
        let minted = buy_shares(bob, hotkey, 40_000_000, 20_000_000);
        assert!(minted > 0);
        assert_eq!(root_stake_of(&hotkey, &bob), 0);
        assert!(StakingHotkeys::<Test>::get(bob).contains(&hotkey));

        let part = minted * 2 / 5;
        let preview = SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, Some(part))
            .expect("partial preview");
        assert_eq!((preview.owed_shares, preview.shares), (minted, part));
        assert!(preview.redeemable_tao.to_u64() > 0);

        let free_before = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        let total_stake_before = TotalStake::<Test>::get().to_u64();
        assert_ok!(redeem(
            bob,
            hotkey,
            Some(part),
            preview.redeemable_tao.to_u64()
        ));
        let paid = SubtensorModule::get_coldkey_balance(&bob).to_u64() - free_before;
        assert_eq!(paid, preview.redeemable_tao.to_u64());
        assert_eq!(root_stake_of(&hotkey, &bob), 0);
        assert_eq!(fund_shares(&hotkey), minted - part);
        assert_eq!(
            SubtensorModule::get_basket_owed_shares(&hotkey, &bob),
            minted - part
        );
        System::assert_last_event(
            Event::BasketRedeemed {
                hotkey,
                coldkey: bob,
                shares: part,
                tao: paid.into(),
                remaining_shares: minted - part,
            }
            .into(),
        );
        assert_eq!(BasketRedeemedTao::<Test>::get(hotkey).to_u64(), paid);
        assert!(StakingHotkeys::<Test>::get(bob).contains(&hotkey));
        assert!(TotalStake::<Test>::get().to_u64() < total_stake_before);
        assert_root_reserve_conservation();

        let free_before_all = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        assert_ok!(redeem(bob, hotkey, None, 1));
        let paid_all = SubtensorModule::get_coldkey_balance(&bob).to_u64() - free_before_all;
        assert!(paid_all > 0);
        assert_eq!((root_stake_of(&hotkey, &bob), fund_shares(&hotkey)), (0, 0));
        assert_eq!(SubtensorModule::get_basket_owed_shares(&hotkey, &bob), 0);
        assert!(!BasketClaimed::<Test>::contains_key(hotkey, bob));
        assert!(!StakingHotkeys::<Test>::get(bob).contains(&hotkey));
        System::assert_last_event(
            Event::BasketRedeemed {
                hotkey,
                coldkey: bob,
                shares: minted - part,
                tao: paid_all.into(),
                remaining_shares: 0,
            }
            .into(),
        );
        assert_root_reserve_conservation();
    });
}

#[test]
fn mixed_holder_partial_redeem_preserves_root_stake_and_hold() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        RootStakeUnlockInterval::<Test>::put(100u64);
        seed_opening_alpha(&hotkey, netuid, 100);

        let alice = U256::from(3001);
        let root_principal = 100_000_000u64;
        add_balance_to_coldkey_account(&alice, (root_principal * 3).into());
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(alice),
            hotkey,
            NetUid::ROOT,
            root_principal.into(),
        ));
        let initial_age = LastColdkeyHotkeyStakeBlock::<Test>::get(alice, hotkey);
        assert_eq!(initial_age, Some(1));

        seed_opening_alpha(&hotkey, netuid, 10_000_000);
        PendingBasketDeposits::<Test>::insert(hotkey, netuid, AlphaBalance::from(10_000_000));
        SubtensorModule::flush_basket_deposits_for_hotkey(&hotkey);
        assert_ok!(SubtensorModule::stake_into_basket(
            RuntimeOrigin::signed(alice),
            hotkey,
            20_000_000u64.into(),
        ));
        let owed_before = SubtensorModule::get_basket_owed_shares(&hotkey, &alice);
        assert!(owed_before > 0);

        let remove_root = || {
            SubtensorModule::remove_stake(
                RuntimeOrigin::signed(alice),
                hotkey,
                NetUid::ROOT,
                10_000_000u64.into(),
            )
        };

        step_block(49);
        assert_err_ignore_postinfo!(remove_root(), Error::<Test>::RootStakeLocked);

        let slice = owed_before / 2;
        let free_before = SubtensorModule::get_coldkey_balance(&alice).to_u64();
        assert_ok!(redeem(alice, hotkey, Some(slice), 1));
        assert!(SubtensorModule::get_coldkey_balance(&alice).to_u64() > free_before);
        assert_eq!(root_stake_of(&hotkey, &alice), root_principal);
        assert_eq!(
            LastColdkeyHotkeyStakeBlock::<Test>::get(alice, hotkey),
            initial_age
        );
        assert_eq!(
            SubtensorModule::get_basket_owed_shares(&hotkey, &alice),
            owed_before - slice
        );

        step_block(50);
        assert_err_ignore_postinfo!(remove_root(), Error::<Test>::RootStakeLocked);
        step_block(1);
        assert_ok!(remove_root());
    });
}

#[test]
fn redeem_basket_validation_and_min_tao_out_rollback_and_refund_weight() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 100);

        let bob = U256::from(2002);
        add_balance_to_coldkey_account(&bob, 50_000_000u64.into());

        assert_err_ignore_postinfo!(
            redeem(bob, hotkey, None, 0),
            Error::<Test>::NotEnoughStakeToWithdraw
        );
        let err_zero = redeem(bob, hotkey, Some(0), 0).expect_err("zero shares must fail");
        assert_eq!(err_zero.error, Error::<Test>::AmountTooLow.into());
        assert_eq!(
            err_zero.post_info.actual_weight,
            Some(<Test as frame_system::Config>::DbWeight::get().reads(1))
        );
        assert!(SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, None).is_none());
        assert!(SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, Some(0)).is_none());

        assert_ok!(SubtensorModule::stake_into_basket(
            RuntimeOrigin::signed(bob),
            hotkey,
            20_000_000u64.into(),
        ));
        let owed = SubtensorModule::get_basket_owed_shares(&hotkey, &bob);
        assert_err_ignore_postinfo!(
            redeem(bob, hotkey, Some(owed + 1), 0),
            Error::<Test>::NotEnoughStakeToWithdraw
        );
        assert!(
            SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, Some(owed + 1)).is_none()
        );

        let slice = owed / 2;
        let preview = SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, Some(slice))
            .expect("preview");
        let bal_before = SubtensorModule::get_coldkey_balance(&bob);
        let escrow_before = escrow_alpha(&hotkey, netuid);
        let floor = preview.redeemable_tao.to_u64() + 1;
        let declared = RuntimeCall::SubtensorModule(crate::Call::redeem_basket {
            hotkey,
            shares: Some(slice),
            min_tao_out: floor.into(),
        })
        .get_dispatch_info()
        .call_weight;

        let err = redeem(bob, hotkey, Some(slice), floor).expect_err("floor breach must roll back");
        assert_eq!(err.error, Error::<Test>::BasketMinOutNotMet.into());
        let actual = err
            .post_info
            .actual_weight
            .expect("refunded failure weight");
        assert!(
            actual.all_lte(declared),
            "actual {actual:?} > declared {declared:?}"
        );
        assert_eq!(SubtensorModule::get_coldkey_balance(&bob), bal_before);
        assert_eq!(fund_shares(&hotkey), owed);
        assert_eq!(escrow_alpha(&hotkey, netuid), escrow_before);
    });
}

#[test]
fn redeem_basket_failed_transfer_charges_payout_weight_and_rolls_back() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, _netuid) = setup_env();
        let bob = U256::from(2013);
        let owed = buy_shares(bob, hotkey, 50_000_000, 20_000_000);
        let slice = owed / 2;
        let declared = RuntimeCall::SubtensorModule(crate::Call::redeem_basket {
            hotkey,
            shares: Some(slice),
            min_tao_out: 0u64.into(),
        })
        .get_dispatch_info()
        .call_weight;

        let root_account =
            SubtensorModule::get_subnet_account_id(NetUid::ROOT).expect("root subnet account");
        let _ = <Balances as frame_support::traits::Currency<_>>::make_free_balance_be(
            &root_account,
            TaoBalance::ZERO,
        );
        let bal_before = SubtensorModule::get_coldkey_balance(&bob);
        let root_tao_before = SubnetTAO::<Test>::get(NetUid::ROOT);

        let err = redeem(bob, hotkey, Some(slice), 0)
            .expect_err("unfunded root subnet account must fail wallet transfer");
        assert_eq!(err.error, Error::<Test>::InsufficientTaoBalance.into());
        let actual = err
            .post_info
            .actual_weight
            .expect("refunded failure weight");
        assert!(actual.all_gte(SubtensorModule::redeem_basket_payout_weight()));
        assert!(actual.all_lte(declared));
        assert_eq!(SubtensorModule::get_coldkey_balance(&bob), bal_before);
        assert_eq!(SubnetTAO::<Test>::get(NetUid::ROOT), root_tao_before);
        assert_eq!(SubtensorModule::get_basket_owed_shares(&hotkey, &bob), owed);
        assert_eq!(fund_shares(&hotkey), owed);
    });
}

#[test]
fn redeem_basket_leaves_deferred_dividends_and_ignores_claim_threshold() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 100);

        let bob = U256::from(2003);
        let owed = buy_shares(bob, hotkey, 30_000_000, 10_000_000);
        DeferredBasketCashClaimed::<Test>::insert(hotkey, bob, -500_000_i128);
        RootClaimableThreshold::<Test>::insert(NetUid::ROOT, I96F32::from_num(50_000_000u64));

        assert_ok!(redeem(bob, hotkey, Some(owed / 5), 1));
        assert_eq!(
            DeferredBasketCashClaimed::<Test>::get(hotkey, bob),
            -500_000_i128
        );
        assert_eq!(root_stake_of(&hotkey, &bob), 0);
    });
}

#[test]
fn redeem_basket_preview_matches_dust_skip_and_zero_payout_fails() {
    new_test_ext(1).execute_with(|| {
        let (owner, hotkey, healthy) = setup_env();
        let dust_net = add_dynamic_network(&hotkey, &owner);
        remove_owner_registration_stake(dust_net);
        fund_pool(dust_net);

        seed_opening_alpha(&hotkey, healthy, 100_000_000);
        seed_opening_alpha(&hotkey, dust_net, 50_000);
        BasketShares::<Test>::insert(hotkey, 100_000_000u64);
        let bob = U256::from(2004);
        add_balance_to_coldkey_account(&bob, 10_000_000u64.into());
        BasketClaimed::<Test>::insert(hotkey, bob, -20_000_000_i128);

        BasketClaimRowDustCapTao::<Test>::put(1_000_000_000u64);
        BasketClaimRowDustBps::<Test>::put(10u16);
        BasketClaimSliceDustTao::<Test>::put(100_000u64);
        BasketClaimForfeitCapTao::<Test>::put(10_000_000u64);

        let slice = 10_000_000u64;
        let preview = SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, Some(slice))
            .expect("preview");
        assert_eq!((preview.dust_rows, preview.rows_to_sell), (1, 1));
        assert!(preview.forfeited_tao_est.to_u64() > 0);
        assert!(preview.redeemable_tao.to_u64() < preview.gross_tao.to_u64());

        let free_before = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        let dust_before = escrow_alpha(&hotkey, dust_net);
        assert_ok!(redeem(
            bob,
            hotkey,
            Some(slice),
            preview.redeemable_tao.to_u64()
        ));
        assert_eq!(
            SubtensorModule::get_coldkey_balance(&bob).to_u64() - free_before,
            preview.redeemable_tao.to_u64()
        );
        assert_eq!(escrow_alpha(&hotkey, dust_net), dust_before);

        let owed_now = SubtensorModule::get_basket_owed_shares(&hotkey, &bob);
        BasketClaimSliceDustTao::<Test>::put(u64::MAX);
        BasketClaimForfeitCapTao::<Test>::put(u64::MAX);
        assert!(SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, Some(1)).is_none());
        assert_err_ignore_postinfo!(redeem(bob, hotkey, Some(1), 0), Error::<Test>::AmountTooLow);
        assert_err_ignore_postinfo!(
            redeem(bob, hotkey, Some(1), 1),
            Error::<Test>::BasketMinOutNotMet
        );
        assert_eq!(
            SubtensorModule::get_basket_owed_shares(&hotkey, &bob),
            owed_now
        );
    });
}

#[test]
fn redeem_basket_succeeds_after_hotkey_deregistered_from_root() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 100);

        let bob = U256::from(2005);
        buy_shares(bob, hotkey, 30_000_000, 10_000_000);
        crate::IsNetworkMember::<Test>::remove(hotkey, NetUid::ROOT);
        crate::Uids::<Test>::remove(NetUid::ROOT, hotkey);
        assert!(!SubtensorModule::is_hotkey_registered_on_network(
            NetUid::ROOT,
            &hotkey
        ));

        let free_before = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        assert_ok!(redeem(bob, hotkey, None, 1));
        assert!(SubtensorModule::get_coldkey_balance(&bob).to_u64() > free_before);
        assert_eq!(fund_shares(&hotkey), 0);
    });
}

#[test]
fn redeem_basket_retains_concavity_surplus_until_last_redeemer() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        let pool_tao = TaoBalance::from(100_000_000u64);
        SubnetTAO::<Test>::insert(netuid, pool_tao);
        crate::SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(100_000_000u64));
        if let Some(subnet_account) = SubtensorModule::get_subnet_account_id(netuid) {
            add_balance_to_coldkey_account(&subnet_account, pool_tao);
        }
        seed_opening_alpha(&hotkey, netuid, 50_000_000);
        BasketShares::<Test>::insert(hotkey, 100_000_000u64);

        let (alice, bob) = (U256::from(2006), U256::from(2007));
        for who in [alice, bob] {
            add_balance_to_coldkey_account(&who, 10_000_000u64.into());
            BasketClaimed::<Test>::insert(hotkey, who, -50_000_000_i128);
        }

        assert_ok!(redeem(bob, hotkey, None, 1));
        assert!(escrow_alpha(&hotkey, NetUid::ROOT) > 0);
        assert_root_reserve_conservation();

        assert_ok!(redeem(alice, hotkey, None, 1));
        assert_eq!(
            (
                fund_shares(&hotkey),
                escrow_alpha(&hotkey, NetUid::ROOT),
                escrow_alpha(&hotkey, netuid)
            ),
            (0, 0, 0)
        );
        assert_root_reserve_conservation();
    });
}

#[test]
fn redeem_basket_works_through_utility_batch_and_proxy() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 100);

        let (bob, delegate) = (U256::from(2008), U256::from(2009));
        add_balance_to_coldkey_account(&delegate, 10_000_000u64.into());
        let total = buy_shares(bob, hotkey, 100_000_000, 40_000_000);
        let quarter = total / 4;
        let part_call = RuntimeCall::SubtensorModule(crate::Call::redeem_basket {
            hotkey,
            shares: Some(quarter),
            min_tao_out: TaoBalance::from(1),
        });

        let bob_before_batch = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        assert_ok!(Utility::batch(
            RuntimeOrigin::signed(bob),
            vec![part_call.clone(), part_call],
        ));
        assert!(SubtensorModule::get_coldkey_balance(&bob).to_u64() > bob_before_batch);
        assert_eq!(
            SubtensorModule::get_basket_owed_shares(&hotkey, &bob),
            total - quarter * 2
        );

        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(bob),
            delegate,
            subtensor_runtime_common::ProxyType::Staking,
            0,
        ));
        let bob_before_proxy = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        let delegate_before = SubtensorModule::get_coldkey_balance(&delegate).to_u64();
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(delegate),
            bob,
            Some(subtensor_runtime_common::ProxyType::Staking),
            Box::new(RuntimeCall::SubtensorModule(crate::Call::redeem_basket {
                hotkey,
                shares: None,
                min_tao_out: TaoBalance::from(1),
            })),
        ));
        assert_eq!(
            pallet_subtensor_proxy::LastCallResult::<Test>::get(bob),
            Some(Ok(()))
        );
        assert!(SubtensorModule::get_coldkey_balance(&bob).to_u64() > bob_before_proxy);
        assert_eq!(
            SubtensorModule::get_coldkey_balance(&delegate).to_u64(),
            delegate_before
        );
        assert_eq!(
            (
                SubtensorModule::get_basket_owed_shares(&hotkey, &bob),
                fund_shares(&hotkey)
            ),
            (0, 0)
        );
        assert_root_reserve_conservation();
    });
}

#[test]
fn redeem_basket_between_dissolution_and_cleanup_preserves_total_stake() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 100);

        let (bob, alice) = (U256::from(2010), U256::from(2011));
        buy_shares(bob, hotkey, 100_000_000, 20_000_000);
        add_balance_to_coldkey_account(&alice, 100_000_000u64.into());
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(alice),
            hotkey,
            NetUid::ROOT,
            50_000_000u64.into(),
        ));
        TotalStake::<Test>::put(
            SubnetTAO::<Test>::get(NetUid::ROOT) + SubnetTAO::<Test>::get(netuid),
        );

        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let expected_stake = SubnetTAO::<Test>::get(NetUid::ROOT);
        assert_eq!(TotalStake::<Test>::get(), expected_stake);

        let free_before = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        assert_ok!(redeem(bob, hotkey, None, 1));
        assert!(SubtensorModule::get_coldkey_balance(&bob).to_u64() > free_before);
        assert_eq!(TotalStake::<Test>::get(), expected_stake);
        assert_root_reserve_conservation();
    });
}

#[test]
fn full_redeem_preserves_hotkey_swap_credit_for_deferred_dividends_across_swaps() {
    new_test_ext(1).execute_with(|| {
        let (_owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 10_000_100);

        let (bob, bob_new) = (U256::from(2012), U256::from(2013));
        add_balance_to_coldkey_account(&bob, 100_000_000u64.into());
        BasketShares::<Test>::insert(hotkey, 10_000_000u64);
        BasketClaimed::<Test>::insert(hotkey, bob, -10_000_000_i128);
        DeferredBasketCashClaimed::<Test>::insert(hotkey, bob, -500_000_i128);
        DeferredBasketCashReserve::<Test>::insert(hotkey, 500_000u64);
        let root_account = SubtensorModule::get_subnet_account_id(NetUid::ROOT).unwrap();
        add_balance_to_coldkey_account(&root_account, 500_000u64.into());
        SubnetTAO::<Test>::mutate(NetUid::ROOT, |t| *t += TaoBalance::from(500_000));
        SubnetAlphaOut::<Test>::mutate(NetUid::ROOT, |a| *a += AlphaBalance::from(500_000));
        TotalStake::<Test>::mutate(|t| *t += TaoBalance::from(500_000));
        HotkeySwapBasketCredits::<Test>::insert(bob, hotkey, ());

        assert_ok!(redeem(bob, hotkey, None, 1));
        assert_eq!(SubtensorModule::get_basket_owed_shares(&hotkey, &bob), 0);
        assert!(HotkeySwapBasketCredits::<Test>::contains_key(bob, hotkey));

        assert_ok!(SubtensorModule::do_swap_coldkey(&bob, &bob_new));
        assert!(HotkeySwapBasketCredits::<Test>::contains_key(
            bob_new, hotkey
        ));

        // Subsequent hotkey swap transfers deferred credit and cleans up the old credit marker.
        let new_hotkey = U256::from(1003);
        let _ = SubtensorModule::transfer_basket_for_new_hotkey(&hotkey, &new_hotkey);
        assert!(!HotkeySwapBasketCredits::<Test>::contains_key(
            bob_new, hotkey
        ));
        assert!(HotkeySwapBasketCredits::<Test>::contains_key(
            bob_new, new_hotkey
        ));
        assert_ok!(SubtensorModule::claim_root_with_hotkey(
            RuntimeOrigin::signed(bob_new),
            new_hotkey,
        ));
        assert_eq!(root_stake_of(&new_hotkey, &bob_new), 500_000);
    });
}

#[test]
fn preview_matches_exact_per_row_floored_payout_at_zero_slippage() {
    new_test_ext(1).execute_with(|| {
        let (owner, hotkey, netuid1) = setup_env();
        let netuid2 = add_dynamic_network(&hotkey, &owner);
        remove_owner_registration_stake(netuid2);
        fund_pool(netuid2);

        for netuid in [netuid1, netuid2] {
            seed_opening_alpha(&hotkey, netuid, 1_000_000_001);
            crate::SubnetFastMovingPrice::<Test>::insert(netuid, U64F64::from_num(10));
        }
        BasketShares::<Test>::insert(hotkey, 2_000_000_000u64);
        let bob = U256::from(2014);
        add_balance_to_coldkey_account(&bob, 10_000_000u64.into());
        BasketClaimed::<Test>::insert(hotkey, bob, -2_000_000_000_i128);

        let half = 1_000_000_000u64;
        let preview = SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, Some(half))
            .expect("exact preview");
        let free_before = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        assert_ok!(redeem(
            bob,
            hotkey,
            Some(half),
            preview.redeemable_tao.to_u64()
        ));
        assert_eq!(
            SubtensorModule::get_coldkey_balance(&bob).to_u64() - free_before,
            preview.redeemable_tao.to_u64()
        );
        assert_root_reserve_conservation();
    });
}

#[test]
fn redeem_basket_rejects_zero_payout_even_with_terminal_write_off() {
    new_test_ext(1).execute_with(|| {
        let (owner, hotkey, healthy_netuid) = setup_env();
        let dead_netuid = add_dynamic_network(&hotkey, &owner);
        remove_owner_registration_stake(dead_netuid);
        fund_pool(dead_netuid);

        seed_opening_alpha(&hotkey, healthy_netuid, 1_000_000_000);
        seed_opening_alpha(&hotkey, dead_netuid, 1_000_000_000);
        // Drain dead_netuid's pool so it is classified as terminal garbage (`written_off = 1`),
        // while healthy_netuid's partial slice is skipped as dust.
        SubnetTAO::<Test>::insert(dead_netuid, TaoBalance::ZERO);
        assert_eq!(
            SubtensorModule::try_realizable_tao_for_alpha(dead_netuid, 1_000_000_000),
            Ok(None)
        );
        BasketClaimRowDustCapTao::<Test>::put(0u64);
        BasketClaimRowDustBps::<Test>::put(0u16);
        BasketClaimSliceDustTao::<Test>::put(10_000_000_000u64);
        BasketClaimForfeitCapTao::<Test>::put(10_000_000_000u64);

        let bob = U256::from(2017);
        BasketShares::<Test>::insert(hotkey, 2_000_000_000u64);
        BasketClaimed::<Test>::insert(hotkey, bob, -2_000_000_000_i128);
        add_balance_to_coldkey_account(&bob, 10_000_000u64.into());

        let slice = 1_000_000_000u64;
        let bal_before = SubtensorModule::get_coldkey_balance(&bob);
        let healthy_before = escrow_alpha(&hotkey, healthy_netuid);
        let dead_before = escrow_alpha(&hotkey, dead_netuid);

        assert!(SubtensorModule::get_basket_redeem_preview(&hotkey, &bob, Some(slice)).is_none());
        assert_err_ignore_postinfo!(
            redeem(bob, hotkey, Some(slice), 0),
            Error::<Test>::AmountTooLow
        );
        assert_eq!(SubtensorModule::get_coldkey_balance(&bob), bal_before);
        assert_eq!(
            SubtensorModule::get_basket_owed_shares(&hotkey, &bob),
            2_000_000_000
        );
        assert_eq!(fund_shares(&hotkey), 2_000_000_000);
        assert_eq!(escrow_alpha(&hotkey, healthy_netuid), healthy_before);
        assert_eq!(escrow_alpha(&hotkey, dead_netuid), dead_before);
    });
}

#[test]
fn pure_buyer_full_redeem_after_validator_hotkey_swap_leaves_no_stale_staking_hotkey() {
    new_test_ext(1).execute_with(|| {
        let (owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 100);
        // Fund validator owner for hotkey swap cost.
        add_balance_to_coldkey_account(&owner, 10_000_000_000u64.into());

        let bob = U256::from(2018);
        let minted = buy_shares(bob, hotkey, 40_000_000, 20_000_000);
        assert!(minted > 0);
        assert_eq!(root_stake_of(&hotkey, &bob), 0);
        assert!(StakingHotkeys::<Test>::get(bob).contains(&hotkey));

        // Validator swaps its root hotkey; basket-only buyer's stale `hotkey` entry must be
        // removed from `StakingHotkeys` and tracked via `HotkeySwapBasketCredits` on `new_hotkey`.
        let new_hotkey = U256::from(2019);
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(owner),
            hotkey,
            new_hotkey,
            Some(NetUid::ROOT),
            false,
        ));
        assert!(!StakingHotkeys::<Test>::get(bob).contains(&hotkey));
        assert!(HotkeySwapBasketCredits::<Test>::contains_key(
            bob, new_hotkey
        ));
        assert_eq!(
            SubtensorModule::get_basket_owed_shares(&new_hotkey, &bob),
            minted
        );

        let bal_before = SubtensorModule::get_coldkey_balance(&bob).to_u64();
        assert_ok!(redeem(bob, new_hotkey, None, 1));
        assert!(SubtensorModule::get_coldkey_balance(&bob).to_u64() > bal_before);
        assert!(!StakingHotkeys::<Test>::get(bob).contains(&hotkey));
        assert!(!StakingHotkeys::<Test>::get(bob).contains(&new_hotkey));
        assert!(!HotkeySwapBasketCredits::<Test>::contains_key(
            bob, new_hotkey
        ));
        assert!(!BasketClaimed::<Test>::contains_key(new_hotkey, bob));
    });
}

#[test]
fn root_hotkey_swap_preserves_other_subnet_auto_stake_and_cleans_basket_only_buyer() {
    new_test_ext(1).execute_with(|| {
        let (owner, hotkey, netuid) = setup_env();
        seed_opening_alpha(&hotkey, netuid, 100);
        add_balance_to_coldkey_account(&owner, 10_000_000_000u64.into());

        let bob = U256::from(2020);
        let carol = U256::from(2021);
        assert!(buy_shares(bob, hotkey, 40_000_000, 20_000_000) > 0);
        assert!(buy_shares(carol, hotkey, 40_000_000, 20_000_000) > 0);

        // `setup_env` registered `hotkey` on `netuid`; set `carol`'s auto-stake to it there.
        assert_ok!(SubtensorModule::set_coldkey_auto_stake_hotkey(
            RuntimeOrigin::signed(carol),
            netuid,
            hotkey,
        ));

        let new_hotkey = U256::from(2023);
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(owner),
            hotkey,
            new_hotkey,
            Some(NetUid::ROOT),
            false,
        ));
        assert!(!StakingHotkeys::<Test>::get(bob).contains(&hotkey));
        assert!(StakingHotkeys::<Test>::get(carol).contains(&hotkey));
        assert_eq!(
            crate::AutoStakeDestination::<Test>::get(carol, netuid),
            Some(hotkey)
        );
    });
}
