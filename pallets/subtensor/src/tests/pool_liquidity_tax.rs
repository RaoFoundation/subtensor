//! Pool liquidity tax: per-block matched burn of SubnetTAO and SubnetAlphaIn.

#![allow(clippy::arithmetic_side_effects)]

use frame_support::{
    assert_noop, assert_ok,
    weights::{Weight, WeightMeter},
};
use sp_core::U256;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::mock::*;
use crate::{
    Error, Event, LastEpochBlock, NetworkImmunityPeriod, NetworksAdded, PendingPoolLiquidityTax,
    PoolLiquidityTaxBps, SubnetAlphaIn, SubnetAlphaOut, SubnetLimit, SubnetMechanism,
    SubnetMovingPrice, SubnetTAO, SubtokenEnabled, Tempo, TotalIssuance, TotalStake,
    TotalTaoBurned,
    coinbase::pool_liquidity_tax::{
        DEFAULT_POOL_LIQUIDITY_TAX_BPS, POOL_LIQUIDITY_TAX_FLOOR, matched_burns,
    },
    staking::lending::BLOCKS_PER_YEAR,
};

/// Explicit rate used by tax-math tests (18%/yr). The chain default is 0 (off).
const TAX_MATH_BPS: u16 = 1_800;

fn fund_pool(netuid: NetUid, tao: u64, alpha: u64) {
    NetworksAdded::<Test>::insert(netuid, true);
    SubnetMechanism::<Test>::insert(netuid, 1u16);
    SubtokenEnabled::<Test>::insert(netuid, true);
    SubnetTAO::<Test>::insert(netuid, TaoBalance::from(tao));
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha));
    SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(1_000_000_000_000u64));
    let Some(account) = SubtensorModule::get_subnet_account_id(netuid) else {
        panic!("subnet account missing for {netuid:?}");
    };
    add_balance_to_coldkey_account(&account, TaoBalance::from(tao + 1_000_000));
    TotalStake::<Test>::mutate(|t| *t = t.saturating_add(TaoBalance::from(tao)));
    TotalIssuance::<Test>::mutate(|t| *t = t.saturating_add(TaoBalance::from(tao)));
}

fn spot(netuid: NetUid) -> U64F64 {
    let tao = SubnetTAO::<Test>::get(netuid).to_u64();
    let alpha = SubnetAlphaIn::<Test>::get(netuid).to_u64();
    U64F64::from_num(tao) / U64F64::from_num(alpha)
}

fn pool_tax_events() -> Vec<(NetUid, TaoBalance, AlphaBalance)> {
    System::events()
        .into_iter()
        .filter_map(|record| match record.event {
            RuntimeEvent::SubtensorModule(Event::PoolLiquidityTaxed {
                netuid,
                tao_burned,
                alpha_burned,
            }) => Some((netuid, tao_burned, alpha_burned)),
            _ => None,
        })
        .collect()
}

#[test]
fn default_rate_is_zero_and_burns_nothing() {
    assert_eq!(DEFAULT_POOL_LIQUIDITY_TAX_BPS, 0);
    new_test_ext(1).execute_with(|| {
        // Clearing storage restores the chain ValueQuery default.
        PoolLiquidityTaxBps::<Test>::kill();
        assert_eq!(SubtensorModule::get_pool_liquidity_tax_bps(), 0);

        let netuid = NetUid::from(1);
        let tao0 = 50_000 * 1_000_000_000u64;
        let alpha0 = 500_000 * 1_000_000_000u64;
        fund_pool(netuid, tao0, alpha0);
        SubtensorModule::apply_pool_liquidity_tax();
        assert_eq!(SubnetTAO::<Test>::get(netuid).to_u64(), tao0);
        assert_eq!(SubnetAlphaIn::<Test>::get(netuid).to_u64(), alpha0);
    });
}

