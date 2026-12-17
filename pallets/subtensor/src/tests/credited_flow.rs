#![allow(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]
use super::{gamma, mock::*};
use crate::*;
use frame_support::{assert_ok, weights::WeightMeter};
use sp_core::U256;
use substrate_fixed::types::{I96F32, U64F64, U96F32};
use subtensor_runtime_common::NetUid;

fn start() -> NetUid {
    let net = NetUid::from(11);
    NetworksAdded::<Test>::insert(net, true);
    System::set_block_number(0);
    SubtensorModule::start_flow();
    net
}
fn mass(net: NetUid) -> f64 {
    SubtensorModule::credited_flow(net).1.to_num()
}
#[test]
fn mixed_ages_partial_exit_and_round_trip() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let a = U256::from(23);
        SubtensorModule::flow_buy(net, &a, 1000.into());
        System::set_block_number(MONTH_BLOCKS);
        SubtensorModule::flow_buy(net, &a, 1000.into());
        let expected = 1000.0 * (1.0 + (-1.5_f64).exp());
        assert!((mass(net) - expected).abs() < 0.01);
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &U256::from(77),
            &a,
            net,
            1000000.into(),
        );
        let left = SubtensorModule::total_coldkey_alpha_on_subnet(&a, net);
        assert!(u64::from(left) > 0);
        SubtensorModule::flow_sell(net, &a, left, 900.into());
        assert!((mass(net) - expected / 2.0).abs() < 0.01);
        assert_eq!(FlowNet::<Test>::get(net), 706);
        let b = U256::from(24);
        let before = SubtensorModule::credited_flow(net);
        SubtensorModule::flow_buy(net, &b, 1000.into());
        SubtensorModule::flow_sell(net, &b, 500.into(), 1000.into());
        assert_eq!(SubtensorModule::credited_flow(net), before);
    });
}
#[test]
fn lock_exposure_toggle_transfer_and_relock_follow_the_purchase() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        assert_eq!(UnlockRate::<Test>::get(), 934_866);
        assert_eq!(MaturityRate::<Test>::get(), 311_622);
        let a = U256::from(23);
        let h = U256::from(77);
        let b = U256::from(24);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 1_000_000.into());
        SubtensorModule::flow_buy(net, &a, 1000.into());
        assert_ok!(SubtensorModule::do_lock_stake(
            &a,
            net,
            &h,
            1_000_000.into()
        ));
        let expected = 1000.0 * 432000.0 / 1366866.0;
        assert!((mass(net) - expected).abs() < 0.001);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, true));
        assert!((mass(net) - expected).abs() < 0.001);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, false));
        assert!((mass(net) - expected).abs() < 0.001);
        System::set_block_number(MONTH_BLOCKS);
        let aged = mass(net);
        assert!((aged - expected * (-1.5f64).exp()).abs() < 0.001);
        assert_ok!(SubtensorModule::do_lock_stake(&a, net, &h, 100_000.into()));
        assert_eq!(mass(net), aged);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&b, net, true));
        // Custody may still hold mass from a partially unlocked position.
        SubtensorModule::flow_pledge(net, &a, 250_000.into(), 1_000_000.into(), false);
        SubtensorModule::flow_pledge(net, &a, 250_000.into(), 750_000.into(), true);
        SubtensorModule::flow_transfer(net, &a, &b, None);
        assert!(!FlowPosition::<Test>::contains_key(net, a));
        assert!((mass(net) - aged).abs() < 0.001);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&b, net, false));
        assert!((mass(net) - aged).abs() < 0.001);
        SubtensorModule::flow_release(net, &b, true);
        SubtensorModule::flow_release(net, &b, false);
        assert!((mass(net) - aged).abs() < 0.001);
    });
}

#[test]
fn owner_cut_earns_no_waiver_and_double_credit_follows_toggle() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let a = U256::from(23);
        let h = U256::from(77);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        SubnetOwner::<Test>::insert(net, a);
        SubnetOwnerHotkey::<Test>::insert(net, h);
        OwnerCutAutoLockEnabled::<Test>::insert(net, true);
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 2_000_000.into());
        FlowPerpetualLockBonusBps::<Test>::put(10_000);
        SubtensorModule::flow_buy(net, &a, 1000.into());
        SubtensorModule::auto_lock_owner_cut(net, 1_000_000.into());
        assert_eq!(mass(net), 1000.0);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, true));
        assert_ok!(SubtensorModule::do_lock_stake(
            &a,
            net,
            &h,
            1_000_000.into()
        ));
        let upfront: f64 = 1000.0 * 934_866.0 / 1_366_866.0;
        let before = SubtensorModule::credited_flow(net);
        assert!((before.2.to_num::<f64>() - upfront - upfront.floor()).abs() < 0.001);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, false));
        let after = SubtensorModule::credited_flow(net);
        assert_eq!(before.1, after.1);
        assert!((after.2.to_num::<f64>() - upfront).abs() < 0.001);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, true));
        assert_eq!(SubtensorModule::credited_flow(net), before);
    });
}

#[test]
fn double_credit_unlock_and_sale_remove_the_bonus() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let a = U256::from(23);
        FlowPerpetualLockBonusBps::<Test>::put(10_000);
        SubtensorModule::flow_buy(net, &a, 1000.into());
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, true));
        SubtensorModule::flow_lock(net, &a, 1000.into(), 1000.into());
        assert_eq!(SubtensorModule::credited_flow(net).0, 1683);
        FlowDecayingLockBonusBps::<Test>::put(10_000);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, false));
        System::set_block_number(MONTH_BLOCKS);
        SubtensorModule::flow_sell(net, &a, 1000.into(), 1000.into());
        assert!(SubtensorModule::credited_flow(net).2 <= I96F32::default());
        assert_eq!(SubtensorModule::credited_flow(net).0, -394);
    });
}

