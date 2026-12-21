//! What lending reads and runs in this pallet (`staking::lending`): the two swap legs of a
//! short, with and without the swap fee, the lift, the sale value, the interest sale and
//! the collateral of a long, the staker yield, the emission-set and dissolution predicates,
//! a weight charged in full, and the hooks of a runtime with no lending.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use frame_support::{
    assert_noop, assert_ok,
    weights::{Weight, WeightMeter},
};
use sp_core::U256;
use substrate_fixed::types::U96F32;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};
use subtensor_swap_interface::{Order, SwapHandler};

use super::mock::*;
use crate::*;

const RAO: u64 = 1_000_000_000;
const POOL_TAO: u64 = 50_000 * RAO;
const POOL_ALPHA: u64 = 500_000 * RAO;

fn trader() -> U256 {
    U256::from(1_001)
}

fn author() -> U256 {
    U256::from(MOCK_BLOCK_BUILDER)
}

fn balance(who: &U256) -> u64 {
    SubtensorModule::get_coldkey_balance(who).to_u64()
}

fn issuance(netuid: NetUid) -> u64 {
    SubtensorModule::get_alpha_issuance(netuid).to_u64()
}

fn pool(netuid: NetUid) -> (u64, u64) {
    (
        SubnetTAO::<Test>::get(netuid).to_u64(),
        SubnetAlphaIn::<Test>::get(netuid).to_u64(),
    )
}

fn subnet_account(netuid: NetUid) -> U256 {
    SubtensorModule::get_subnet_account_id(netuid).expect("the subnet is live")
}

/// A dynamic subnet with a 50,000 TAO / 500,000 alpha pool, its TAO reserve backed by the
/// subnet account, and 1,000,000 alpha outside the pool. The trader holds 100,000 TAO.
fn pool_subnet() -> NetUid {
    let netuid = add_dynamic_network(&U256::from(1), &U256::from(2));
    setup_reserves(netuid, POOL_TAO.into(), POOL_ALPHA.into());
    add_balance_to_coldkey_account(&subnet_account(netuid), POOL_TAO.into());
    SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(1_000_000 * RAO));
    add_balance_to_coldkey_account(&trader(), (100_000 * RAO).into());
    netuid
}

/// What the swap says a sale of `alpha` pays now, fee included: a holder's sale.
fn quote_sell(netuid: NetUid, alpha: u64) -> u64 {
    let order = GetTaoForAlpha::<Test>::with_amount(AlphaBalance::from(alpha));
    <Test as Config>::SwapInterface::sim_swap(netuid, order)
        .expect("the pool quotes the sale")
        .amount_paid_out
        .to_u64()
}

/// What the swap says a sale of `alpha` pays now with its fee dropped: a sale the chain
/// makes for lending.
fn quote_sell_free(netuid: NetUid, alpha: u64) -> u64 {
    let order = GetTaoForAlpha::<Test>::with_amount(AlphaBalance::from(alpha));
    <Test as Config>::SwapInterface::swap(
        netuid,
        order,
        <Test as Config>::SwapInterface::min_price::<TaoBalance>(),
        true,
        true,
    )
    .expect("the pool quotes the sale")
    .amount_paid_out
    .to_u64()
}

#[test]
fn mint_and_sell_counts_the_mint_once_and_pays_the_swaps_own_quote() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let q = 2_000 * RAO;
        let issued = issuance(netuid);
        let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64();
        let (tao, alpha) = pool(netuid);
        let held = balance(&subnet_account(netuid));
        let author_before = balance(&author());
        let quoted = quote_sell(netuid, q);

        let proceeds = SubtensorModule::lending_mint_and_sell(netuid, AlphaBalance::from(q))
            .expect("the sale runs")
            .to_u64();

        // One curve everywhere: the sale is the swap's own quote.
        assert_eq!(proceeds, quoted);
        assert!(proceeds > 0);
        // The mint is in issuance exactly once, and all of it is in the pool: none is left
        // outside it.
        assert_eq!(issuance(netuid), issued + q);
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid).to_u64(), outside);
        let (tao_after, alpha_after) = pool(netuid);
        assert_eq!(alpha_after, alpha + q);
        // The reserve paid the proceeds and the block author's fee. The proceeds stay on the
        // subnet account for the caller to move.
        let author_fee = balance(&author()) - author_before;
        assert!(author_fee > 0);
        assert_eq!(tao_after, tao - proceeds - author_fee);
        assert_eq!(balance(&subnet_account(netuid)), held - author_fee);
        let trader_before = balance(&trader());
        assert_ok!(SubtensorModule::transfer_tao_from_subnet(
            netuid,
            &trader(),
            TaoBalance::from(proceeds)
        ));
        assert_eq!(balance(&trader()), trader_before + proceeds);
        // The subnet account then holds what the reserve counts, as before the sale.
        assert_eq!(balance(&subnet_account(netuid)) - tao_after, held - tao);
    });
}