#[test]
fn root_can_set_the_rate() {
    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(900));
        assert_eq!(SubtensorModule::get_pool_liquidity_tax_bps(), 900);
        assert_noop!(
            SubtensorModule::set_pool_liquidity_tax_bps(5_001),
            Error::<Test>::InvalidPoolLiquidityTaxBps
        );
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(5_000));
        assert_eq!(SubtensorModule::get_pool_liquidity_tax_bps(), 5_000);
    });
}

#[test]
fn one_block_keeps_the_price_and_burns_issuance() {
    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));
        let netuid = NetUid::from(1);
        let tao0 = 50_000 * 1_000_000_000u64;
        let alpha0 = 500_000 * 1_000_000_000u64;
        fund_pool(netuid, tao0, alpha0);
        // Root pool: must stay untouched.
        NetworksAdded::<Test>::insert(NetUid::ROOT, true);
        SubnetTAO::<Test>::insert(NetUid::ROOT, TaoBalance::from(tao0));
        SubnetAlphaIn::<Test>::insert(NetUid::ROOT, AlphaBalance::from(alpha0));

        let price0 = spot(netuid);
        let issuance0 = TotalIssuance::<Test>::get();
        let stake0 = TotalStake::<Test>::get();
        let alpha_out0 = SubnetAlphaOut::<Test>::get(netuid);
        let root_tao0 = SubnetTAO::<Test>::get(NetUid::ROOT);

        let weight = SubtensorModule::apply_pool_liquidity_tax();
        assert!(weight.ref_time() > 0);

        let tao1 = SubnetTAO::<Test>::get(netuid).to_u64();
        let alpha1 = SubnetAlphaIn::<Test>::get(netuid).to_u64();
        assert!(tao1 < tao0 && alpha1 < alpha0);
        assert_eq!(spot(netuid), price0);
        assert!(tao1 >= POOL_LIQUIDITY_TAX_FLOOR);
        assert!(alpha1 >= POOL_LIQUIDITY_TAX_FLOOR);

        let burned_tao = tao0 - tao1;
        let burned_alpha = alpha0 - alpha1;
        // Default Burn mode: Subtensor TI stays; Balances drop is tracked in TotalTaoBurned.
        assert_eq!(TotalIssuance::<Test>::get(), issuance0);
        assert_eq!(TotalTaoBurned::<Test>::get(), TaoBalance::from(burned_tao));
        assert_eq!(
            TotalStake::<Test>::get(),
            stake0.saturating_sub(TaoBalance::from(burned_tao))
        );
        // Alpha issuance falls by the recycled amount (Out was bumped then recycled).
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid),
            alpha_out0 // net zero on Out after recycle
        );
        let _ = burned_alpha;
        assert_eq!(SubnetTAO::<Test>::get(NetUid::ROOT), root_tao0);

        // No per-block PoolLiquidityTaxed event is emitted; totals accumulate in storage.
        assert!(pool_tax_events().is_empty());
        assert_eq!(
            PendingPoolLiquidityTax::<Test>::get(netuid),
            Some((
                TaoBalance::from(burned_tao),
                AlphaBalance::from(burned_alpha)
            ))
        );
        assert!(PendingPoolLiquidityTax::<Test>::get(NetUid::ROOT).is_none());
    });
}

#[test]
fn zero_rate_burns_nothing() {
    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        let tao0 = 50_000 * 1_000_000_000u64;
        let alpha0 = 500_000 * 1_000_000_000u64;
        fund_pool(netuid, tao0, alpha0);
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(0));
        SubtensorModule::apply_pool_liquidity_tax();
        assert_eq!(SubnetTAO::<Test>::get(netuid).to_u64(), tao0);
        assert_eq!(SubnetAlphaIn::<Test>::get(netuid).to_u64(), alpha0);
    });
}

#[test]
fn floor_stops_the_tax() {
    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));
        let netuid = NetUid::from(1);
        fund_pool(netuid, POOL_LIQUIDITY_TAX_FLOOR, POOL_LIQUIDITY_TAX_FLOOR);
        SubtensorModule::apply_pool_liquidity_tax();
        assert_eq!(
            SubnetTAO::<Test>::get(netuid).to_u64(),
            POOL_LIQUIDITY_TAX_FLOOR
        );
        assert_eq!(
            SubnetAlphaIn::<Test>::get(netuid).to_u64(),
            POOL_LIQUIDITY_TAX_FLOOR
        );
    });
}

