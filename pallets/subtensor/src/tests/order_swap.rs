#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use super::mock::*;
use crate::*;
use codec::Encode;
use frame_support::{assert_noop, assert_ok};
use sp_core::U256;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};
use subtensor_swap_interface::{Order, OrderSwapInterface, SwapHandler};

const RAO: u64 = 1_000_000_000;
const AUTHOR: u64 = MOCK_BLOCK_BUILDER;

#[derive(Debug, PartialEq, Eq)]
struct PoolSnapshot {
    tao_reserve: TaoBalance,
    alpha_in: AlphaBalance,
    alpha_out: AlphaBalance,
    total_stake: TaoBalance,
    subnet_volume: u128,
    coldkey_balance: TaoBalance,
    hotkey_stake: AlphaBalance,
    author_balance: TaoBalance,
    subnet_account_balance: TaoBalance,
    initialized: bool,
    balancer_encoded: Vec<u8>,
    events: Vec<frame_system::EventRecord<RuntimeEvent, sp_core::H256>>,
}

fn snapshot(netuid: NetUid, coldkey: U256, hotkey: U256) -> PoolSnapshot {
    let subnet_account = SubtensorModule::get_subnet_account_id(netuid).unwrap();
    PoolSnapshot {
        tao_reserve: SubnetTAO::<Test>::get(netuid),
        alpha_in: SubnetAlphaIn::<Test>::get(netuid),
        alpha_out: SubnetAlphaOut::<Test>::get(netuid),
        total_stake: TotalStake::<Test>::get(),
        subnet_volume: SubnetVolume::<Test>::get(netuid),
        coldkey_balance: Balances::free_balance(coldkey),
        hotkey_stake: SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey, &coldkey, netuid,
        ),
        author_balance: Balances::free_balance(U256::from(AUTHOR)),
        subnet_account_balance: Balances::free_balance(subnet_account),
        initialized: pallet_subtensor_swap::PalSwapInitialized::<Test>::get(netuid),
        balancer_encoded: pallet_subtensor_swap::SwapBalancer::<Test>::get(netuid).encode(),
        events: System::events(),
    }
}

fn setup_dynamic_pool(
    netuid: NetUid,
    owner_coldkey: U256,
    hotkey: U256,
    tao_reserve: u64,
    alpha_in: u64,
    fee_rate: u16,
    initialized: bool,
) {
    add_network_disable_commit_reveal(netuid, 100, 0);
    SubnetMechanism::<Test>::insert(netuid, 1);
    SubtokenEnabled::<Test>::insert(netuid, true);
    TransferToggle::<Test>::insert(netuid, true);
    SubnetTAO::<Test>::insert(netuid, TaoBalance::from(tao_reserve));
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha_in));
    pallet_subtensor_swap::FeeRate::<Test>::insert(netuid, fee_rate);
    pallet_subtensor_swap::PalSwapInitialized::<Test>::insert(netuid, initialized);
    register_ok_neuron(netuid, hotkey, owner_coldkey, 0);
    let subnet_account = SubtensorModule::get_subnet_account_id(netuid).unwrap();
    // Keep the subnet pot funded above ED so fee and TAO payouts mirror mainnet.
    add_balance_to_coldkey_account(&subnet_account, TaoBalance::from(tao_reserve));
    System::set_block_number(System::block_number() + 1);
    System::reset_events();
    reset_amm_swap_counters();
}

fn price_scaled(netuid: NetUid) -> u64 {
    <Test as Config>::SwapInterface::current_alpha_price(netuid)
        .saturating_mul(U64F64::from_num(RAO))
        .saturating_to_num::<u64>()
}