// A buy a holder asks for pays the swap fee, to the block author. A buy the chain makes for
// lending (interest, a default, an expiry) pays none: all of the TAO goes into the pool.
#[test]
fn buy_and_burn_burns_what_it_bought_and_lowers_issuance_by_it() {
    for fee_free in [false, true] {
        new_test_ext(1).execute_with(|| {
            let netuid = pool_subnet();
            let spend = 300 * RAO;
            let issued = issuance(netuid);
            let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64();
            let (tao, alpha) = pool(netuid);
            let paid_from = balance(&trader());
            let author_before = balance(&author());
            let quoted =
                SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(spend), fee_free)
                    .expect("the pool quotes the buy")
                    .to_u64();

            let burned = SubtensorModule::lending_buy_and_burn(
                netuid,
                &trader(),
                TaoBalance::from(spend),
                AlphaBalance::from(u64::MAX),
                fee_free,
            )
            .expect("the buy runs")
            .to_u64();

            assert_eq!(burned, quoted);
            assert_eq!(balance(&trader()), paid_from - spend);
            // What was bought left the pool and left issuance. Nothing is left outside the
            // pool.
            assert_eq!(issuance(netuid), issued - burned);
            assert_eq!(SubnetAlphaOut::<Test>::get(netuid).to_u64(), outside);
            let (tao_after, alpha_after) = pool(netuid);
            assert_eq!(alpha_after, alpha - burned);
            let author_fee = balance(&author()) - author_before;
            if fee_free {
                // No fee: the pool gained all the TAO spent.
                assert_eq!(author_fee, 0);
                assert_eq!(tao_after, tao + spend);
            } else {
                // The pool gained the TAO spent, less the block author's fee.
                assert!(author_fee > 0);
                assert_eq!(tao_after, tao + spend - author_fee);
            }
        });
    }
}

#[test]
fn a_buy_with_no_fee_returns_more_alpha_than_the_same_buy_with_the_fee() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        for spend in [RAO, 300 * RAO, 2_500 * RAO] {
            let with_fee = SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(spend), false)
                .unwrap()
                .to_u64();
            let free = SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(spend), true)
                .unwrap()
                .to_u64();
            assert!(free > with_fee, "{spend}: {free} against {with_fee}");
        }
        // The simulation changes nothing.
        assert_eq!(pool(netuid), (POOL_TAO, POOL_ALPHA));
    });
}

#[test]
fn buy_and_burn_burns_at_most_max_alpha_and_returns_the_rest_to_the_pool() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let spend = 300 * RAO;
        let issued = issuance(netuid);
        let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64();
        let (_, alpha) = pool(netuid);
        let bought = SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(spend), false)
            .unwrap()
            .to_u64();
        let cap = bought - 5 * RAO;

        let burned = SubtensorModule::lending_buy_and_burn(
            netuid,
            &trader(),
            TaoBalance::from(spend),
            AlphaBalance::from(cap),
            false,
        )
        .unwrap()
        .to_u64();

        assert_eq!(burned, cap);
        assert_eq!(issuance(netuid), issued - cap);
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid).to_u64(), outside);
        assert_eq!(pool(netuid).1, alpha - cap);
    });
}

#[test]
fn a_buy_of_nothing_or_on_no_subnet_or_beyond_the_balance_changes_nothing() {
    for fee_free in [false, true] {
        new_test_ext(1).execute_with(|| {
            let netuid = pool_subnet();
            let issued = issuance(netuid);
            assert_eq!(
                SubtensorModule::lending_buy_and_burn(
                    netuid,
                    &trader(),
                    TaoBalance::ZERO,
                    AlphaBalance::from(RAO),
                    fee_free,
                ),
                Ok(AlphaBalance::ZERO)
            );
            assert_eq!(issuance(netuid), issued);
            assert_noop!(
                SubtensorModule::lending_buy_and_burn(
                    NetUid::from(77),
                    &trader(),
                    TaoBalance::from(RAO),
                    AlphaBalance::from(RAO),
                    fee_free,
                ),
                Error::<Test>::SubnetNotExists
            );
            assert!(
                SubtensorModule::lending_buy_and_burn(
                    netuid,
                    &U256::from(9_999),
                    TaoBalance::from(RAO),
                    AlphaBalance::from(RAO),
                    fee_free,
                )
                .is_err()
            );
        });
    }
}