#[test]
fn matched_burns_keep_cross_multiply_equal() {
    let tao = 50_000_000_000_000u64;
    let alpha = 500_000_000_000_000u64;
    let f = SubtensorModule::pool_liquidity_tax_fraction_q64(TAX_MATH_BPS);
    // Call without ext: pure math.
    let (bt, ba) = matched_burns(tao, alpha, f, POOL_LIQUIDITY_TAX_FLOOR);
    assert!(bt > 0 && ba > 0);
    assert_eq!(
        sp_core::U256::from(tao) * sp_core::U256::from(ba),
        sp_core::U256::from(alpha) * sp_core::U256::from(bt)
    );
}

#[test]
fn yearly_compound_is_near_eighteen_percent() {
    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        // Large pool so floor and integer dust are negligible over a year of
        // simulated steps (we apply the burn math directly, not 2.6M block hooks).
        let tao0 = 1_000_000 * 1_000_000_000u64;
        let alpha0 = 10_000_000 * 1_000_000_000u64;
        fund_pool(netuid, tao0, alpha0);
        let f = SubtensorModule::pool_liquidity_tax_fraction_q64(TAX_MATH_BPS);
        let mut tao = tao0;
        let mut alpha = alpha0;
        let year = BLOCKS_PER_YEAR as u64;
        for _ in 0..year {
            let (bt, ba) = matched_burns(tao, alpha, f, POOL_LIQUIDITY_TAX_FLOOR);
            if bt == 0 {
                break;
            }
            tao -= bt;
            alpha -= ba;
        }
        let kept = tao as f64 / tao0 as f64;
        // Target keep = 0.82; allow ±1.5% absolute for series + integer rounding.
        assert!(
            (kept - 0.82).abs() < 0.015,
            "kept fraction {kept} not near 0.82 after one year"
        );
        assert_eq!(
            sp_core::U256::from(tao0) * sp_core::U256::from(alpha),
            sp_core::U256::from(alpha0) * sp_core::U256::from(tao)
        );
    });
}

fn setup_taxed_subnet(hotkey: U256, coldkey: U256, tempo: u16, tao: u64, alpha: u64) -> NetUid {
    let netuid = add_dynamic_network(&hotkey, &coldkey);
    Tempo::<Test>::insert(netuid, tempo);
    LastEpochBlock::<Test>::insert(netuid, 0);
    let old_tao = SubnetTAO::<Test>::get(netuid);
    let new_tao = TaoBalance::from(tao);
    SubnetTAO::<Test>::insert(netuid, new_tao);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha));
    SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(1_000_000_000_000u64));
    let _ = SubtensorModule::mint_alpha(netuid, AlphaBalance::from(alpha));
    let Some(account) = SubtensorModule::get_subnet_account_id(netuid) else {
        panic!("subnet account missing for {netuid:?}");
    };
    add_balance_to_coldkey_account(
        &account,
        new_tao.saturating_add(TaoBalance::from(1_000_000)),
    );
    TotalStake::<Test>::mutate(|t| {
        *t = t.saturating_sub(old_tao).saturating_add(new_tao);
    });
    TotalIssuance::<Test>::mutate(|t| {
        *t = t.saturating_sub(old_tao).saturating_add(new_tao);
    });
    netuid
}