#[test]
fn dump_then_rebuy_and_lock_cannot_beat_holding() {
    use subtensor_swap_interface::SwapHandler;
    let timeline = |rebuy: bool| {
        new_test_ext(1).execute_with(|| {
            let net = gamma::gamma_subnet();
            let owner = U256::from(3);
            let hot = U256::from(4);
            add_balance_to_coldkey_account(&owner, (2 * gamma::TAO).into());
            SubtensorModule::start_flow();
            let buy = |paid| {
                SubtensorModule::stake_into_subnet(
                    &hot,
                    &owner,
                    net,
                    paid,
                    <Test as Config>::SwapInterface::max_price(),
                    true,
                )
                .unwrap()
            };
            let alpha = buy(gamma::TAO.into());
            let dump_at = System::block_number() + MONTH_BLOCKS;
            System::set_block_number(dump_at);
            if rebuy {
                let proceeds = SubtensorModule::unstake_from_subnet(
                    &hot,
                    &owner,
                    &owner,
                    net,
                    alpha,
                    <Test as Config>::SwapInterface::min_price(),
                    true,
                    false,
                )
                .unwrap();
                let bought = buy(proceeds);
                let before = SubtensorModule::credited_flow(net);
                assert_ok!(SubtensorModule::do_lock_stake(&owner, net, &hot, bought));
                assert!(SubtensorModule::credited_flow(net).2 > before.2);
            }
            [
                0,
                1,
                MONTH_BLOCKS / 2,
                MONTH_BLOCKS,
                2 * MONTH_BLOCKS,
                30 * MONTH_BLOCKS,
            ]
            .map(|dt| {
                System::set_block_number(dump_at + dt);
                SubtensorModule::credited_flow(net).2
            })
        })
    };
    let held = timeline(false);
    let traded = timeline(true);
    assert!(traded[0] < held[0]);
    for (actual, control) in traded.into_iter().zip(held) {
        assert!(actual <= control, "{actual:?} > {control:?}");
    }
}

#[test]
fn migration_registration_reuse_and_no_timer() {
    new_test_ext(1).execute_with(|| {
        let n = start();
        let a = U256::from(12);
        SubtensorModule::flow_buy(n, &a, 1000.into());
        System::set_block_number(100 * MONTH_BLOCKS);
        SubtensorModule::start_flow();
        assert_eq!(FlowStartBlock::<Test>::get(), Some(1));
        assert_eq!(FlowNet::<Test>::get(n), 1000);
        assert!(!FlowGateEnabled::<Test>::get());
        let new = add_dynamic_network(&U256::from(2), &a);
        assert!(FlowNet::<Test>::contains_key(new));
        SubtensorModule::flow_buy(new, &a, 123.into());
        assert!(FlowNetLast::<Test>::contains_key(new));
        assert_ok!(SubtensorModule::do_dissolve_network(new));
        assert!(!FlowNetLast::<Test>::contains_key(new));
        assert!(SubtensorModule::remove_network_map_parameters(
            new,
            &mut WeightMeter::new()
        ));
        SubtensorModule::init_flow(new);
        assert_eq!(FlowNet::<Test>::get(new), 0);
        assert_eq!(mass(new), 0.0);
        assert!(!FlowPosition::<Test>::contains_key(new, a));
    });
}
#[test]
fn gamma_burn_and_short_proceeds_are_immediate() {
    new_test_ext(1).execute_with(|| {
        let n = gamma::gamma_subnet();
        SubtensorModule::start_flow();
        let old = SubnetTaoFlow::<Test>::get(n);
        gamma::mint(n, 3, 4, gamma::TAO);
        let paid = i128::from(SubnetTaoFlow::<Test>::get(n) - old);
        assert!(paid > 0);
        assert_eq!(FlowNet::<Test>::get(n), paid);
        assert_eq!(mass(n), 0.0);
        let proceeds = SubtensorModule::lending_mint_and_sell(n, gamma::TAO.into()).unwrap();
        assert!(u64::from(proceeds) > 0);
        assert_eq!(
            FlowNet::<Test>::get(n),
            paid - i128::from(u64::from(proceeds))
        );
        let opened = SubtensorModule::flow_clock();
        let (_, fill) =
            SubtensorModule::lending_buy_and_burn_deposited(n, proceeds, gamma::TAO.into(), true)
                .unwrap();
        SubtensorModule::flow_cover(n, u64::from(fill), u64::from(proceeds), opened);
        assert_eq!(
            FlowNet::<Test>::get(n),
            paid - i128::from(u64::from(proceeds)) + i128::from(u64::from(fill.min(proceeds)))
        );
        assert_eq!(mass(n), u64::from(fill) as f64);
    });
}

fn gate_subnets() -> [NetUid; 3] {
    let nets = [11, 12, 13].map(NetUid::from);
    for (net, price) in nets.into_iter().zip([1, 2, 4]) {
        NetworksAdded::<Test>::insert(net, true);
        SubnetMechanism::<Test>::insert(net, 1);
        SubnetMovingPrice::<Test>::insert(net, I96F32::from_num(price));
    }
    System::set_block_number(1);
    SubtensorModule::set_emission_bar_rank(2);
    nets
}

#[test]
fn disabled_flow_gate_reproduces_508_price_emissions_bit_for_bit() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        let emit = || SubtensorModule::get_subnet_block_emissions(&nets, U96F32::from_num(1000));
        let price = emit();
        let bar = EmissionGateBar::<Test>::get();
        assert_eq!(bar, U64F64::from_num(2) / U64F64::from_num(7));
        SubtensorModule::start_flow();
        SubtensorModule::flow_out(high, 100.into());
        SubtensorModule::flow_out(mid, 101.into());
        SubtensorModule::flow_out(low, 10000.into());
        assert_eq!(emit(), price);
        assert_eq!(EmissionGateBar::<Test>::get(), bar);

        // Enabling the flow gate switches to the pure rank sigmoid and does not touch EmissionGateBar.
        FlowGateEnabled::<Test>::put(true);
        EmissionGateBar::<Test>::kill();
        let gated = SubtensorModule::get_shares(&nets);
        assert_eq!(EmissionGateBar::<Test>::get(), U64F64::default());
        assert!(
            gated
                .values()
                .copied()
                .fold(U64F64::default(), |a, b| a + b)
                > U64F64::from_num(0.999999)
        );
    });
}