#[test]
fn the_quote_of_a_buy_is_what_the_buy_returns_and_the_largest_input_is_the_swaps() {
    for fee_free in [false, true] {
        new_test_ext(1).execute_with(|| {
            let netuid = pool_subnet();
            for spend in [RAO, 10 * RAO, 2_500 * RAO] {
                let quoted =
                    SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(spend), fee_free)
                        .unwrap()
                        .to_u64();
                let burned = SubtensorModule::lending_buy_and_burn(
                    netuid,
                    &trader(),
                    TaoBalance::from(spend),
                    AlphaBalance::from(u64::MAX),
                    fee_free,
                )
                .unwrap()
                .to_u64();
                assert_eq!(quoted, burned);
            }
            assert_eq!(
                SubtensorModule::lending_max_buy_input(netuid),
                <Test as Config>::SwapInterface::max_swap_input::<GetAlphaForTao<Test>>(netuid)
            );
            assert!(SubtensorModule::lending_max_buy_input(netuid) > TaoBalance::ZERO);
        });
    }
}

// TAO a lending trade could not spend goes into the pool with no alpha out.
#[test]
fn a_deposit_of_tao_counts_it_in_the_reserve_and_raises_the_price() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let spot = <Test as Config>::SwapInterface::current_alpha_price(netuid);
        let issued = issuance(netuid);
        let total_stake = TotalStake::<Test>::get().to_u64();
        // The TAO is on the subnet account already: the deposit counts it.
        add_balance_to_coldkey_account(&subnet_account(netuid), (70 * RAO).into());
        SubtensorModule::lending_deposit_tao(netuid, TaoBalance::from(70 * RAO));
        assert_eq!(pool(netuid), (POOL_TAO + 70 * RAO, POOL_ALPHA));
        assert_eq!(TotalStake::<Test>::get().to_u64(), total_stake + 70 * RAO);
        assert_eq!(issuance(netuid), issued);
        assert!(<Test as Config>::SwapInterface::current_alpha_price(netuid) > spot);
        // A deposit of nothing changes nothing.
        let before = pool(netuid);
        SubtensorModule::lending_deposit_tao(netuid, TaoBalance::ZERO);
        assert_eq!(pool(netuid), before);
    });
}

// Owner decision of 2026-12-03: the staker yield lending reads is `y = X * r`, with `r` the
// subnet's root proportion and `X` the side's multiplier (default 2). A simple approximation
// of the staker yield. Jacob, 2026-12-10: shorts and longs each have their own `X`.
#[test]
fn the_staker_yield_is_twice_the_root_proportion() {
    // The rule, on the numbers of the decision, at the default multiplier of 2.
    let y = |r: f64| SubtensorModule::lending_yield_bps_of(U96F32::from_num(r), 2);
    // A root proportion of 12.83% (mainnet subnet 64 at block 9,644,053): 25.66%.
    assert_eq!(y(0.1283), 2_566);
    // A root proportion of 96%: 192%.
    assert_eq!(y(0.96), 19_200);
    assert_eq!(y(0.0), 0);
    assert_eq!(y(0.5), 10_000);
    // A root proportion is at most one: the yield is at most 200% at multiplier 2.
    assert_eq!(y(1.0), 20_000);
    // To the nearest bps.
    assert_eq!(y(0.00002), 0);
    assert_eq!(y(0.00003), 1);
    // A larger multiplier scales the yield; the math saturates and does not wrap.
    assert_eq!(
        SubtensorModule::lending_yield_bps_of(U96F32::from_num(1.0), 1_000),
        10_000_000
    );
    assert_eq!(
        SubtensorModule::lending_yield_bps_of(U96F32::from_num(1.0), 0),
        0
    );

    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let y = || SubtensorModule::lending_staker_yield_bps(netuid, 2);
        // No TAO on the root subnet: no root proportion and no yield.
        assert_eq!(
            SubtensorModule::root_proportion(netuid),
            U96F32::from_num(0)
        );
        assert_eq!(y(), 0);

        // TAO on the root subnet gives the subnet a root proportion: the yield is twice it.
        // With a TAO weight of 10%, 3,000,000 TAO on root against 1,500,000 alpha issued
        // is a root proportion of a sixth.
        SubtensorModule::set_tao_weight(u64::MAX / 10);
        SubnetTAO::<Test>::insert(NetUid::ROOT, TaoBalance::from(3_000_000 * RAO));
        let r = SubtensorModule::root_proportion(netuid);
        assert!((r.to_num::<f64>() - 1.0 / 6.0).abs() < 1e-6, "{r}");
        let yield_bps = y();
        assert_eq!(yield_bps, SubtensorModule::lending_yield_bps_of(r, 2));
        let expected = 2.0 * r.to_num::<f64>() * 10_000.0;
        assert!(
            (f64::from(yield_bps) - expected).abs() <= 0.5,
            "{yield_bps}"
        );

        // It reads the root proportion and nothing else: not the last block's emission,
        // not the alpha outside the pool by itself, not the validator share and not the
        // emission set.
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(1_000 * RAO));
        assert_eq!(y(), yield_bps);
        SubtokenEnabled::<Test>::insert(netuid, false);
        assert!(!SubtensorModule::lending_in_emission_set(netuid));
        assert_eq!(y(), yield_bps);

        // More alpha issued lowers the root proportion, and the yield with it.
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(3_000_000 * RAO));
        assert!(SubtensorModule::root_proportion(netuid) < r);
        assert!(y() < yield_bps);
        assert_eq!(
            y(),
            SubtensorModule::lending_yield_bps_of(SubtensorModule::root_proportion(netuid), 2)
        );
    });
}

