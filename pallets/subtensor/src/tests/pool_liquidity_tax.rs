//! Pool liquidity tax: per-block matched burn of SubnetTAO and SubnetAlphaIn.

#![allow(clippy::arithmetic_side_effects)]

use frame_support::{assert_noop, assert_ok};
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::mock::*;
use crate::{
    Error, Event, NetworksAdded, PendingPoolLiquidityTax, PoolLiquidityTaxBps, SubnetAlphaIn,
    SubnetAlphaOut, SubnetMechanism, SubnetTAO, SubtokenEnabled, Tempo, TotalIssuance, TotalStake,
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

        // Issue #3503: per-block tax accumulates in PendingPoolLiquidityTax without emitting
        // per-block PoolLiquidityTaxed events; flush emits one summary event.
        let taxed_events = System::events()
            .into_iter()
            .filter(|e| {
                matches!(
                    e.event,
                    RuntimeEvent::SubtensorModule(Event::PoolLiquidityTaxed { .. })
                )
            })
            .count();
        assert_eq!(taxed_events, 0);
        assert_eq!(
            PendingPoolLiquidityTax::<Test>::get(netuid),
            Some((
                1,
                TaoBalance::from(burned_tao),
                AlphaBalance::from(burned_alpha)
            ))
        );

        SubtensorModule::flush_pending_pool_liquidity_tax(netuid, 1);
        assert_eq!(PendingPoolLiquidityTax::<Test>::get(netuid), None);
        System::assert_last_event(
            Event::PoolLiquidityTaxed {
                netuid,
                start_block: 1,
                end_block: 1,
                tao_burned: TaoBalance::from(burned_tao),
                alpha_burned: AlphaBalance::from(burned_alpha),
            }
            .into(),
        );
    });
}

#[test]
fn issue_3503_aggregates_tax_across_blocks_flushes_at_epoch_and_on_dissolution() {
    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        let tao0 = 50_000 * 1_000_000_000u64;
        let alpha0 = 500_000 * 1_000_000_000u64;
        fund_pool(netuid, tao0, alpha0);
        Tempo::<Test>::insert(netuid, 2);
        assert_ok!(SubtensorModule::set_pool_liquidity_tax_bps(TAX_MATH_BPS));

        // Apply tax across blocks 10, 11, 12: zero PoolLiquidityTaxed events emitted per block.
        let mut total_tao = 0u64;
        let mut total_alpha = 0u64;
        for blk in [10u64, 11, 12] {
            System::set_block_number(blk);
            let t_before = SubnetTAO::<Test>::get(netuid).to_u64();
            let a_before = SubnetAlphaIn::<Test>::get(netuid).to_u64();
            SubtensorModule::apply_pool_liquidity_tax();
            total_tao += t_before - SubnetTAO::<Test>::get(netuid).to_u64();
            total_alpha += a_before - SubnetAlphaIn::<Test>::get(netuid).to_u64();
        }
        assert!(total_tao > 0 && total_alpha > 0);
        let events_before = System::events()
            .into_iter()
            .filter(|e| {
                matches!(
                    e.event,
                    RuntimeEvent::SubtensorModule(Event::PoolLiquidityTaxed { .. })
                )
            })
            .count();
        assert_eq!(events_before, 0);
        assert_eq!(
            PendingPoolLiquidityTax::<Test>::get(netuid),
            Some((
                10,
                TaoBalance::from(total_tao),
                AlphaBalance::from(total_alpha)
            ))
        );

        // Flush at epoch block 12 emits exactly ONE summary event and resets accumulator.
        SubtensorModule::flush_pending_pool_liquidity_tax(netuid, 12);
        assert_eq!(PendingPoolLiquidityTax::<Test>::get(netuid), None);
        System::assert_last_event(
            Event::PoolLiquidityTaxed {
                netuid,
                start_block: 10,
                end_block: 12,
                tao_burned: TaoBalance::from(total_tao),
                alpha_burned: AlphaBalance::from(total_alpha),
            }
            .into(),
        );

        // Accumulate again on block 13 and dissolve: dissolution flushes pending non-zero totals.
        System::set_block_number(13);
        let t_before = SubnetTAO::<Test>::get(netuid).to_u64();
        let a_before = SubnetAlphaIn::<Test>::get(netuid).to_u64();
        SubtensorModule::apply_pool_liquidity_tax();
        let d_tao = t_before - SubnetTAO::<Test>::get(netuid).to_u64();
        let d_alpha = a_before - SubnetAlphaIn::<Test>::get(netuid).to_u64();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_eq!(PendingPoolLiquidityTax::<Test>::get(netuid), None);
        assert!(System::events().into_iter().any(|e| {
            e.event
                == RuntimeEvent::SubtensorModule(Event::PoolLiquidityTaxed {
                    netuid,
                    start_block: 13,
                    end_block: 13,
                    tao_burned: TaoBalance::from(d_tao),
                    alpha_burned: AlphaBalance::from(d_alpha),
                })
        }));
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