#[test]
fn non_epoch_blocks_accumulate_without_emitting_events() {
    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));
        let netuid = setup_taxed_subnet(
            U256::from(101),
            U256::from(102),
            10,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        // Disable block emission injections so reserve drops directly reflect tax removals.
        SubtokenEnabled::<Test>::insert(netuid, false);
        System::reset_events();

        let mut expected_tao = 0u64;
        let mut expected_alpha = 0u64;
        for block in 1..=5u64 {
            System::set_block_number(block);
            let tao_before = SubnetTAO::<Test>::get(netuid).to_u64();
            let alpha_before = SubnetAlphaIn::<Test>::get(netuid).to_u64();
            let total_burned_before = TotalTaoBurned::<Test>::get().to_u64();
            let stake_before = TotalStake::<Test>::get().to_u64();
            let alpha_issuance_before =
                pallet_alpha_assets::TotalAlphaIssuance::<Test>::get(netuid).to_u64();
            let alpha_recycled_before =
                pallet_alpha_assets::AlphaRecycled::<Test>::get(netuid).to_u64();
            let unspent_block_emission = SubtensorModule::calculate_block_emission()
                .map(|t| t.to_u64())
                .unwrap_or(0);

            assert_ok!(SubtensorModule::block_step());

            let tao_after = SubnetTAO::<Test>::get(netuid).to_u64();
            let alpha_after = SubnetAlphaIn::<Test>::get(netuid).to_u64();
            let step_tao = tao_before - tao_after;
            let step_alpha = alpha_before - alpha_after;
            assert!(step_tao > 0 && step_alpha > 0);
            assert_eq!(
                TotalTaoBurned::<Test>::get().to_u64() - total_burned_before,
                unspent_block_emission + step_tao
            );
            assert_eq!(stake_before - TotalStake::<Test>::get().to_u64(), step_tao);
            assert_eq!(
                alpha_issuance_before
                    - pallet_alpha_assets::TotalAlphaIssuance::<Test>::get(netuid).to_u64(),
                step_alpha
            );
            assert_eq!(
                pallet_alpha_assets::AlphaRecycled::<Test>::get(netuid).to_u64()
                    - alpha_recycled_before,
                step_alpha
            );

            expected_tao += step_tao;
            expected_alpha += step_alpha;
            assert!(pool_tax_events().is_empty());
            assert_eq!(
                PendingPoolLiquidityTax::<Test>::get(netuid),
                Some((
                    TaoBalance::from(expected_tao),
                    AlphaBalance::from(expected_alpha),
                ))
            );
        }
    });
}