#[test]
fn flow_reverses_rank_but_keeps_each_subnets_own_price_weight() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        let price = SubtensorModule::get_shares(&nets);
        SubtensorModule::start_flow();
        SubtensorModule::flow_in(low, 1.into());
        // The largest net inflow is still unmatured, so high ranks last.
        SubtensorModule::flow_buy(high, &U256::from(23), 1000.into());
        SubtensorModule::flow_out(high, 1.into());
        FlowGateEnabled::<Test>::put(true);
        FlowGateTemperature::<Test>::put(U64F64::from_num(1));
        let flow = SubtensorModule::get_shares(&nets);
        assert!(flow[&low] > price[&low]);
        assert!(flow[&high] < price[&high]);
        // K = 2, T = 1: ranks are low=1, mid=2, high=3.
        let g1 = 1.0 / (1.0 + (-1.0_f64).exp());
        let g2 = 0.5_f64;
        let g3 = 1.0 / (1.0 + (1.0_f64).exp());
        let denom = 1.0 * g1 + 2.0 * g2 + 4.0 * g3;
        for (net, expected) in [
            (low, (1.0 * g1) / denom),
            (mid, (2.0 * g2) / denom),
            (high, (4.0 * g3) / denom),
        ] {
            assert!((flow[&net].to_num::<f64>() - expected).abs() < 1e-6);
        }
    });
}

#[test]
fn tied_and_zero_flows_rank_by_ascending_netuid() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        FlowGateEnabled::<Test>::put(true);
        FlowGateTemperature::<Test>::put(U64F64::from_num(0.25));
        let tied = SubtensorModule::get_shares(&[high, mid, low]);
        assert!(tied[&low] > tied[&high]);
        for net in nets {
            SubtensorModule::flow_out(net, 10.into());
        }
        assert_eq!(SubtensorModule::get_shares(&nets), tied);
        SubtensorModule::flow_in(low, 2.into());
        SubtensorModule::flow_in(mid, 1.into());
        assert_eq!(SubtensorModule::get_shares(&nets), tied);
    });
}

#[test]
fn flag_off_uses_508_quantile_bar_and_refresh_interval_while_flag_on_uses_rank_sigmoid() {
    new_test_ext(1).execute_with(|| {
        let nets @ [_, _, high] = gate_subnets();
        SubtensorModule::set_emission_bar_rank(0);
        SubtensorModule::set_emission_bar_quantile(U64F64::from_num(0.75));
        FlowGateEnabled::<Test>::put(false);
        SubtensorModule::get_shares(&nets);
        let bar = EmissionGateBar::<Test>::get();
        assert_eq!(bar, U64F64::from_num(2) / U64F64::from_num(7));
        SubnetMovingPrice::<Test>::insert(high, I96F32::from_num(13));
        System::set_block_number(359);
        SubtensorModule::get_shares(&nets);
        assert_eq!(EmissionGateBar::<Test>::get(), bar);
        System::set_block_number(360);
        SubtensorModule::get_shares(&nets);
        assert_eq!(EmissionGateBar::<Test>::get(), U64F64::from_num(0.8125));

        // With FlowGateEnabled on, EmissionGateBar is not recomputed.
        EmissionGateBar::<Test>::kill();
        FlowGateEnabled::<Test>::put(true);
        SubtensorModule::get_shares(&nets);
        assert_eq!(EmissionGateBar::<Test>::get(), U64F64::default());
    });
}

#[test]
fn rank_sigmoid_properties_extremes_and_fallback() {
    new_test_ext(1).execute_with(|| {
        // g(K) == 0.5 exactly across temperatures and K values.
        let half = U64F64::from_bits(1u128 << 63);
        let default_t = FlowGateTemperature::<Test>::get();
        for k in [1u64, 32, 48, 100] {
            for t in [
                U64F64::from_bits(1),
                U64F64::from_num(1),
                default_t,
                U64F64::from_num(10_000),
                U64F64::max_value(),
            ] {
                assert_eq!(SubtensorModule::flow_multiplier(k, k, t), half);
            }
        }

        // Monotone non-increasing in rank for K = 0, 1, 48 and various T.
        for k in [0u64, 1, 48] {
            for t in [
                U64F64::from_bits(1),
                U64F64::from_num(0.5),
                default_t,
                U64F64::from_num(1000),
            ] {
                let mut prev = SubtensorModule::flow_multiplier(1, k, t);
                for r in 2..=150 {
                    let cur = SubtensorModule::flow_multiplier(r, k, t);
                    assert!(
                        cur <= prev,
                        "non-monotone at k={k} t={t} r={r}: {cur} > {prev}"
                    );
                    prev = cur;
                }
            }
        }

        // Huge T gives price-proportional emission.
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        SubtensorModule::flow_in(low, 100.into());
        SubtensorModule::flow_in(mid, 50.into());
        FlowGateEnabled::<Test>::put(true);
        FlowGateTemperature::<Test>::put(U64F64::from_num(1_000_000));
        let flat = SubtensorModule::get_shares(&nets);
        let raw_price = SubtensorModule::get_shares_price_ema(&nets);
        for net in nets {
            assert!((flat[&net].to_num::<f64>() - raw_price[&net].to_num::<f64>()).abs() < 1e-5);
        }

        // Tiny T gives a hard top-K cutoff (rank < K passes 1, rank == K passes 0.5, rank > K passes 0).
        // With K = 2 and ranks low=1 (price 1), mid=2 (price 2), high=3 (price 4):
        // weighted = low: 1*1=1, mid: 2*0.5=1, high: 4*0=0 -> normalized 0.5, 0.5, 0.
        FlowGateTemperature::<Test>::put(U64F64::from_bits(1));
        let hard = SubtensorModule::get_shares(&nets);
        assert_eq!(hard[&high], U64F64::default());
        assert!((hard[&low].to_num::<f64>() - 0.5).abs() < 1e-9);
        assert!((hard[&mid].to_num::<f64>() - 0.5).abs() < 1e-9);

        // Zero-denominator fallback: K = 0 with tiny T makes g(r) = 0 for all r >= 1,
        // so ungated price shares are restored and no emission is stranded.
        SubtensorModule::set_emission_bar_rank(0);
        FlowGateTemperature::<Test>::put(U64F64::from_bits(1));
        let fallback = SubtensorModule::get_shares(&nets);
        assert_eq!(fallback, raw_price);
    });
}