#[test]
fn order_swap_buy_alpha_reuses_prepared_swap_and_matches_unoptimized() {
    for (validate, initialized) in [(true, true), (false, true), (true, false), (false, false)] {
        let netuid = NetUid::from(1);
        let coldkey = U256::from(10);
        let hotkey = U256::from(20);
        let tao_amount = TaoBalance::from(5 * RAO);
        let limit_price = TaoBalance::from(5 * RAO);

        let mut opt_result = None;
        let mut opt_snap = None;
        new_test_ext(1).execute_with(|| {
            setup_dynamic_pool(
                netuid,
                coldkey,
                hotkey,
                100 * RAO,
                200 * RAO,
                196,
                initialized,
            );
            add_balance_to_coldkey_account(&coldkey, TaoBalance::from(20 * RAO));

            let alpha_out = SubtensorModule::buy_alpha(
                &coldkey,
                &hotkey,
                netuid,
                tao_amount,
                limit_price,
                validate,
            )
            .unwrap();
            assert_eq!(amm_swap_executed(), 1, "buy_alpha must run one AMM swap");
            assert_eq!(amm_swap_reused(), 1, "buy_alpha must reuse prepared swap");
            opt_result = Some(alpha_out);
            opt_snap = Some(snapshot(netuid, coldkey, hotkey));
        });

        let mut ref_result = None;
        let mut ref_snap = None;
        new_test_ext(1).execute_with(|| {
            setup_dynamic_pool(
                netuid,
                coldkey,
                hotkey,
                100 * RAO,
                200 * RAO,
                196,
                initialized,
            );
            add_balance_to_coldkey_account(&coldkey, TaoBalance::from(20 * RAO));

            let sim_order = GetAlphaForTao::<Test>::with_amount(tao_amount);
            let sim =
                <Test as Config>::SwapInterface::swap(netuid, sim_order, limit_price, false, true)
                    .unwrap();
            assert!(sim.amount_paid_in.saturating_add(sim.fee_paid) >= tao_amount);
            let alpha_out = SubtensorModule::stake_into_subnet(
                &hotkey,
                &coldkey,
                netuid,
                tao_amount,
                limit_price,
                false,
            )
            .unwrap();
            ref_result = Some(alpha_out);
            ref_snap = Some(snapshot(netuid, coldkey, hotkey));
        });

        assert_eq!(opt_result, ref_result);
        assert_eq!(opt_snap, ref_snap);
    }
}

#[test]
fn order_swap_buy_alpha_ed_clamping_falls_back_to_tao_staked() {
    let netuid = NetUid::from(1);
    let coldkey = U256::from(11);
    let hotkey = U256::from(21);
    let tao_amount = TaoBalance::from(5 * RAO);
    let limit_price = TaoBalance::from(u64::MAX);
    let ed = ExistentialDeposit::get();
    let expected_tao_staked = tao_amount.saturating_sub(ed);
    assert!(expected_tao_staked < tao_amount);

    let mut opt_result = None;
    let mut opt_snap = None;
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        // Set coldkey balance to exactly `tao_amount` so ED preservation clamps transfer to `tao_amount - ED`.
        let _ = Balances::force_set_balance(RuntimeOrigin::root(), coldkey, tao_amount);
        assert_eq!(
            SubtensorModule::get_keep_alive_balance(&coldkey),
            expected_tao_staked
        );

        let alpha_out =
            SubtensorModule::buy_alpha(&coldkey, &hotkey, netuid, tao_amount, limit_price, false)
                .unwrap();
        assert_eq!(
            amm_swap_executed(),
            2,
            "ED clamping must fall back to executing the AMM swap on tao_staked"
        );
        assert_eq!(
            amm_swap_reused(),
            0,
            "ED clamping must never reuse the swap prepared for tao_amount"
        );
        opt_result = Some(alpha_out);
        opt_snap = Some(snapshot(netuid, coldkey, hotkey));
    });

    let mut ref_result = None;
    let mut ref_snap = None;
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        let _ = Balances::force_set_balance(RuntimeOrigin::root(), coldkey, tao_amount);

        let sim_order = GetAlphaForTao::<Test>::with_amount(tao_amount);
        let sim =
            <Test as Config>::SwapInterface::swap(netuid, sim_order, limit_price, false, true)
                .unwrap();
        assert!(sim.amount_paid_in.saturating_add(sim.fee_paid) >= tao_amount);
        let alpha_out = SubtensorModule::stake_into_subnet(
            &hotkey,
            &coldkey,
            netuid,
            tao_amount,
            limit_price,
            false,
        )
        .unwrap();
        assert_ne!(
            alpha_out, sim.amount_paid_out,
            "fixture must observe a distinct output for tao_staked < tao_amount"
        );
        ref_result = Some(alpha_out);
        ref_snap = Some(snapshot(netuid, coldkey, hotkey));
    });

    assert_eq!(opt_result, ref_result);
    assert_eq!(opt_snap, ref_snap);
}

