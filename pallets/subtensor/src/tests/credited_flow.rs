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
        let expected = 1000.0 * (1.0 + (-2.0_f64).exp());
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
        assert_eq!(FlowNet::<Test>::get(net), 467);
        let b = U256::from(24);
        let before = SubtensorModule::credited_flow(net);
        SubtensorModule::flow_buy(net, &b, 1000.into());
        SubtensorModule::flow_sell(net, &b, 500.into(), 1000.into());
        assert_eq!(SubtensorModule::credited_flow(net), before);
    });
}
#[test]
fn locking_neither_prepays_nor_pauses_purchase_maturity() {
    for perpetual in [false, true] {
        new_test_ext(1).execute_with(|| {
            let net = start();
            let a = U256::from(23);
            let h = U256::from(77);
            let b = U256::from(24);
            assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 1_000_000.into());
            DecayingLock::<Test>::insert(a, net, !perpetual);
            SubtensorModule::flow_buy(net, &a, 1000.into());
            let before = SubtensorModule::credited_flow(net);
            assert_ok!(SubtensorModule::do_lock_stake(
                &a,
                net,
                &h,
                1_000_000.into()
            ));
            assert_eq!(SubtensorModule::credited_flow(net), before);
            assert_eq!(before.2, I96F32::default());
            System::set_block_number(MONTH_BLOCKS / 2);
            let (n, u, _) = SubtensorModule::credited_flow(net);
            assert_eq!(n, 606);
            assert!((u.to_num::<f64>() - 367.8794).abs() < 0.01);
            SubtensorModule::flow_transfer(net, &a, &b, None);
            assert!(!FlowPosition::<Test>::contains_key(net, a));
            assert_eq!(SubtensorModule::credited_flow(net).1, u);
            System::set_block_number(MONTH_BLOCKS);
            assert!((mass(net) - 135.3353).abs() < 0.01);
            System::set_block_number(2 * MONTH_BLOCKS);
            assert!((mass(net) - 18.3156).abs() < 0.01);
            SubtensorModule::flow_sell(net, &b, 500.into(), 1100.into());
            assert_eq!(mass(net), 0.0);
            assert_eq!(FlowNet::<Test>::get(net), -965);
        });
    }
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
                assert_eq!(SubtensorModule::credited_flow(net), before);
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
            paid - i128::from(u64::from(proceeds))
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
fn disabled_and_matching_flow_ranks_reproduce_price_emissions() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        let emit = || SubtensorModule::get_subnet_block_emissions(&nets, U96F32::from_num(1000));
        let price = emit();
        let bar = EmissionGateBar::<Test>::get();
        assert_eq!(bar, U64F64::from_num(2) / U64F64::from_num(7));
        SubtensorModule::start_flow();
        SubtensorModule::flow_out(high, 100.into());
        assert_eq!(emit(), price);

        // Entirely negative, unevenly spaced flows in price order.
        SubtensorModule::flow_out(mid, 101.into());
        SubtensorModule::flow_out(low, 10000.into());
        FlowGateEnabled::<Test>::put(true);
        EmissionGateBar::<Test>::kill();
        assert_eq!(emit(), price);
        assert_eq!(EmissionGateBar::<Test>::get(), bar);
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
        let flow = SubtensorModule::get_shares(&nets);
        assert!(flow[&low] > price[&low]);
        assert!(flow[&high] < price[&high]);
        // At h=3 the price slots 4:2:1 pass 8/9, 1/2, 1/9 respectively.
        // Apply those factors to 1:2:4 and renormalize.
        for (net, expected) in [(low, 8.0 / 21.0), (mid, 9.0 / 21.0), (high, 4.0 / 21.0)] {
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
fn flow_ranks_use_the_same_quantile_bar_and_refresh_interval() {
    new_test_ext(1).execute_with(|| {
        let nets @ [_, _, high] = gate_subnets();
        SubtensorModule::set_emission_bar_rank(0);
        SubtensorModule::set_emission_bar_quantile(U64F64::from_num(0.75));
        FlowGateEnabled::<Test>::put(true);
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
        assert_eq!(FlowDecayRate::<Test>::get(), 216_000);
        let owner = U256::from(23);
        SubtensorModule::flow_buy(net, &owner, 1_000_000.into());
        let raw = FlowUnmatured::<Test>::get(net);
        System::set_block_number(216_000);
        let (n, u, r) = SubtensorModule::credited_flow(net);
        assert_eq!(n, 367_879);
        assert!((u.to_num::<f64>() - 1e6 * (-2.0_f64).exp()).abs() < 0.001);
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
        assert_eq!(SubtensorModule::credited_flow(net), before);
        System::set_block_number(118_000);
        assert_eq!(SubtensorModule::credited_flow(net).0, 367_879);
        assert!((mass(net) - 135335.283).abs() < 0.01);
        SubtensorModule::flow_sell(net, &owner, 500.into(), 10.into());
        assert_eq!(mass(net), 0.0);
        assert_eq!(FlowNet::<Test>::get(net), 367_869);
    });
}

#[test]
fn negative_flow_recovers_and_extreme_signed_nets_decay_safely() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        SubtensorModule::flow_out(net, 1_000_000_000_000u64.into());
        System::set_block_number(MONTH_BLOCKS);
        let (n, _, r) = SubtensorModule::credited_flow(net);
        assert_eq!(n, -367_879_441_171);
        assert_eq!(r, I96F32::from_num(n));
        System::set_block_number(30 * MONTH_BLOCKS);
        assert_eq!(SubtensorModule::credited_flow(net).2, I96F32::default());
        System::set_block_number(0);
        for extreme in [i128::MIN, i128::MAX] {
            FlowNet::<Test>::insert(net, extreme);
            assert_eq!(SubtensorModule::credited_flow(net).0, extreme);
            System::set_block_number(MONTH_BLOCKS);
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
        SubtensorModule::flow_in(high, 1000.into());
        System::set_block_number(1 + MONTH_BLOCKS);
        SubtensorModule::flow_in(low, 500.into());
        SubtensorModule::flow_in(mid, 400.into());
        assert_eq!(FlowNet::<Test>::get(high), 1000);
        let shares = SubtensorModule::get_shares(&nets);
        assert!(shares[&low] > shares[&high]);
    });
}