#[test]
fn real_swaps_and_transfers_preserve_age_until_sale() {
    use subtensor_swap_interface::SwapHandler;
    new_test_ext(1).execute_with(|| {
        let n = gamma::gamma_subnet();
        let a = U256::from(3);
        let h = U256::from(4);
        let b = U256::from(88);
        let k = U256::from(89);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&b, &k));
        add_balance_to_coldkey_account(&a, (2 * gamma::TAO).into());
        SubtensorModule::start_flow();
        let alpha = SubtensorModule::stake_into_subnet(
            &h,
            &a,
            n,
            gamma::TAO.into(),
            <Test as Config>::SwapInterface::max_price(),
            true,
        )
        .unwrap();
        assert_eq!(SubtensorModule::credited_flow(n).2, I96F32::default());
        System::set_block_number(System::block_number() + MONTH_BLOCKS);
        let before = SubtensorModule::credited_flow(n);
        assert!(before.2 > I96F32::default());
        assert_ok!(SubtensorModule::transfer_stake_within_subnet(
            &a, &h, &b, &k, n, alpha
        ));
        assert_eq!(SubtensorModule::credited_flow(n), before);
        assert!(!FlowPosition::<Test>::contains_key(n, a));
        assert!(FlowPosition::<Test>::contains_key(n, b));
        let paid = SubtensorModule::unstake_from_subnet(
            &k,
            &b,
            &b,
            n,
            alpha,
            <Test as Config>::SwapInterface::min_price(),
            true,
            false,
        )
        .unwrap();
        let (net, u, r) = SubtensorModule::credited_flow(n);
        assert_eq!(net, before.0 - i128::from(u64::from(paid)));
        assert_eq!(u, U64F64::default());
        // The full sale debits current proceeds, while the purchase aged.
        assert!(r < I96F32::default());
        assert_eq!(r, I96F32::from_num(net));
    });
}

#[test]
fn shared_decay_is_lazy_and_liquid_mass_also_matures() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        assert_eq!(FlowDecayRate::<Test>::get(), 432_000);
        let owner = U256::from(23);
        SubtensorModule::flow_buy(net, &owner, 1_000_000.into());
        let raw = FlowUnmatured::<Test>::get(net);
        System::set_block_number(216_000);
        let (n, u, r) = SubtensorModule::credited_flow(net);
        assert_eq!(n, 606_530);
        assert!((u.to_num::<f64>() - 1e6 * (-1.5_f64).exp()).abs() < 0.001);
        assert_eq!(r, I96F32::from_num(n) - I96F32::from_num(u));
        assert_eq!(FlowNet::<Test>::get(net), 1_000_000);
        assert_eq!(FlowUnmatured::<Test>::get(net), raw);
        assert_eq!(FlowNetLast::<Test>::get(net), U64F64::default());
        SubtensorModule::flow_buy(net, &owner, 7.into());
        assert_eq!(FlowNet::<Test>::get(net), n + 7);
        assert_eq!(
            SubtensorModule::credited_flow(net).1,
            u + U64F64::from_num(7)
        );
        assert_eq!(SubtensorModule::credited_flow(net).2, r);
    });
}

#[test]
fn rate_changes_preserve_elapsed_time_for_untouched_positions() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let owner = U256::from(23);
        SubtensorModule::flow_buy(net, &owner, 1_000_000.into());
        System::set_block_number(108_000);
        let before = SubtensorModule::credited_flow(net);
        SubtensorModule::set_flow_decay_rate(20_000);
        SubtensorModule::set_flow_maturity_rate(40_000);
        assert_eq!(SubtensorModule::credited_flow(net), before);
        System::set_block_number(118_000);
        assert_eq!(SubtensorModule::credited_flow(net).0, 472_366);
        assert!((mass(net) - 223130.160).abs() < 0.01);
        SubtensorModule::flow_sell(net, &owner, 500.into(), 10.into());
        assert_eq!(mass(net), 0.0);
        assert_eq!(FlowNet::<Test>::get(net), 472_356);
    });
}

#[test]
fn negative_flow_recovers_and_extreme_signed_nets_decay_safely() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        SubtensorModule::flow_out(net, 1_000_000_000_000u64.into());
        System::set_block_number(2 * MONTH_BLOCKS);
        let (n, _, r) = SubtensorModule::credited_flow(net);
        assert_eq!(n, -367_879_441_171);
        assert_eq!(r, I96F32::from_num(n));
        System::set_block_number(60 * MONTH_BLOCKS);
        assert_eq!(SubtensorModule::credited_flow(net).2, I96F32::default());
        System::set_block_number(0);
        for extreme in [i128::MIN, i128::MAX] {
            FlowNet::<Test>::insert(net, extreme);
            assert_eq!(SubtensorModule::credited_flow(net).0, extreme);
            System::set_block_number(2 * MONTH_BLOCKS);
            let projected = SubtensorModule::credited_flow(net).0;
            assert!((projected as f64 / extreme as f64 - (-1.0_f64).exp()).abs() < 1e-9);
            System::set_block_number(0);
        }
    });
}

#[test]
fn gate_uses_decayed_flow_instead_of_raw_net() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        FlowGateEnabled::<Test>::put(true);
        FlowGateTemperature::<Test>::put(U64F64::from_num(0.5));
        SubtensorModule::flow_in(high, 1000.into());
        System::set_block_number(1 + 2 * MONTH_BLOCKS);
        SubtensorModule::flow_in(low, 500.into());
        SubtensorModule::flow_in(mid, 400.into());
        assert_eq!(FlowNet::<Test>::get(high), 1000);
        let shares = SubtensorModule::get_shares(&nets);
        assert!(shares[&low] > shares[&high]);
    });
}

