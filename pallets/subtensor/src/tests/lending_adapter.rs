//! What lending reads and runs in this pallet (`staking::lending`): the two swap legs of a
//! short, the lift, the sale value and the collateral of a long, the staker yield, the
//! emission-set and dissolution predicates, the split of a dissolved subnet's lending
//! payments over its stakers, and the hooks of a runtime with no lending.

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

/// What the swap says a sale of `alpha` pays now.
fn quote_sell(netuid: NetUid, alpha: u64) -> u64 {
    let order = GetTaoForAlpha::<Test>::with_amount(AlphaBalance::from(alpha));
    <Test as Config>::SwapInterface::sim_swap(netuid, order)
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

#[test]
fn buy_and_burn_burns_what_it_bought_and_lowers_issuance_by_it() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let spend = 300 * RAO;
        let issued = issuance(netuid);
        let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64();
        let (tao, alpha) = pool(netuid);
        let paid_from = balance(&trader());
        let author_before = balance(&author());
        let quoted = SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(spend))
            .expect("the pool quotes the buy")
            .to_u64();

        let burned = SubtensorModule::lending_buy_and_burn(
            netuid,
            &trader(),
            TaoBalance::from(spend),
            AlphaBalance::from(u64::MAX),
        )
        .expect("the buy runs")
        .to_u64();

        assert_eq!(burned, quoted);
        assert_eq!(balance(&trader()), paid_from - spend);
        // What was bought left the pool and left issuance. Nothing is left outside the pool.
        assert_eq!(issuance(netuid), issued - burned);
        assert_eq!(SubnetAlphaOut::<Test>::get(netuid).to_u64(), outside);
        let (tao_after, alpha_after) = pool(netuid);
        assert_eq!(alpha_after, alpha - burned);
        // The pool gained the TAO spent, less the block author's fee.
        let author_fee = balance(&author()) - author_before;
        assert!(author_fee > 0);
        assert_eq!(tao_after, tao + spend - author_fee);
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
        let bought = SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(spend))
            .unwrap()
            .to_u64();
        let cap = bought - 5 * RAO;

        let burned = SubtensorModule::lending_buy_and_burn(
            netuid,
            &trader(),
            TaoBalance::from(spend),
            AlphaBalance::from(cap),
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
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let issued = issuance(netuid);
        assert_eq!(
            SubtensorModule::lending_buy_and_burn(
                netuid,
                &trader(),
                TaoBalance::ZERO,
                AlphaBalance::from(RAO)
            ),
            Ok(AlphaBalance::ZERO)
        );
        assert_eq!(issuance(netuid), issued);
        assert_noop!(
            SubtensorModule::lending_buy_and_burn(
                NetUid::from(77),
                &trader(),
                TaoBalance::from(RAO),
                AlphaBalance::from(RAO)
            ),
            Error::<Test>::SubnetNotExists
        );
        assert!(
            SubtensorModule::lending_buy_and_burn(
                netuid,
                &U256::from(9_999),
                TaoBalance::from(RAO),
                AlphaBalance::from(RAO)
            )
            .is_err()
        );
    });
}

#[test]
fn the_quote_of_a_buy_is_what_the_buy_returns_and_the_largest_input_is_the_swaps() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        for spend in [RAO, 10 * RAO, 2_500 * RAO] {
            let quoted = SubtensorModule::lending_sim_buy(netuid, TaoBalance::from(spend))
                .unwrap()
                .to_u64();
            let burned = SubtensorModule::lending_buy_and_burn(
                netuid,
                &trader(),
                TaoBalance::from(spend),
                AlphaBalance::from(u64::MAX),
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

#[test]
fn the_staker_yield_is_the_validator_emission_per_year_over_the_alpha_outside() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let y = || SubtensorModule::lending_staker_yield_bps(netuid);
        // The formula, from the same inputs: E, V, R and A.
        let expected = || {
            let emitted = SubnetAlphaOutEmission::<Test>::get(netuid).to_u64() as f64;
            let validators = emitted
                * SubtensorModule::get_float_subnet_validator_emission_cut(netuid).to_num::<f64>();
            let root = (emitted * SubtensorModule::get_root_emission_share(netuid).to_num::<f64>())
                .min(validators);
            let outside = SubnetAlphaOut::<Test>::get(netuid).to_u64() as f64;
            (validators - root).floor() * 2_628_000.0 * 10_000.0 / outside
        };

        // No block has emitted yet: no yield.
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::ZERO);
        assert_eq!(y(), 0);

        // One alpha a block to a subnet with 1,000,000 alpha outside.
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(RAO));
        let yield_bps = y();
        assert!(yield_bps > 0);
        assert!(
            (f64::from(yield_bps) - expected()).abs() <= 1.0,
            "{yield_bps} against {}",
            expected()
        );
        // The validators' share is below the whole emission: 2,628,000 alpha a year over
        // 1,000,000 alpha is 262.8%, and the yield is under it.
        assert!(yield_bps < 26_280);

        // Twice the alpha outside: half the yield.
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(2_000_000 * RAO));
        assert!(y().abs_diff(yield_bps / 2) <= 1);

        // An empty subnet yields nothing; a nearly empty one saturates.
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::ZERO);
        assert_eq!(y(), 0);
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(1));
        assert_eq!(y(), u32::MAX);

        // A subnet the coinbase no longer emits to yields nothing, whatever its last emission.
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(1_000_000 * RAO));
        assert_eq!(y(), yield_bps);
        SubtokenEnabled::<Test>::insert(netuid, false);
        assert_eq!(y(), 0);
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
        // The cleanup leaves no trace of a settlement the subnet never had.
        assert!(!DissolutionSettlementProgress::<Test>::contains_key(netuid));
        assert_eq!(
            DissolutionSettlementOwed::<Test>::iter_prefix(netuid).count(),
            0
        );
    });
}