#[test]
fn epoch_emits_single_summary_event_and_clears_storage() {
    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));
        let sn1 = setup_taxed_subnet(
            U256::from(201),
            U256::from(202),
            5,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        let sn2 = setup_taxed_subnet(
            U256::from(203),
            U256::from(204),
            12,
            60_000 * 1_000_000_000u64,
            600_000 * 1_000_000_000u64,
        );
        System::reset_events();

        let mut acc1_tao = 0u64;
        let mut acc1_alpha = 0u64;
        let mut acc2_tao = 0u64;
        let mut acc2_alpha = 0u64;
        for block in 1..=4u64 {
            System::set_block_number(block);
            let t1_0 = SubnetTAO::<Test>::get(sn1).to_u64();
            let a1_0 = SubnetAlphaIn::<Test>::get(sn1).to_u64();
            let t2_0 = SubnetTAO::<Test>::get(sn2).to_u64();
            let a2_0 = SubnetAlphaIn::<Test>::get(sn2).to_u64();
            SubtensorModule::apply_pool_liquidity_tax();
            acc1_tao += t1_0 - SubnetTAO::<Test>::get(sn1).to_u64();
            acc1_alpha += a1_0 - SubnetAlphaIn::<Test>::get(sn1).to_u64();
            acc2_tao += t2_0 - SubnetTAO::<Test>::get(sn2).to_u64();
            acc2_alpha += a2_0 - SubnetAlphaIn::<Test>::get(sn2).to_u64();
        }
        assert!(pool_tax_events().is_empty());

        // Block 5: sn1 epoch runs (tempo = 5), sn2 epoch does not (tempo = 12).
        System::set_block_number(5);
        SubtensorModule::run_coinbase(SubtensorModule::mint_tao(TaoBalance::ZERO));

        assert_eq!(
            pool_tax_events(),
            vec![(
                sn1,
                TaoBalance::from(acc1_tao),
                AlphaBalance::from(acc1_alpha),
            )]
        );
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(sn1));
        assert_eq!(
            PendingPoolLiquidityTax::<Test>::get(sn2),
            Some((TaoBalance::from(acc2_tao), AlphaBalance::from(acc2_alpha)))
        );

        // Also verify full block_step cadence: accumulate on epoch block, flush on next epoch.
        System::reset_events();
        let t1_before_block5_tax = SubnetTAO::<Test>::get(sn1).to_u64();
        let a1_before_block5_tax = SubnetAlphaIn::<Test>::get(sn1).to_u64();
        SubtensorModule::apply_pool_liquidity_tax();
        let mut epoch2_tao = t1_before_block5_tax - SubnetTAO::<Test>::get(sn1).to_u64();
        let mut epoch2_alpha = a1_before_block5_tax - SubnetAlphaIn::<Test>::get(sn1).to_u64();
        // Disable emission injections so only tax alters reserves during blocks 6..=9.
        SubtokenEnabled::<Test>::insert(sn1, false);
        for block in 6..=9u64 {
            System::set_block_number(block);
            let t0 = SubnetTAO::<Test>::get(sn1).to_u64();
            let a0 = SubnetAlphaIn::<Test>::get(sn1).to_u64();
            assert_ok!(SubtensorModule::block_step());
            epoch2_tao += t0 - SubnetTAO::<Test>::get(sn1).to_u64();
            epoch2_alpha += a0 - SubnetAlphaIn::<Test>::get(sn1).to_u64();
            assert!(pool_tax_events().is_empty());
        }
        System::set_block_number(10);
        // On block 10, coinbase flushes epoch 2's sum (blocks 5..=9) before block 10's tax runs.
        assert_ok!(SubtensorModule::block_step());
        assert_eq!(
            pool_tax_events(),
            vec![(
                sn1,
                TaoBalance::from(epoch2_tao),
                AlphaBalance::from(epoch2_alpha),
            )]
        );
    });
}

#[test]
fn dissolution_and_pruning_flush_and_clear_pending_tax() {
    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));

        // 1. Direct dissolution via do_dissolve_network flushes once and clears storage.
        let sn_dissolve = setup_taxed_subnet(
            U256::from(301),
            U256::from(302),
            100,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        let tao0 = SubnetTAO::<Test>::get(sn_dissolve).to_u64();
        let alpha0 = SubnetAlphaIn::<Test>::get(sn_dissolve).to_u64();
        SubtensorModule::apply_pool_liquidity_tax();
        SubtensorModule::apply_pool_liquidity_tax();
        let burned_tao = tao0 - SubnetTAO::<Test>::get(sn_dissolve).to_u64();
        let burned_alpha = alpha0 - SubnetAlphaIn::<Test>::get(sn_dissolve).to_u64();
        assert!(PendingPoolLiquidityTax::<Test>::contains_key(sn_dissolve));

        System::reset_events();
        assert_ok!(SubtensorModule::do_dissolve_network(sn_dissolve));
        assert_eq!(
            pool_tax_events(),
            vec![(
                sn_dissolve,
                TaoBalance::from(burned_tao),
                AlphaBalance::from(burned_alpha),
            )]
        );
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(sn_dissolve));
        // NetworkRemoved remains the final event emitted by do_dissolve_network.
        System::assert_last_event(Event::NetworkRemoved(sn_dissolve).into());

        // Subsequent on_idle cleanup must not emit a duplicate PoolLiquidityTaxed event.
        System::reset_events();
        run_block_idle();
        assert!(pool_tax_events().is_empty());
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(sn_dissolve));

        // 2. Direct remove_network_parameters fallback also flushes and clears storage.
        let sn_param_cleanup = setup_taxed_subnet(
            U256::from(303),
            U256::from(304),
            100,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        let fallback_tao = TaoBalance::from(123_456u64);
        let fallback_alpha = AlphaBalance::from(654_321u64);
        PendingPoolLiquidityTax::<Test>::insert(sn_param_cleanup, (fallback_tao, fallback_alpha));
        System::reset_events();
        let mut meter = WeightMeter::with_limit(Weight::from_parts(u64::MAX, u64::MAX));
        assert!(SubtensorModule::remove_network_parameters(
            sn_param_cleanup,
            &mut meter
        ));
        assert_eq!(
            pool_tax_events(),
            vec![(sn_param_cleanup, fallback_tao, fallback_alpha)]
        );
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(
            sn_param_cleanup
        ));

        // 3. Extrinsic path (root_dissolve_network) also flushes and clears pending tax.
        let sn_extrinsic = setup_taxed_subnet(
            U256::from(305),
            U256::from(306),
            100,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        let tao_e0 = SubnetTAO::<Test>::get(sn_extrinsic).to_u64();
        let alpha_e0 = SubnetAlphaIn::<Test>::get(sn_extrinsic).to_u64();
        SubtensorModule::apply_pool_liquidity_tax();
        let burned_e_tao = tao_e0 - SubnetTAO::<Test>::get(sn_extrinsic).to_u64();
        let burned_e_alpha = alpha_e0 - SubnetAlphaIn::<Test>::get(sn_extrinsic).to_u64();
        System::reset_events();
        assert_ok!(SubtensorModule::root_dissolve_network(
            RuntimeOrigin::root(),
            sn_extrinsic
        ));
        assert_eq!(
            pool_tax_events(),
            vec![(
                sn_extrinsic,
                TaoBalance::from(burned_e_tao),
                AlphaBalance::from(burned_e_alpha),
            )]
        );
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(sn_extrinsic));
    });
}