#[test]
fn gamma_double_credit_counts_only_the_fill_once_across_a_round_trip() {
    new_test_ext(1).execute_with(|| {
        let net = gamma::gamma_subnet();
        SubtensorModule::start_flow();
        FlowBurnBonusBps::<Test>::put(10_000);
        let old = SubnetTaoFlow::<Test>::get(net);
        let minted = gamma::mint(net, 3, 4, gamma::TAO);
        let held = SubtensorModule::credited_flow(net);
        assert_eq!(held.0, {
            let fill = i128::from(SubnetTaoFlow::<Test>::get(net) - old);
            2 * fill
        });
        let a = U256::from(3);
        let h = U256::from(4);
        assert_ok!(SubtensorModule::withdraw_gamma(
            RuntimeOrigin::signed(a),
            h,
            net,
            minted
        ));
        assert_ok!(SubtensorModule::deposit_gamma(
            RuntimeOrigin::signed(a),
            h,
            net,
            minted,
            None
        ));
        assert_eq!(SubtensorModule::credited_flow(net), held);
    });
}

#[test]
fn disabled_flow_leader_has_no_slot_and_extreme_tail_stays_small() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        FlowGateEnabled::<Test>::put(true);
        SubtensorModule::flow_in(low, 1000.into());
        SubnetEmissionEnabled::<Test>::insert(low, false);
        let shares = SubtensorModule::get_shares(&nets);
        let control = SubtensorModule::get_shares(&[mid, high]);
        assert_eq!(shares[&mid], control[&mid]);
        assert_eq!(shares[&low], U64F64::default());
        FlowGateEnabled::<Test>::put(false);
        EmissionGateBar::<Test>::put(U64F64::from_num(1));
        let mut tail = std::collections::BTreeMap::from([
            (mid, U64F64::from_num(1)),
            (high, U64F64::from_bits(1)),
        ]);
        SubtensorModule::apply_emission_gate(&mut tail);
        assert_eq!(tail[&high], U64F64::default());
    });
}

#[test]
fn escrow_uses_live_total_and_dissolving_positions_cannot_move() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let escrow = SubtensorModule::get_beta_escrow_account_id();
        SubtensorModule::flow_buy(net, &escrow, 1000.into());
        SubnetBasketLiveAlpha::<Test>::insert(net, 750);
        SubtensorModule::flow_sell(net, &escrow, 250.into(), 250.into());
        assert_eq!(mass(net), 750.0);
        SubnetState::<Test>::insert(net, SubnetLifecycleState::Dissolving);
        SubtensorModule::flow_transfer(net, &escrow, &U256::from(23), None);
        assert!(FlowPosition::<Test>::contains_key(net, escrow));
    });
}

#[test]
fn collateral_dust_exit_cannot_mature_the_pledge() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let a = U256::from(23);
        let h = U256::from(77);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 1_000_000.into());
        SubtensorModule::flow_buy(net, &a, 1_000_000_000.into());
        assert_ok!(SubtensorModule::lending_take_stake(
            net,
            &a,
            &h,
            999_999.into()
        ));
        assert_eq!(mass(net), 1e9);
        SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 1.into());
        SubtensorModule::flow_sell(net, &a, 1.into(), 1000.into());
        assert!((mass(net) - 999_999_000.0).abs() < 0.01);
        assert_ok!(SubtensorModule::lending_return_stake(
            net,
            &a,
            &h,
            999_999.into()
        ));
        assert!((mass(net) - 999_999_000.0).abs() < 0.01);
        assert_ok!(SubtensorModule::lending_take_stake(
            net,
            &a,
            &h,
            999_999.into()
        ));
        SubtensorModule::flow_retire_collateral(net, &a, 999_999, 999_999, false);
        assert_eq!(mass(net), 0.0);
    });
}

#[test]
fn burn_and_recycle_immediately_mature_and_replace_stake_bonus() {
    for burn in [true, false] {
        new_test_ext(1).execute_with(|| {
            let net = gamma::gamma_subnet();
            SubtensorModule::start_flow();
            let a = U256::from(3);
            let h = U256::from(4);
            assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 1_000_000.into());
            SubtensorModule::flow_buy(net, &a, 1000.into());
            if burn {
                assert_ok!(SubtensorModule::do_burn_alpha(
                    RuntimeOrigin::signed(a),
                    h,
                    1_000_000.into(),
                    net
                ));
                assert_eq!(mass(net), 0.0);
            } else {
                FlowBurnBonusBps::<Test>::put(5000);
                assert_ok!(SubtensorModule::do_recycle_alpha(
                    RuntimeOrigin::signed(a),
                    h,
                    1_000_000.into(),
                    net
                ));
                assert_eq!(mass(net), 0.0);
            }
            assert_eq!(FlowNet::<Test>::get(net), if burn { 1000 } else { 1500 });
            assert!(!FlowPosition::<Test>::contains_key(net, a));
        });
    }
}

#[test]
fn gate_and_exit_charge_for_their_storage_reads() {
    use frame_support::weights::constants::RocksDbWeight;
    new_test_ext(1).execute_with(|| {
        let db = RocksDbWeight::get();
        TotalNetworks::<Test>::put(128);
        FlowGateEnabled::<Test>::put(true);
        assert!(SubtensorModule::flow_gate_weight().all_gte(db.reads(8 + 4 * 128)));
        use frame_support::dispatch::GetDispatchInfo;
        let weight = |netuid| {
            RuntimeCall::SubtensorModule(crate::Call::remove_stake {
                hotkey: U256::from(4),
                netuid,
                amount_unstaked: 1000.into(),
            })
            .get_dispatch_info()
            .call_weight
        };
        assert_eq!(
            weight(NetUid::from(1)),
            weight(NetUid::ROOT).saturating_add(db.reads_writes(22, 4))
        );
    });
}