#[test]
fn the_emission_set_is_the_coinbases_own_filter_on_a_live_subnet() {
    new_test_ext(1).execute_with(|| {
        let healthy = pool_subnet();
        let no_first_block = add_dynamic_network(&U256::from(20), &U256::from(21));
        FirstEmissionBlockNumber::<Test>::remove(no_first_block);
        let no_subtoken = add_dynamic_network(&U256::from(30), &U256::from(31));
        SubtokenEnabled::<Test>::insert(no_subtoken, false);
        let closed = add_dynamic_network(&U256::from(40), &U256::from(41));
        NetworkRegistrationAllowed::<Test>::insert(closed, false);

        let all = SubtensorModule::get_all_subnet_netuids();
        let predicate: Vec<NetUid> = all
            .iter()
            .copied()
            .filter(|netuid| SubtensorModule::lending_in_emission_set(*netuid))
            .collect();
        assert_eq!(predicate, SubtensorModule::get_subnets_to_emit_to(&all));
        assert_eq!(predicate, vec![healthy]);

        // Root and a netuid with no subnet are never in it.
        assert!(!SubtensorModule::lending_in_emission_set(NetUid::ROOT));
        assert!(!SubtensorModule::lending_in_emission_set(NetUid::from(77)));
        // A subnet that is removed leaves the set, whatever its other records say.
        NetworksAdded::<Test>::remove(healthy);
        assert!(!SubtensorModule::lending_in_emission_set(healthy));
    });
}

#[test]
fn a_dissolution_counts_pool_alpha_only_after_the_tao_in_refund_deployment() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let registered = NetworkRegisteredAt::<Test>::get(netuid);
        TaoInRefundDeploymentBlock::<Test>::put(registered - 1);
        assert!(SubtensorModule::dissolution_counts_pool_alpha(netuid));
        TaoInRefundDeploymentBlock::<Test>::put(registered);
        assert!(!SubtensorModule::dissolution_counts_pool_alpha(netuid));
        TaoInRefundDeploymentBlock::<Test>::put(registered + 1);
        assert!(!SubtensorModule::dissolution_counts_pool_alpha(netuid));
    });
}

#[test]
fn a_subnet_is_dissolving_from_its_flag_to_the_end_of_its_cleanup() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        assert!(!SubtensorModule::lending_is_dissolving(netuid));
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert!(SubtensorModule::lending_is_dissolving(netuid));
        assert!(!SubtensorModule::lending_in_emission_set(netuid));
        let mut guard = 0u32;
        while CurrentDissolveCleanupStatus::<Test>::get().is_some()
            || DissolveCleanupQueue::<Test>::get().contains(&netuid)
        {
            guard += 1;
            assert!(guard < 256, "dissolve cleanup stalled");
            assert!(SubtensorModule::lending_is_dissolving(netuid));
            run_block_idle();
        }
        assert!(!SubtensorModule::lending_is_dissolving(netuid));
    });
}