/// One staker of a settlement split: its hotkey, its coldkey and its alpha value.
fn staker(index: u64, value: u128) -> (U256, U256, u128) {
    (U256::from(1_000 + index), U256::from(2_000 + index), value)
}

#[test]
fn settlement_shares_follow_the_alpha_values_and_add_up_to_the_total() {
    let stakers = [staker(0, 100), staker(1, 300), staker(2, 600)];
    let (shares, walked) = SubtensorModule::lending_settlement_shares(1_000, 1_000, 0, &stakers);
    assert_eq!(walked, 1_000);
    assert_eq!(
        shares,
        vec![
            (U256::from(2_000), 100),
            (U256::from(2_001), 300),
            (U256::from(2_002), 600)
        ]
    );

    // Rounding: three equal stakers of 100 rao get 33, 33 and 34. Nothing is lost.
    let equal = [staker(0, 1), staker(1, 1), staker(2, 1)];
    let (shares, _) = SubtensorModule::lending_settlement_shares(100, 3, 0, &equal);
    let amounts: Vec<u64> = shares.iter().map(|(_, share)| *share).collect();
    assert_eq!(amounts, vec![33, 33, 34]);

    // No stakers' value: nothing is paid, and nothing divides by zero.
    let (shares, _) = SubtensorModule::lending_settlement_shares(100, 0, 0, &equal);
    assert!(shares.iter().all(|(_, share)| *share == 0));

    // A walk that covers more than the denominator never pays more than the total.
    let (shares, _) = SubtensorModule::lending_settlement_shares(100, 2, 0, &equal);
    assert_eq!(shares.iter().map(|(_, share)| *share).sum::<u64>(), 100);
}

#[test]
fn settlement_shares_are_the_same_in_one_chunk_or_many() {
    // A small deterministic generator (xorshift), so the test repeats exactly.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..500 {
        let count = 1 + (next() % 40) as usize;
        let stakers: Vec<(U256, U256, u128)> = (0..count)
            .map(|index| staker(index as u64, u128::from(next() % 1_000_000_000_000)))
            .collect();
        let denominator: u128 = stakers.iter().map(|(_, _, value)| value).sum();
        let total = next() % (1_000_000 * RAO);

        let (whole, walked_whole) =
            SubtensorModule::lending_settlement_shares(total, denominator, 0, &stakers);
        // The shares add up to the whole payment, to the rao.
        let paid: u64 = whole.iter().map(|(_, share)| *share).sum();
        assert_eq!(paid, if denominator == 0 { 0 } else { total });
        // Each share is the staker's pro-rata part, within one rao.
        for ((_, share), (_, _, value)) in whole.iter().zip(&stakers) {
            if denominator > 0 {
                let exact = u128::from(total) * value / denominator;
                assert!(u128::from(*share).abs_diff(exact) <= 1);
            }
        }

        // The same walk in chunks, as the cleanup runs it across blocks.
        let chunk = 1 + (next() % 7) as usize;
        let mut walked = 0u128;
        let mut chunked = Vec::new();
        for part in stakers.chunks(chunk) {
            let (shares, after) =
                SubtensorModule::lending_settlement_shares(total, denominator, walked, part);
            chunked.extend(shares);
            walked = after;
        }
        assert_eq!(chunked, whole);
        assert_eq!(walked, walked_whole);
    }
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
        Weight::zero()
    );
    assert_eq!(
        <() as LendingInterface<U256>>::coldkey_swap_weight(),
        Weight::zero()
    );
    let mut meter = WeightMeter::with_limit(Weight::from_parts(1_000, 1_000));
    assert!(<() as LendingInterface<U256>>::on_dissolve(
        NetUid::from(1),
        &mut meter
    ));
    assert_eq!(meter.consumed(), Weight::zero());
    assert_eq!(
        <() as LendingInterface<U256>>::dissolution_settled_tao(NetUid::from(1)),
        TaoBalance::ZERO
    );
    assert_eq!(
        <() as LendingInterface<U256>>::dissolution_settled_tao_weight(),
        Weight::zero()
    );
    <() as LendingInterface<U256>>::on_dissolve_done(NetUid::from(1));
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
fn the_sale_value_is_the_swaps_own_quote_and_zero_when_the_pool_refuses() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        for alpha in [1_000 * RAO, 40_000 * RAO, 3_000_000 * RAO] {
            assert_eq!(
                SubtensorModule::lending_sim_sell(netuid, AlphaBalance::from(alpha)).to_u64(),
                quote_sell(netuid, alpha)
            );
        }
        // A sale pays less than the alpha is worth at spot: the price impact and the fee.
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
        assert_eq!(huge.to_u64(), quote_sell(netuid, largest.to_u64()));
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

        SubtensorModule::lending_return_stake(
            netuid,
            &trader(),
            &hotkey,
            AlphaBalance::from(4_000 * RAO),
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
        SubtensorModule::lending_return_stake(
            netuid,
            &trader(),
            &hotkey,
            AlphaBalance::from(10_000 * RAO),
        );
        // The stake is back, on a hotkey that exists again and is the holder's: it can be
        // unstaked or moved.
        assert_eq!(stake_of(&hotkey, netuid), 10_000 * RAO);
        assert!(SubtensorModule::hotkey_account_exists(&hotkey));
        assert_eq!(Owner::<Test>::get(hotkey), trader());
        // A return of nothing does not touch the hotkey.
        let other = U256::from(1_005);
        SubtensorModule::lending_return_stake(netuid, &trader(), &other, AlphaBalance::ZERO);
        assert!(!SubtensorModule::hotkey_account_exists(&other));
    });
}