#[test]
fn flow_start_preserves_staggered_conviction_aggregates() {
    new_test_ext(1).execute_with(|| {
        let net = NetUid::from(11);
        NetworksAdded::<Test>::insert(net, true);
        let a = U256::from(23);
        let b = U256::from(24);
        let h = U256::from(77);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        for (account, block, amount) in [(a, 1, 10_000_000u64), (b, 216_001, 1_000_000)] {
            System::set_block_number(block);
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &account, net, amount.into());
            assert_ok!(SubtensorModule::do_lock_stake(
                &account,
                net,
                &h,
                amount.into()
            ));
        }
        SubtensorModule::start_flow();
        System::set_block_number(216_002);
        for account in [a, b] {
            assert_ok!(SubtensorModule::do_set_perpetual_lock(&account, net, true));
        }
        assert!(
            DecayingHotkeyLock::<Test>::get(net, h).is_none_or(|x| u64::from(x.locked_mass) <= 1)
        );
    });
}

#[test]
fn registration_burn_and_cover_scales_are_independent() {
    new_test_ext(1).execute_with(|| {
        let net = gamma::gamma_subnet();
        SubtensorModule::start_flow();
        let a = U256::from(3);
        let h = U256::from(4);
        add_balance_to_coldkey_account(&a, (3 * gamma::TAO).into());
        FlowBurnBonusBps::<Test>::put(5000);
        let old = SubnetTaoFlow::<Test>::get(net);
        SubtensorModule::pay_registration_with_result(
            net,
            &h,
            &a,
            gamma::TAO.into(),
            0.into(),
            false,
        )
        .unwrap();
        let paid = SubnetTaoFlow::<Test>::get(net) - old;
        assert!(paid > 0);
        let before = SubtensorModule::credited_flow(net);
        assert_eq!(before.0, i128::from(paid) + i128::from(paid) / 2);
        assert_eq!(mass(net), 0.0);
        FlowCoverCapBps::<Test>::put(2500);
        SubtensorModule::flow_cover(net, 1000, 800, SubtensorModule::flow_clock());
        assert_eq!(mass(net), 200.0);
        assert_eq!(SubtensorModule::credited_flow(net).2, before.2);
    });
}

#[test]
fn double_credit_real_buy_lock_unlock_and_exit_cannot_beat_holding() {
    use subtensor_swap_interface::SwapHandler;
    new_test_ext(1).execute_with(|| {
        let net = gamma::gamma_subnet();
        let owner = U256::from(3);
        let hot = U256::from(4);
        add_balance_to_coldkey_account(&owner, (2 * gamma::TAO).into());
        SubtensorModule::start_flow();
        FlowPerpetualLockBonusBps::<Test>::put(10_000);
        let alpha = SubtensorModule::stake_into_subnet(
            &hot,
            &owner,
            net,
            gamma::TAO.into(),
            <Test as Config>::SwapInterface::max_price(),
            true,
        )
        .unwrap();
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&owner, net, true));
        assert_ok!(SubtensorModule::do_lock_stake(&owner, net, &hot, alpha));
        let (n, u, _) = SubtensorModule::credited_flow(net);
        let fill = FlowNet::<Test>::get(net);
        assert_eq!(n, fill + (U64F64::from_num(fill) - u).to_num::<i128>());
        FlowDecayingLockBonusBps::<Test>::put(10_000);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&owner, net, false));
        let start = System::block_number();
        for dt in [MONTH_BLOCKS, 24 * 934_866] {
            System::set_block_number(start + dt);
            let held = SubtensorModule::credited_flow(net);
            let available = SubtensorModule::available_to_unstake(&owner, net);
            assert!(u64::from(available) > 0);
            SubtensorModule::unstake_from_subnet(
                &hot,
                &owner,
                &owner,
                net,
                available,
                <Test as Config>::SwapInterface::min_price(),
                true,
                false,
            )
            .unwrap();
            assert!(SubtensorModule::credited_flow(net).2 <= held.2);
        }
        assert!(!FlowPosition::<Test>::contains_key(net, owner));
        assert!(SubtensorModule::credited_flow(net).2 <= I96F32::default());
    });
}

#[test]
fn extreme_bonuses_saturate_and_immediate_sales_never_keep_bonus() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let a = U256::from(42);
        FlowStakeBonusBps::<Test>::put(u64::MAX);
        SubtensorModule::flow_buy(net, &a, u64::MAX.into());
        assert_eq!(SubtensorModule::credited_flow(net).2, I96F32::default());
        SubtensorModule::flow_sell(net, &a, 2.into(), u64::MAX.into());
        assert_eq!(SubtensorModule::credited_flow(net).2, I96F32::default());
        FlowPerpetualLockBonusBps::<Test>::put(u64::MAX);
        SubtensorModule::flow_buy(net, &a, u64::MAX.into());
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, true));
        SubtensorModule::flow_lock(net, &a, 1.into(), 1.into());
        assert!(SubtensorModule::credited_flow(net).0 > i128::from(u64::MAX));
        SubtensorModule::flow_sell(net, &a, 1.into(), u64::MAX.into());
        assert_eq!(SubtensorModule::credited_flow(net).0, 0);
        FlowBurnBonusBps::<Test>::put(u64::MAX);
        FlowNet::<Test>::insert(net, i128::MAX - 1);
        SubtensorModule::flow_gamma(net, u64::MAX.into());
        assert_eq!(FlowNet::<Test>::get(net), i128::MAX);
    });
}

#[test]
fn either_lock_guarantees_live_rate_fraction_then_earns_the_remainder() {
    for perpetual in [false, true] {
        new_test_ext(1).execute_with(|| {
            let net = start();
            let a = U256::from(42);
            assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, perpetual));
            UnlockRate::<Test>::put(600_000);
            SubtensorModule::set_flow_decay_rate(200_000);
            SubtensorModule::flow_buy(net, &a, 1_000_000.into());
            SubtensorModule::flow_lock(net, &a, 1.into(), 1.into());
            assert_eq!(mass(net), 250_000.0);
            System::set_block_number(MONTH_BLOCKS);
            let (_, u, r) = SubtensorModule::credited_flow(net);
            assert!((u.to_num::<f64>() - 250_000.0 * (-2.08f64).exp()).abs() < 0.01);
            assert!(
                (r.to_num::<f64>() - 1e6 * (-1.08f64).exp() * (1.0 - 0.25 * (-1f64).exp())).abs()
                    < 1.0
            );
            assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, !perpetual));
            assert_eq!(SubtensorModule::credited_flow(net).2, r);
        });
    }
}