#[test]
fn a_weight_charged_in_full_is_counted_whatever_room_the_meter_has() {
    let unit = Weight::from_parts(1_000, 100);
    // A weight that fits is consumed as any weight is.
    let mut meter = WeightMeter::with_limit(unit.saturating_mul(10));
    meter.consume(unit);
    SubtensorModule::charge_in_full(&mut meter, unit.saturating_mul(4));
    assert_eq!(meter.consumed(), unit.saturating_mul(5));
    assert_eq!(meter.remaining(), unit.saturating_mul(5));
    // A weight that does not fit is counted in full: the meter comes out full, with all of
    // it consumed, and takes nothing more.
    SubtensorModule::charge_in_full(&mut meter, unit.saturating_mul(30));
    assert_eq!(meter.consumed(), unit.saturating_mul(35));
    assert_eq!(meter.remaining(), Weight::zero());
    assert!(!meter.can_consume(Weight::from_parts(1, 0)));
    assert!(!meter.can_consume(Weight::from_parts(0, 1)));
    // Only one of the two parts is short: both are still counted in full.
    let mut meter = WeightMeter::with_limit(Weight::from_parts(1_000, 1_000));
    SubtensorModule::charge_in_full(&mut meter, Weight::from_parts(5_000, 10));
    assert_eq!(meter.consumed(), Weight::from_parts(5_000, 10));
    assert!(!meter.can_consume(Weight::from_parts(1, 0)));
    // A weight of nothing changes nothing.
    let mut meter = WeightMeter::with_limit(unit);
    SubtensorModule::charge_in_full(&mut meter, Weight::zero());
    assert_eq!(meter.consumed(), Weight::zero());
}

#[test]
fn a_runtime_with_no_lending_admits_every_swap_and_settles_nothing() {
    let (old, new) = (U256::from(1), U256::from(2));
    assert!(<() as LendingInterface<U256>>::coldkey_swap_destination_ok(
        &old, &new
    ));
    assert_eq!(
        <() as LendingInterface<U256>>::coldkey_swap_admission_weight(),
        Weight::zero()
    );
    assert_eq!(
        <() as LendingInterface<U256>>::on_coldkey_swap(&old, &new),
        Ok(Weight::zero())
    );
    assert_eq!(
        <() as LendingInterface<U256>>::coldkey_swap_weight(Weight::zero()),
        Weight::zero()
    );
    assert_eq!(
        <() as LendingInterface<U256>>::on_dissolve(NetUid::from(1), 1_000),
        (Weight::zero(), 0)
    );
}

/// Gives the trader `alpha` of stake on a hotkey it owns, counted outside the pool.
fn staked_trader(netuid: NetUid, alpha: u64) -> U256 {
    let hotkey = U256::from(1_002);
    assert_ok!(SubtensorModule::create_account_if_non_existent(
        &trader(),
        &hotkey
    ));
    SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
        &hotkey,
        &trader(),
        netuid,
        AlphaBalance::from(alpha),
    );
    SubnetAlphaOut::<Test>::mutate(netuid, |total| *total += AlphaBalance::from(alpha));
    hotkey
}

fn stake_of(hotkey: &U256, netuid: NetUid) -> u64 {
    SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, &trader(), netuid).to_u64()
}

#[test]
fn the_sale_value_is_the_swaps_own_quote_with_no_fee_and_zero_when_the_pool_refuses() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        for alpha in [1_000 * RAO, 40_000 * RAO, 3_000_000 * RAO] {
            let value =
                SubtensorModule::lending_sim_sell(netuid, AlphaBalance::from(alpha)).to_u64();
            assert_eq!(value, quote_sell_free(netuid, alpha));
            // It is the sale of a trade the chain makes: it pays no fee, so it is above
            // what a holder's sale of the same alpha pays.
            assert!(value > quote_sell(netuid, alpha));
        }
        // A sale pays less than the alpha is worth at spot: the price impact.
        let spot = <Test as Config>::SwapInterface::current_alpha_price(netuid).to_num::<f64>();
        let paid = SubtensorModule::lending_sim_sell(netuid, AlphaBalance::from(40_000 * RAO));
        assert!((paid.to_u64() as f64) < 40_000.0 * RAO as f64 * spot);
        // Nothing sells for nothing, and the simulation changes nothing.
        let before = (pool(netuid), issuance(netuid));
        assert_eq!(
            SubtensorModule::lending_sim_sell(netuid, AlphaBalance::ZERO),
            TaoBalance::ZERO
        );
        assert_eq!((pool(netuid), issuance(netuid)), before);
        // An amount above the largest input one sale accepts is priced as that input: no
        // more than the pool holds.
        let largest =
            <Test as Config>::SwapInterface::max_swap_input::<GetTaoForAlpha<Test>>(netuid);
        let huge = SubtensorModule::lending_sim_sell(netuid, AlphaBalance::from(u64::MAX));
        assert_eq!(huge.to_u64(), quote_sell_free(netuid, largest.to_u64()));
        assert!(huge.to_u64() < POOL_TAO);
        // A pool with no TAO to pay refuses every sale: the value is zero.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::ZERO);
        assert_eq!(
            SubtensorModule::lending_sim_sell(netuid, AlphaBalance::from(RAO)),
            TaoBalance::ZERO
        );
        // So does a subnet that does not exist.
        assert_eq!(
            SubtensorModule::lending_sim_sell(NetUid::from(77), AlphaBalance::from(RAO)),
            TaoBalance::ZERO
        );
    });
}