#[test]
fn the_sale_value_after_a_lift_is_the_quote_on_the_thinner_pool_and_changes_nothing() {
    new_test_ext(1).execute_with(|| {
        let netuid = pool_subnet();
        let (tao, lifted) = (5_000 * RAO, 50_000 * RAO);
        let alpha = 300_000 * RAO;
        let before = (
            pool(netuid),
            issuance(netuid),
            SubnetAlphaOut::<Test>::get(netuid),
            balance(&subnet_account(netuid)),
        );
        let on_the_pool_now = quote_sell(netuid, alpha);
        let after_lift = SubtensorModule::lending_sim_sell_after_lift(
            netuid,
            TaoBalance::from(tao),
            AlphaBalance::from(lifted),
            AlphaBalance::from(alpha),
        )
        .to_u64();
        // The simulation changed nothing.
        assert_eq!(
            before,
            (
                pool(netuid),
                issuance(netuid),
                SubnetAlphaOut::<Test>::get(netuid),
                balance(&subnet_account(netuid)),
            )
        );
        // The thinner pool pays less for the same alpha.
        assert!(after_lift < on_the_pool_now);
        // It is the swap's quote on the pool the lift leaves.
        assert_ok!(SubtensorModule::lending_lift(
            netuid,
            &trader(),
            TaoBalance::from(tao),
            AlphaBalance::from(lifted)
        ));
        assert_eq!(quote_sell(netuid, alpha), after_lift);
        // A lift of nothing is the pool as it is.
        assert_eq!(
            SubtensorModule::lending_sim_sell_after_lift(
                netuid,
                TaoBalance::ZERO,
                AlphaBalance::ZERO,
                AlphaBalance::from(alpha),
            )
            .to_u64(),
            after_lift
        );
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
        let quoted = quote_sell(netuid, alpha);

        let (sold, paid) = SubtensorModule::lending_sell(netuid, AlphaBalance::from(alpha))
            .expect("the sale runs");

        // The pool took all of the alpha and paid the swap's own quote for it.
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
        // The reserve paid the sale and the block author's fee. The TAO of the sale stays
        // on the subnet account for the caller to burn.
        let author_fee = balance(&author()) - author_before;
        assert!(author_fee > 0);
        assert_eq!(tao_after, tao - quoted - author_fee);
        assert_eq!(balance(&subnet_account(netuid)), held - author_fee);

        // A sale of nothing does nothing.
        let before = (pool(netuid), issuance(netuid));
        assert_eq!(
            SubtensorModule::lending_sell(netuid, AlphaBalance::ZERO),
            Ok((AlphaBalance::ZERO, TaoBalance::ZERO))
        );
        assert_eq!((pool(netuid), issuance(netuid)), before);
        // A subnet that does not exist sells nothing.
        assert!(SubtensorModule::lending_sell(NetUid::from(77), AlphaBalance::from(RAO)).is_err());
    });
}