#[test]
fn order_swap_sell_alpha_reuses_across_validation_and_execution() {
    let netuid = NetUid::from(1);
    let coldkey = U256::from(12);
    let hotkey = U256::from(22);
    let alpha_amount = AlphaBalance::from(5 * RAO);
    let min_price = <Test as Config>::SwapInterface::min_price::<TaoBalance>();

    for (validate, initialized, fee_rate, limit_kind, expected_executed, expected_reused) in [
        // When fee_rate == 0, no author fee swap runs: exactly 1 AMM swap (down from 3).
        (true, true, 0u16, "zero", 1u64, 2u64),
        // When fee_rate > 0 and block author is present, +1 separate swap settles the author fee
        // (2 total instead of 4 for validate=true, 2 total instead of 3 for validate=false).
        (true, true, 196, "zero", 2, 2),
        (true, true, 196, "min", 2, 2),
        (true, true, 196, "loose_floor", 2, 2),
        (true, false, 196, "zero", 2, 2),
        (false, true, 0, "zero", 1, 1),
        (false, true, 196, "zero", 2, 1),
        (false, false, 196, "loose_floor", 2, 1),
    ] {
        let mut opt_result = None;
        let mut opt_snap = None;
        new_test_ext(1).execute_with(|| {
            setup_dynamic_pool(
                netuid,
                coldkey,
                hotkey,
                100 * RAO,
                200 * RAO,
                fee_rate,
                initialized,
            );
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &coldkey,
                netuid,
                AlphaBalance::from(20 * RAO),
            );
            SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(20 * RAO));
            let spot = price_scaled(netuid);
            let limit_price = match limit_kind {
                "zero" => TaoBalance::ZERO,
                "min" => min_price,
                "loose_floor" => TaoBalance::from(spot / 2),
                _ => unreachable!(),
            };
            System::reset_events();
            reset_amm_swap_counters();

            let tao_out = SubtensorModule::sell_alpha(
                &coldkey,
                &hotkey,
                netuid,
                alpha_amount,
                limit_price,
                validate,
            )
            .unwrap();
            assert_eq!(amm_swap_executed(), expected_executed);
            assert_eq!(amm_swap_reused(), expected_reused);
            opt_result = Some(tao_out);
            opt_snap = Some(snapshot(netuid, coldkey, hotkey));
        });

        let mut ref_result = None;
        let mut ref_snap = None;
        new_test_ext(1).execute_with(|| {
            setup_dynamic_pool(
                netuid,
                coldkey,
                hotkey,
                100 * RAO,
                200 * RAO,
                fee_rate,
                initialized,
            );
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &coldkey,
                netuid,
                AlphaBalance::from(20 * RAO),
            );
            SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(20 * RAO));
            let spot = price_scaled(netuid);
            let limit_price = match limit_kind {
                "zero" => TaoBalance::ZERO,
                "min" => min_price,
                "loose_floor" => TaoBalance::from(spot / 2),
                _ => unreachable!(),
            };
            System::reset_events();

            if validate {
                SubtensorModule::validate_remove_stake(
                    &coldkey,
                    &hotkey,
                    netuid,
                    alpha_amount,
                    alpha_amount,
                    false,
                )
                .unwrap();
            }
            let sim_order = GetTaoForAlpha::<Test>::with_amount(alpha_amount);
            let sim =
                <Test as Config>::SwapInterface::swap(netuid, sim_order, limit_price, false, true)
                    .unwrap();
            assert!(sim.amount_paid_in.saturating_add(sim.fee_paid) >= alpha_amount);
            let tao_out = SubtensorModule::unstake_from_subnet(
                &hotkey,
                &coldkey,
                &coldkey,
                netuid,
                alpha_amount,
                limit_price,
                false,
                true,
            )
            .unwrap();
            ref_result = Some(tao_out);
            ref_snap = Some(snapshot(netuid, coldkey, hotkey));
        });

        assert_eq!(opt_result, ref_result);
        assert_eq!(opt_snap, ref_snap);
    }
}