#[test]
fn a_lift_takes_reserves_in_the_pools_ratio_and_its_return_puts_them_back() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let (tao, alpha) = (100 * RAO, 1_000 * RAO);
        let spot = <Test as Config>::SwapInterface::current_alpha_price(netuid);
        let issued = issuance(netuid);
        let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64();
        let total_stake = TotalStake::<Test>::get().to_u64();
        let held = balance(&trader());
        let subnet_held = balance(&subnet_account(netuid));
        let tao_issued = TotalIssuance::<Test>::get();

        assert_ok!(SubtensorModule::lending_lift(
            netuid,
            &trader(),
            TaoBalance::from(tao),
            AlphaBalance::from(alpha)
        ));
        // Both reserves fell, in the pool's ratio: the price is the same.
        assert_eq!(pool(netuid), (POOL_TAO - tao, POOL_ALPHA - alpha));
        assert_eq!(
            <Test as Config>::SwapInterface::current_alpha_price(netuid),
            spot
        );
        // The TAO is the trader's; it left the subnet account and the staked total.
        assert_eq!(balance(&trader()), held + tao);
        assert_eq!(balance(&subnet_account(netuid)), subnet_held - tao);
        assert_eq!(TotalStake::<Test>::get().to_u64(), total_stake - tao);
        // The alpha left the reserve for the alpha outside the pool: issuance is the same.
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid).to_u64(),
            outside + alpha
        );
        assert_eq!(issuance(netuid), issued);
        assert_eq!(TotalIssuance::<Test>::get(), tao_issued);

        // The return puts back exactly the same amounts.
        assert_ok!(SubtensorModule::lending_return_lift(
            netuid,
            &trader(),
            TaoBalance::from(tao),
            AlphaBalance::from(alpha)
        ));
        assert_eq!(pool(netuid), (POOL_TAO, POOL_ALPHA));
        assert_eq!(balance(&trader()), held);
        assert_eq!(balance(&subnet_account(netuid)), subnet_held);
        assert_eq!(TotalStake::<Test>::get().to_u64(), total_stake);
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid).to_u64(), outside);
        assert_eq!(issuance(netuid), issued);
        assert_eq!(TotalIssuance::<Test>::get(), tao_issued);
    });
}

#[test]
fn a_return_of_a_lift_needs_the_tao_and_keeps_the_payer_alive() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let poor = U256::from(1_003);
        add_balance_to_coldkey_account(&poor, (10 * RAO).into());
        let before = (pool(netuid), balance(&poor));
        // More than the payer has, and all it has: both are refused, and nothing moves.
        for tao in [11 * RAO, 10 * RAO] {
            assert!(
                SubtensorModule::lending_return_lift(
                    netuid,
                    &poor,
                    TaoBalance::from(tao),
                    AlphaBalance::from(RAO)
                )
                .is_err()
            );
            assert_eq!((pool(netuid), balance(&poor)), before);
        }
        // A subnet that does not exist has no account to pay.
        assert_noop!(
            SubtensorModule::lending_return_lift(
                NetUid::from(77),
                &trader(),
                TaoBalance::from(RAO),
                AlphaBalance::from(RAO)
            ),
            Error::<Test>::SubnetNotExists
        );
    });
}