#[test]
fn pruning_during_register_network_flushes_and_reuse_starts_clean() {
    new_test_ext(1).execute_with(|| {
        NetworkImmunityPeriod::<Test>::put(0);
        SubnetLimit::<Test>::put(1u16);
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));

        let pruned = setup_taxed_subnet(
            U256::from(401),
            U256::from(402),
            100,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        SubnetMovingPrice::<Test>::insert(pruned, substrate_fixed::types::I96F32::from_num(1));

        let tao0 = SubnetTAO::<Test>::get(pruned).to_u64();
        let alpha0 = SubnetAlphaIn::<Test>::get(pruned).to_u64();
        SubtensorModule::apply_pool_liquidity_tax();
        let burned_tao = tao0 - SubnetTAO::<Test>::get(pruned).to_u64();
        let burned_alpha = alpha0 - SubnetAlphaIn::<Test>::get(pruned).to_u64();
        assert!(PendingPoolLiquidityTax::<Test>::contains_key(pruned));

        let new_cold = U256::from(403);
        let new_hot = U256::from(404);
        let lock_cost = SubtensorModule::get_network_lock_cost();
        add_balance_to_coldkey_account(&new_cold, lock_cost.saturating_mul(2.into()));
        TotalIssuance::<Test>::mutate(|t| *t = t.saturating_add(lock_cost));

        System::reset_events();
        assert_ok!(SubtensorModule::do_register_network(
            RuntimeOrigin::signed(new_cold),
            &new_hot,
            1,
            None,
        ));
        assert_eq!(
            pool_tax_events(),
            vec![(
                pruned,
                TaoBalance::from(burned_tao),
                AlphaBalance::from(burned_alpha),
            )]
        );
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(pruned));

        // Finish dissolution cleanup and queued registration; reused netuid starts clean.
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(0));
        run_block_idle();
        run_network_registration_queue();
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(pruned));
    });
}