#[test]
fn order_swap_sell_alpha_error_precedence_and_min_price_clamp_fallback() {
    let netuid = NetUid::from(1);
    let coldkey = U256::from(13);
    let hotkey = U256::from(23);

    // Tight floor below spot -> SlippageTooHigh after falling back from validation sim.
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, false);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(20 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(20 * RAO));
        let spot = price_scaled(netuid);
        assert_noop!(
            SubtensorModule::sell_alpha(
                &coldkey,
                &hotkey,
                netuid,
                AlphaBalance::from(10 * RAO),
                TaoBalance::from(spot - 1),
                true,
            ),
            Error::<Test>::SlippageTooHigh
        );
        assert_eq!(amm_swap_executed(), 2);
        assert!(!pallet_subtensor_swap::PalSwapInitialized::<Test>::get(
            netuid
        ));
    });

    // Floor above spot -> swap pallet's PriceLimitExceeded preserved verbatim.
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(20 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(20 * RAO));
        let spot = price_scaled(netuid);
        assert_noop!(
            SubtensorModule::sell_alpha(
                &coldkey,
                &hotkey,
                netuid,
                AlphaBalance::from(5 * RAO),
                TaoBalance::from(spot + 100),
                true,
            ),
            pallet_subtensor_swap::Error::<Test>::PriceLimitExceeded
        );
        assert_eq!(amm_swap_executed(), 2);
    });

    // When min_price (1_000) clamps the validation sim while caller passed limit_price = 0,
    // sell_alpha must fall back to prepare_swap(..., 0, false) and reuse THAT (2 total, not 3).
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 10_000, 50_000_000, 0, true);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(100_000_000),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(100_000_000));
        let min_price = <Test as Config>::SwapInterface::min_price::<TaoBalance>();
        let spot = price_scaled(netuid);
        // Pick reserves where spot > min_price (1_000), yet selling alpha drives target_price < min_price.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(10 * RAO));
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(5_000_000 * RAO));
        let low_spot = price_scaled(netuid);
        assert!(
            low_spot > min_price.to_u64(),
            "low_spot={low_spot}, spot={spot}"
        );
        let alpha_amount = AlphaBalance::from(10_000_000 * RAO);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            alpha_amount,
        );
        SubnetAlphaOut::<Test>::insert(netuid, alpha_amount);
        let probe = SubtensorModule::prepare_swap_for_test(netuid, alpha_amount, min_price);
        assert!(
            probe.full_fill_target_price.is_none(),
            "expected min_price to clamp the validation sim"
        );
        reset_amm_swap_counters();

        let err = SubtensorModule::sell_alpha(
            &coldkey,
            &hotkey,
            netuid,
            alpha_amount,
            TaoBalance::ZERO,
            true,
        );
        // Even if the zero-floor swap succeeds or hits SlippageTooHigh, it must run exactly 2 AMM swaps (not 3).
        assert_eq!(amm_swap_executed(), 2);
        if err.is_ok() {
            assert_eq!(amm_swap_reused(), 1);
        }
    });
}

impl<T: Config> Pallet<T> {
    fn prepare_swap_for_test(
        netuid: NetUid,
        alpha_amount: AlphaBalance,
        price_limit: TaoBalance,
    ) -> subtensor_swap_interface::PreparedSwap<AlphaBalance, TaoBalance> {
        let order = GetTaoForAlpha::<T>::with_amount(alpha_amount);
        T::SwapInterface::prepare_swap(netuid, order, price_limit, false).unwrap()
    }
}