#[test]
fn a_deposit_of_alpha_moves_it_into_the_reserve_and_lowers_the_price() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let spot = <Test as Config>::SwapInterface::current_alpha_price(netuid);
        let issued = issuance(netuid);
        let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64();
        SubtensorModule::lending_deposit_alpha(netuid, AlphaBalance::from(5_000 * RAO));
        // Alpha went in and no TAO came out: the price fell, and issuance is the same.
        assert_eq!(pool(netuid), (POOL_TAO, POOL_ALPHA + 5_000 * RAO));
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid).to_u64(),
            outside - 5_000 * RAO
        );
        assert_eq!(issuance(netuid), issued);
        assert!(<Test as Config>::SwapInterface::current_alpha_price(netuid) < spot);
        // A deposit of nothing changes nothing.
        let before = pool(netuid);
        SubtensorModule::lending_deposit_alpha(netuid, AlphaBalance::ZERO);
        assert_eq!(pool(netuid), before);
    });
}

#[test]
fn collateral_leaves_stake_without_a_sale_and_goes_back_to_it() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let hotkey = staked_trader(netuid, 10_000 * RAO);
        let before = (pool(netuid), issuance(netuid), balance(&trader()));
        let outside = SubnetAlphaOut::<Test>::get(netuid);

        assert_ok!(SubtensorModule::lending_take_stake(
            netuid,
            &trader(),
            &hotkey,
            AlphaBalance::from(4_000 * RAO)
        ));
        assert_eq!(stake_of(&hotkey, netuid), 6_000 * RAO);
        // Nothing was sold: the pool, the issuance, the alpha outside the pool and the
        // trader's TAO are as they were.
        assert_eq!((pool(netuid), issuance(netuid), balance(&trader())), before);
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid), outside);

        // More than the stake holds is refused, and nothing leaves.
        assert_noop!(
            SubtensorModule::lending_take_stake(
                netuid,
                &trader(),
                &hotkey,
                AlphaBalance::from(6_000 * RAO + 1)
            ),
            Error::<Test>::StakeUnavailable
        );
        // Stake of another coldkey, or on another hotkey, is not the caller's.
        assert!(
            SubtensorModule::lending_take_stake(
                netuid,
                &U256::from(1_004),
                &hotkey,
                AlphaBalance::from(RAO)
            )
            .is_err()
        );
        assert_eq!(stake_of(&hotkey, netuid), 6_000 * RAO);

        assert_eq!(
            SubtensorModule::lending_return_stake(
                netuid,
                &trader(),
                &hotkey,
                AlphaBalance::from(4_000 * RAO),
            ),
            Ok(hotkey)
        );
        assert_eq!(stake_of(&hotkey, netuid), 10_000 * RAO);
        assert_eq!((pool(netuid), issuance(netuid), balance(&trader())), before);
    });
}

#[test]
fn stake_that_a_lock_holds_does_not_leave_as_collateral() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let hotkey = staked_trader(netuid, 10_000 * RAO);
        assert_ok!(SubtensorModule::do_lock_stake(
            &trader(),
            netuid,
            &hotkey,
            AlphaBalance::from(7_000 * RAO),
        ));
        // Only the 3,000 alpha that are free can leave.
        assert_noop!(
            SubtensorModule::lending_take_stake(
                netuid,
                &trader(),
                &hotkey,
                AlphaBalance::from(3_000 * RAO + 1)
            ),
            Error::<Test>::StakeUnavailable
        );
        assert_ok!(SubtensorModule::lending_take_stake(
            netuid,
            &trader(),
            &hotkey,
            AlphaBalance::from(3_000 * RAO)
        ));
        assert_eq!(stake_of(&hotkey, netuid), 7_000 * RAO);
    });
}

#[test]
fn a_return_to_a_hotkey_that_was_removed_makes_it_the_holders_again() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let hotkey = staked_trader(netuid, 10_000 * RAO);
        assert_ok!(SubtensorModule::lending_take_stake(
            netuid,
            &trader(),
            &hotkey,
            AlphaBalance::from(10_000 * RAO)
        ));
        // A hotkey swap removes the old hotkey's account.
        Owner::<Test>::remove(hotkey);
        assert!(!SubtensorModule::hotkey_account_exists(&hotkey));
        assert_eq!(
            SubtensorModule::lending_return_stake(
                netuid,
                &trader(),
                &hotkey,
                AlphaBalance::from(10_000 * RAO),
            ),
            Ok(hotkey)
        );
        // The stake is back, on a hotkey that exists again and is the holder's: it can be
        // unstaked or moved.
        assert_eq!(stake_of(&hotkey, netuid), 10_000 * RAO);
        assert!(SubtensorModule::hotkey_account_exists(&hotkey));
        assert_eq!(Owner::<Test>::get(hotkey), trader());
        // A return of nothing does not touch the hotkey.
        let other = U256::from(1_005);
        assert_eq!(
            SubtensorModule::lending_return_stake(netuid, &trader(), &other, AlphaBalance::ZERO),
            Ok(other)
        );
        assert!(!SubtensorModule::hotkey_account_exists(&other));
    });
}