#[test]
fn relock_break_even_tracks_decay_over_unlock_for_both_modes() {
    for perpetual in [false, true] {
        for bps in [4620, 4621] {
            new_test_ext(1).execute_with(|| {
                let net = start();
                let a = U256::from(42);
                assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, perpetual));
                FlowPerpetualLockBonusBps::<Test>::put(bps);
                FlowDecayingLockBonusBps::<Test>::put(bps);
                SubtensorModule::flow_out(net, 1_000_000_000.into());
                SubtensorModule::flow_buy(net, &a, 1_000_000_000.into());
                SubtensorModule::flow_lock(net, &a, 1.into(), 1.into());
                assert_eq!(
                    SubtensorModule::credited_flow(net).2 > I96F32::default(),
                    bps * 934_866 > 432_000 * 10_000
                );
            });
        }
    }
}

#[test]
fn transfer_and_partial_exit_move_earned_and_pending_bonuses_together() {
    for mode in [None, Some(false), Some(true)] {
        new_test_ext(1).execute_with(|| {
            let net = start();
            let a = U256::from(42);
            let b = U256::from(43);
            FlowStakeBonusBps::<Test>::put(5000);
            FlowDecayingLockBonusBps::<Test>::put(5000);
            FlowPerpetualLockBonusBps::<Test>::put(5000);
            SubtensorModule::flow_buy(net, &a, 1_000_000.into());
            if let Some(perpetual) = mode {
                assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, perpetual));
                SubtensorModule::flow_lock(net, &a, 1.into(), 1.into());
            }
            System::set_block_number(MONTH_BLOCKS);
            let before = SubtensorModule::credited_flow(net);
            let base = 1e6 * (-0.5f64).exp() - mass(net);
            assert!((before.2.to_num::<f64>() - 1.5 * base).abs() < 2.0);
            SubtensorModule::flow_transfer_from_total(net, &a, &b, Some(1.into()), Some(2.into()));
            assert_eq!(SubtensorModule::credited_flow(net), before);
            SubtensorModule::flow_sell(net, &b, 1.into(), 100.into());
            let after = SubtensorModule::credited_flow(net);
            assert!((after.0 as f64 - (606_530.0 - 100.0 + 0.25 * base)).abs() < 1.0);
            assert_eq!(after.1, before.1 / 2);
            SubtensorModule::flow_sell(net, &a, 1.into(), 100.into());
            assert_eq!(SubtensorModule::credited_flow(net).0, 606_330);
        });
    }
}

#[test]
fn price_maturity_discount_dormant_cap_fresh_zero_and_convergence() {
    use frame_support::weights::constants::RocksDbWeight;
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        for net in nets {
            SubnetTAO::<Test>::insert(net, TaoBalance::from(1_000_000u64));
        }
        let owner = U256::from(91);
        let moving_before = SubnetMovingPrice::<Test>::get(high);

        // Lambda == 0 is dormant and bit-for-bit unchanged even with U > 0 and tau == 0.
        assert_eq!(FlowPriceMaturityLambda::<Test>::get(), U64F64::default());
        let baseline = SubtensorModule::get_shares_price_ema(&nets);
        SubtensorModule::flow_buy(high, &owner, 2_000_000.into());
        assert_eq!(SubtensorModule::get_shares_price_ema(&nets), baseline);

        // Covers and burns do not enter U_liquid and do not discount effective price.
        SubtensorModule::flow_cover(mid, 1_000_000, 1_000_000, SubtensorModule::flow_clock());
        SubtensorModule::flow_gamma(low, 1_000_000.into());
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));
        let discounted = SubtensorModule::get_shares_price_ema(&nets);
        // High has U = 2M > tau = 1M -> ratio capped at 1 -> factor = 1 - 1*1 = 0 -> share 0.
        assert_eq!(discounted[&high], U64F64::default());
        // Low (1) and mid (2) have U_liquid = 0 -> shares 1/3 and 2/3.
        assert!((discounted[&low].to_num::<f64>() - 1.0 / 3.0).abs() < 1e-9);
        assert!((discounted[&mid].to_num::<f64>() - 2.0 / 3.0).abs() < 1e-9);
        // SubnetMovingPrice storage is untouched.
        assert_eq!(SubnetMovingPrice::<Test>::get(high), moving_before);

        // Failed division (tau == 0) treats ratio as 1 -> factor = max(0, 1 - lambda).
        SubnetTAO::<Test>::insert(low, TaoBalance::ZERO);
        let zero_tau = SubtensorModule::get_shares_price_ema(&nets);
        assert_eq!(zero_tau[&low], U64F64::default());
        assert_eq!(zero_tau[&mid], U64F64::from_num(1));
        SubnetTAO::<Test>::insert(low, TaoBalance::from(1_000_000u64));

        // Fresh pool (U == tau) at lambda = 1 goes to 0, then converges back toward baseline as it matures.
        FlowUnmatured::<Test>::remove(high);
        FlowPosition::<Test>::remove(high, owner);
        SubtensorModule::flow_buy(high, &owner, 1_000_000.into());
        assert_eq!(
            SubtensorModule::get_shares_price_ema(&nets)[&high],
            U64F64::default()
        );
        System::set_block_number(1 + MONTH_BLOCKS);
        let aged = SubtensorModule::get_shares_price_ema(&nets)[&high];
        assert!(aged > U64F64::default() && aged < baseline[&high]);
        System::set_block_number(1 + 60 * MONTH_BLOCKS);
        let matured = SubtensorModule::get_shares_price_ema(&nets);
        assert!((matured[&high].to_num::<f64>() - baseline[&high].to_num::<f64>()).abs() < 1e-9);

        // Weight accounts for active FlowPriceMaturityLambda reads.
        let db = RocksDbWeight::get();
        TotalNetworks::<Test>::put(128);
        FlowGateEnabled::<Test>::put(false);
        let active_weight = SubtensorModule::flow_gate_weight();
        FlowPriceMaturityLambda::<Test>::put(U64F64::default());
        let dormant_weight = SubtensorModule::flow_gate_weight();
        assert!(active_weight.all_gte(dormant_weight.saturating_add(db.reads(2 * 128))));
    });
}