#[test]
fn direct_staking_paths_reuse_prepared_swap_with_exact_parity() {
    let netuid = NetUid::from(1);
    let dest_netuid = NetUid::from(2);
    let coldkey = U256::from(14);
    let dest_coldkey = U256::from(15);
    let hotkey = U256::from(24);
    let dest_hotkey = U256::from(25);

    // do_add_stake: 1 AMM swap for main amount, reused in stake_into_subnet.
    let mut opt_add = None;
    let mut ref_add = None;
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        add_balance_to_coldkey_account(&coldkey, TaoBalance::from(20 * RAO));
        assert_ok!(SubtensorModule::do_add_stake(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            TaoBalance::from(5 * RAO),
        ));
        assert_eq!(amm_swap_executed(), 1);
        assert_eq!(amm_swap_reused(), 1);
        opt_add = Some(snapshot(netuid, coldkey, hotkey));
    });
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        add_balance_to_coldkey_account(&coldkey, TaoBalance::from(20 * RAO));
        assert_ok!(SubtensorModule::validate_add_stake(
            &coldkey,
            &hotkey,
            netuid,
            TaoBalance::from(5 * RAO),
            TaoBalance::from(5 * RAO),
            false,
        ));
        assert_ok!(SubtensorModule::stake_into_subnet(
            &hotkey,
            &coldkey,
            netuid,
            TaoBalance::from(5 * RAO),
            <Test as Config>::SwapInterface::max_price(),
            false,
        ));
        ref_add = Some(snapshot(netuid, coldkey, hotkey));
    });
    assert_eq!(opt_add, ref_add);

    // do_remove_stake: 1 AMM swap for main sale (+1 separate swap for author fee when fee_rate > 0),
    // reused in unstake_from_subnet.
    let mut opt_rem = None;
    let mut ref_rem = None;
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(20 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(20 * RAO));
        System::reset_events();
        reset_amm_swap_counters();
        assert_ok!(SubtensorModule::do_remove_stake(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            AlphaBalance::from(5 * RAO),
        ));
        assert_eq!(amm_swap_executed(), 2);
        assert_eq!(amm_swap_reused(), 1);
        opt_rem = Some(snapshot(netuid, coldkey, hotkey));
    });
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(20 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(20 * RAO));
        System::reset_events();
        assert_ok!(SubtensorModule::validate_remove_stake(
            &coldkey,
            &hotkey,
            netuid,
            AlphaBalance::from(5 * RAO),
            AlphaBalance::from(5 * RAO),
            false,
        ));
        assert_ok!(SubtensorModule::unstake_from_subnet(
            &hotkey,
            &coldkey,
            &coldkey,
            netuid,
            AlphaBalance::from(5 * RAO),
            <Test as Config>::SwapInterface::min_price(),
            false,
            true,
        ));
        ref_rem = Some(snapshot(netuid, coldkey, hotkey));
    });
    assert_eq!(opt_rem, ref_rem);

    // do_move_stake across two dynamic subnets: 1 origin AMM swap + 1 author-fee swap + 1 dest AMM swap (3 total, not 4).
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        setup_dynamic_pool(
            dest_netuid,
            dest_coldkey,
            dest_hotkey,
            100 * RAO,
            200 * RAO,
            196,
            true,
        );
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(20 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(20 * RAO));
        reset_amm_swap_counters();

        assert_ok!(SubtensorModule::do_move_stake(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            dest_hotkey,
            netuid,
            dest_netuid,
            AlphaBalance::from(5 * RAO),
        ));
        assert_eq!(amm_swap_executed(), 3);
        assert_eq!(amm_swap_reused(), 1);
    });

    // do_swap_stake and do_transfer_stake also reuse the origin swap (1 origin + 1 author fee + 1 dest = 3).
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        setup_dynamic_pool(
            dest_netuid,
            dest_coldkey,
            dest_hotkey,
            100 * RAO,
            200 * RAO,
            196,
            true,
        );
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(20 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(20 * RAO));
        reset_amm_swap_counters();

        assert_ok!(SubtensorModule::do_swap_stake(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            dest_netuid,
            AlphaBalance::from(5 * RAO),
        ));
        assert_eq!(amm_swap_executed(), 3);
        assert_eq!(amm_swap_reused(), 1);

        reset_amm_swap_counters();
        assert_ok!(SubtensorModule::do_transfer_stake(
            RuntimeOrigin::signed(coldkey),
            dest_coldkey,
            hotkey,
            netuid,
            dest_netuid,
            AlphaBalance::from(5 * RAO),
        ));
        assert_eq!(amm_swap_executed(), 3);
        assert_eq!(amm_swap_reused(), 1);
    });

    // do_remove_stake_limit partial fill (possible_alpha < alpha_unstaked) must NOT reuse
    // (1 validation + 1 live sale + 1 author-fee swap = 3, reused = 0).
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(50 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(50 * RAO));
        let spot = price_scaled(netuid);
        let partial_limit = TaoBalance::from(spot * 95 / 100);
        reset_amm_swap_counters();

        assert_ok!(SubtensorModule::do_remove_stake_limit(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            AlphaBalance::from(30 * RAO),
            partial_limit,
            true,
        ));
        assert_eq!(amm_swap_executed(), 3);
        assert_eq!(amm_swap_reused(), 0);
    });

    // do_unstake_all reuses the validation swap for every dynamic leg
    // (per leg: 1 sale + 1 author-fee swap = 2, reused = 1).
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        setup_dynamic_pool(
            dest_netuid,
            dest_coldkey,
            dest_hotkey,
            100 * RAO,
            200 * RAO,
            196,
            true,
        );
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            netuid,
            AlphaBalance::from(10 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(10 * RAO));
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            dest_netuid,
            AlphaBalance::from(10 * RAO),
        );
        SubnetAlphaOut::<Test>::insert(dest_netuid, AlphaBalance::from(10 * RAO));
        reset_amm_swap_counters();

        assert_ok!(SubtensorModule::do_unstake_all(
            RuntimeOrigin::signed(coldkey),
            hotkey,
        ));
        assert_eq!(amm_swap_executed(), 4);
        assert_eq!(amm_swap_reused(), 2);
    });

    // do_add_stake_limit (loose ceiling): reuses prepared swap; partial/tight ceiling matches bit-for-bit.
    let mut opt_add_limit = None;
    let mut ref_add_limit = None;
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        add_balance_to_coldkey_account(&coldkey, TaoBalance::from(20 * RAO));
        let limit = TaoBalance::from(price_scaled(netuid) * 2);
        reset_amm_swap_counters();
        assert_ok!(SubtensorModule::do_add_stake_limit(
            RuntimeOrigin::signed(coldkey),
            hotkey,
            netuid,
            TaoBalance::from(5 * RAO),
            limit,
            false,
        ));
        assert_eq!(amm_swap_executed(), 1);
        assert_eq!(amm_swap_reused(), 1);
        opt_add_limit = Some(snapshot(netuid, coldkey, hotkey));
    });
    new_test_ext(1).execute_with(|| {
        setup_dynamic_pool(netuid, coldkey, hotkey, 100 * RAO, 200 * RAO, 196, true);
        add_balance_to_coldkey_account(&coldkey, TaoBalance::from(20 * RAO));
        let limit = TaoBalance::from(price_scaled(netuid) * 2);
        assert_ok!(SubtensorModule::validate_add_stake(
            &coldkey,
            &hotkey,
            netuid,
            TaoBalance::from(5 * RAO),
            TaoBalance::from(SubtensorModule::get_max_amount_add(netuid, limit).unwrap()),
            false,
        ));
        assert_ok!(SubtensorModule::stake_into_subnet(
            &hotkey,
            &coldkey,
            netuid,
            TaoBalance::from(5 * RAO),
            limit,
            false,
        ));
        ref_add_limit = Some(snapshot(netuid, coldkey, hotkey));
    });
    assert_eq!(opt_add_limit, ref_add_limit);
}