#[test]
fn an_interest_sale_moves_alpha_from_outside_into_the_pool_and_leaves_its_tao_to_burn() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let alpha = 2_000 * RAO;
        let issued = issuance(netuid);
        let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64();
        let (tao, reserve) = pool(netuid);
        let held = balance(&subnet_account(netuid));
        let author_before = balance(&author());
        let quoted = quote_sell_free(netuid, alpha);

        let (sold, paid) = SubtensorModule::lending_sell(netuid, AlphaBalance::from(alpha))
            .expect("the sale runs");

        // The pool took all of the alpha and paid the swap's own quote for it, with no fee.
        assert_eq!(sold.to_u64(), alpha);
        assert_eq!(paid.to_u64(), quoted);
        assert!(quoted > 0);
        // The alpha was outside the pool and is in its reserve now: it is not minted and
        // not burned.
        assert_eq!(issuance(netuid), issued);
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid).to_u64(),
            outside - alpha
        );
        let (tao_after, reserve_after) = pool(netuid);
        assert_eq!(reserve_after, reserve + alpha);
        // The reserve paid the sale and nothing else: an interest sale pays no swap fee,
        // so the block author gets nothing. The TAO of the sale stays on the subnet
        // account for the caller to burn.
        assert_eq!(balance(&author()), author_before);
        assert_eq!(tao_after, tao - quoted);
        assert_eq!(balance(&subnet_account(netuid)), held);

        // A sale of nothing does nothing.
        let before = (pool(netuid), issuance(netuid));
        assert_eq!(
            SubtensorModule::lending_sell(netuid, AlphaBalance::ZERO),
            Ok((AlphaBalance::ZERO, TaoBalance::ZERO))
        );
        assert_eq!((pool(netuid), issuance(netuid)), before);
        // A subnet that does not exist sells nothing, and nothing changes.
        let root = sp_io::storage::root(sp_runtime::StateVersion::V1);
        assert_noop!(
            SubtensorModule::lending_sell(NetUid::from(77), AlphaBalance::from(RAO)),
            Error::<Test>::SubnetNotExists
        );
        assert_eq!(sp_io::storage::root(sp_runtime::StateVersion::V1), root);
    });
}

// An interest sale pays no swap fee, whatever the fee rate of the pool, also when the sale
// is as small as the interest of one block: there is no fee alpha to settle, so no fee leg
// can fail.
#[test]
fn an_interest_sale_pays_no_fee_whatever_the_fee_rate_and_however_small_it_is() {
    for fee_rate in [1u16, 33, 655] {
        new_test_ext(1).execute_with(|| {
            let netuid = pool_subnet();
            pallet_subtensor_swap::FeeRate::<Test>::insert(netuid, fee_rate);
            // About 800 rao of TAO: the interest of one block of a small long.
            let alpha = 8_000;
            let issued = issuance(netuid);
            let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64();
            let (tao, reserve) = pool(netuid);
            let held = balance(&subnet_account(netuid));
            let author_before = balance(&author());
            let quoted = quote_sell_free(netuid, alpha);
            assert!(quoted > 700 && quoted <= 800, "{quoted}");

            let (sold, paid) = SubtensorModule::lending_sell(netuid, AlphaBalance::from(alpha))
                .expect("the sale runs");

            assert_eq!((sold.to_u64(), paid.to_u64()), (alpha, quoted));
            // All the alpha went from outside the pool into its reserve.
            assert_eq!(issuance(netuid), issued);
            assert_eq!(
                SubnetAlphaOut::<Test>::get(netuid).to_u64(),
                outside - alpha
            );
            let (tao_after, reserve_after) = pool(netuid);
            assert_eq!(reserve_after, reserve + alpha);
            // The reserve paid the sale and nothing else: the author got no TAO, and the TAO
            // of the sale is on the subnet account for the caller to burn.
            assert_eq!(tao_after, tao - quoted);
            assert_eq!(balance(&author()), author_before);
            assert_eq!(balance(&subnet_account(netuid)), held);
        });
    }
}