#[test]
fn gamma_emission_conversion_and_mint_with_stake_leave_no_withdrawable_stake() {
    new_test_ext(1).execute_with(|| {
        let src = gamma::gamma_subnet();
        let target = gamma::gamma_subnet();
        SubnetFastMovingPrice::<Test>::insert(target, U64F64::from_num(1));
        SubnetFastMovingPrice::<Test>::insert(src, U64F64::from_num(1));
        let owner = SubnetOwner::<Test>::get(src);
        let hotkey = SubnetOwnerHotkey::<Test>::get(src);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &owner, &hotkey
        ));
        UnconvertedGammaEmission::<Test>::insert(src, target, AlphaBalance::from(gamma::TAO));
        SubtensorModule::start_flow();
        FlowBurnBonusBps::<Test>::put(5_000);

        let stake_before = SubtensorModule::total_coldkey_alpha_on_subnet(&owner, target);
        assert_ok!(SubtensorModule::mint_gamma_emission_share(src, target));
        // Target receives pure burn credit + FlowBurnBonusBps, zero unmatured U, and zero withdrawable stake.
        assert_eq!(
            SubtensorModule::total_coldkey_alpha_on_subnet(&owner, target),
            stake_before
        );
        assert!(SubtensorModule::credited_flow(src).0 < 0);
        let (target_n, target_u, _) = SubtensorModule::credited_flow(target);
        assert!(target_n > 0);
        assert_eq!(target_u, U64F64::default());
        assert!(GammaDeposits::<Test>::get(target, hotkey).is_some());

        // Minting gamma with stake retires U via burn_alpha, leaves zero stake, and adds no second principal.
        let a = U256::from(3);
        let h = U256::from(4);
        let dest_hk = U256::from(5);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, src, gamma::TAO.into());
        SubtensorModule::flow_buy(src, &a, 1_000_000.into());
        let before = SubtensorModule::credited_flow(src);
        assert_ok!(SubtensorModule::do_mint_gamma_with_stake(
            RuntimeOrigin::signed(a),
            h,
            dest_hk,
            src,
            gamma::TAO.into(),
            0.into(),
            None
        ));
        assert_eq!(
            SubtensorModule::total_coldkey_alpha_on_subnet(&a, src),
            AlphaBalance::ZERO
        );
        let after = SubtensorModule::credited_flow(src);
        assert_eq!(after.1, U64F64::default());
        // Principal already counted at buy; burn replaces stake bonus with 50% burn bonus (+500_000).
        assert_eq!(after.0, before.0 + 500_000);
        let moved_gamma = GammaDeposits::<Test>::get(src, dest_hk).unwrap().balance;
        assert_ok!(SubtensorModule::do_move_gamma(
            RuntimeOrigin::signed(a),
            dest_hk,
            h,
            src,
            moved_gamma
        ));
        assert_eq!(SubtensorModule::credited_flow(src), after);
    });
}

#[test]
fn order_swap_transfer_staked_alpha_passes_pre_transfer_total_without_walking_hotkeys() {
    use subtensor_swap_interface::OrderSwapInterface;
    new_test_ext(1).execute_with(|| {
        let net = gamma::gamma_subnet();
        SubtensorModule::start_flow();
        let seller = U256::from(101);
        let seller_hk1 = U256::from(102);
        let seller_hk2 = U256::from(103);
        let escrow = U256::from(104);
        let escrow_hk = U256::from(105);
        let buyer = U256::from(106);
        let buyer_hk = U256::from(107);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &seller,
            &seller_hk1
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &seller,
            &seller_hk2
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &escrow, &escrow_hk
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &buyer, &buyer_hk
        ));
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &seller_hk1,
            &seller,
            net,
            (2 * gamma::TAO).into(),
        );
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &seller_hk2,
            &seller,
            net,
            (2 * gamma::TAO).into(),
        );
        SubtensorModule::flow_buy(net, &seller, (4 * gamma::TAO).into());

        // validate_sender = true: transfers 1/4 of seller's total stake (1 TAO out of 4 TAO across 2 hotkeys).
        assert_ok!(
            <SubtensorModule as OrderSwapInterface<U256>>::transfer_staked_alpha(
                &seller,
                &seller_hk1,
                &escrow,
                &escrow_hk,
                net,
                gamma::TAO.into(),
                true,
                false,
            )
        );
        assert!(FlowPosition::<Test>::contains_key(net, seller));
        assert!(FlowPosition::<Test>::contains_key(net, escrow));
        // Total unmatured mass is conserved (4 TAO).
        assert!((mass(net) - (4 * gamma::TAO) as f64).abs() < 1.0);

        // validate_sender = false (escrow -> buyer): uses pre-transfer `available` in O(1) without walking StakingHotkeys.
        // Transferring half of escrow's balance moves half of escrow's FlowPosition to buyer.
        assert_ok!(
            <SubtensorModule as OrderSwapInterface<U256>>::transfer_staked_alpha(
                &escrow,
                &escrow_hk,
                &buyer,
                &buyer_hk,
                net,
                (gamma::TAO / 2).into(),
                false,
                true,
            )
        );
        assert!(FlowPosition::<Test>::contains_key(net, escrow));
        assert!(FlowPosition::<Test>::contains_key(net, buyer));
        // Transferring the remaining half empties escrow's FlowPosition completely.
        assert_ok!(
            <SubtensorModule as OrderSwapInterface<U256>>::transfer_staked_alpha(
                &escrow,
                &escrow_hk,
                &buyer,
                &buyer_hk,
                net,
                (gamma::TAO / 2).into(),
                false,
                true,
            )
        );
        assert!(!FlowPosition::<Test>::contains_key(net, escrow));
        assert!(FlowPosition::<Test>::contains_key(net, buyer));
        assert!((mass(net) - (4 * gamma::TAO) as f64).abs() < 1.0);
    });
}