#[test]
fn zero_rate_still_flushes_pending_tax_on_next_epoch() {
    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));
        let netuid = setup_taxed_subnet(
            U256::from(501),
            U256::from(502),
            10,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        let tao0 = SubnetTAO::<Test>::get(netuid).to_u64();
        let alpha0 = SubnetAlphaIn::<Test>::get(netuid).to_u64();
        SubtensorModule::apply_pool_liquidity_tax();
        SubtensorModule::apply_pool_liquidity_tax();
        let accumulated_tao = tao0 - SubnetTAO::<Test>::get(netuid).to_u64();
        let accumulated_alpha = alpha0 - SubnetAlphaIn::<Test>::get(netuid).to_u64();

        // Disable the pool liquidity tax before the epoch fires.
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(0));
        System::reset_events();

        // Non-epoch block while bps == 0: nothing removed, nothing emitted, pending preserved.
        System::set_block_number(5);
        assert_ok!(SubtensorModule::block_step());
        assert!(pool_tax_events().is_empty());
        assert_eq!(
            PendingPoolLiquidityTax::<Test>::get(netuid),
            Some((
                TaoBalance::from(accumulated_tao),
                AlphaBalance::from(accumulated_alpha),
            ))
        );

        // Epoch block while bps == 0: still flushes and clears the pre-disable totals.
        System::set_block_number(10);
        assert_ok!(SubtensorModule::block_step());
        assert_eq!(
            pool_tax_events(),
            vec![(
                netuid,
                TaoBalance::from(accumulated_tao),
                AlphaBalance::from(accumulated_alpha),
            )]
        );
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(netuid));
    });
}

#[test]
fn zero_accumulation_epochs_emit_no_event() {
    new_test_ext(1).execute_with(|| {
        let netuid = setup_taxed_subnet(
            U256::from(601),
            U256::from(602),
            10,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        System::reset_events();

        // 1. No pending entry at epoch.
        System::set_block_number(10);
        assert_ok!(SubtensorModule::block_step());
        assert!(pool_tax_events().is_empty());
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(netuid));

        // 2. Explicit zero entry is cleared without emitting an event.
        PendingPoolLiquidityTax::<Test>::insert(netuid, (TaoBalance::ZERO, AlphaBalance::ZERO));
        System::set_block_number(20);
        assert_ok!(SubtensorModule::block_step());
        assert!(pool_tax_events().is_empty());
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(netuid));

        // 3. Dissolution with zero entry also emits no PoolLiquidityTaxed event and clears it.
        PendingPoolLiquidityTax::<Test>::insert(netuid, (TaoBalance::ZERO, AlphaBalance::ZERO));
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert!(pool_tax_events().is_empty());
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(netuid));
    });
}

#[test]
fn epoch_deferred_preserves_pending_tax_until_run() {
    new_test_ext(1).execute_with(|| {
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));
        let netuid = setup_taxed_subnet(
            U256::from(701),
            U256::from(702),
            10,
            50_000 * 1_000_000_000u64,
            500_000 * 1_000_000_000u64,
        );
        let tao0 = SubnetTAO::<Test>::get(netuid).to_u64();
        let alpha0 = SubnetAlphaIn::<Test>::get(netuid).to_u64();
        SubtensorModule::apply_pool_liquidity_tax();
        let acc_tao = TaoBalance::from(tao0 - SubnetTAO::<Test>::get(netuid).to_u64());
        let acc_alpha = AlphaBalance::from(alpha0 - SubnetAlphaIn::<Test>::get(netuid).to_u64());

        // Cap epochs per block to 0 so block 10 defers instead of running.
        SubtensorModule::set_max_epochs_per_block(0);
        System::reset_events();
        System::set_block_number(10);
        SubtensorModule::run_coinbase(SubtensorModule::mint_tao(TaoBalance::ZERO));
        assert!(pool_tax_events().is_empty());
        assert_eq!(
            PendingPoolLiquidityTax::<Test>::get(netuid),
            Some((acc_tao, acc_alpha))
        );

        // Allow epochs again: block 11 runs the deferred epoch and flushes pending tax.
        SubtensorModule::set_max_epochs_per_block(1);
        System::set_block_number(11);
        SubtensorModule::run_coinbase(SubtensorModule::mint_tao(TaoBalance::ZERO));
        assert_eq!(pool_tax_events(), vec![(netuid, acc_tao, acc_alpha)]);
        assert!(!PendingPoolLiquidityTax::<Test>::contains_key(netuid));
    });
}
