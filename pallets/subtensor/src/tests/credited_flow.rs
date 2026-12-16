#![allow(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]
use super::{gamma, mock::*};
use crate::{coinbase::credited_flow::FLOW_TAU, *};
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
        System::set_block_number(FLOW_TAU);
        SubtensorModule::flow_buy(net, &a, 1000.into());
        let expected = 1000.0 * (1.0 + (-1.0_f64).exp());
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
        assert_eq!(FlowNet::<Test>::get(net), 1100);
        let b = U256::from(24);
        let before = SubtensorModule::credited_flow(net);
        SubtensorModule::flow_buy(net, &b, 1000.into());
        SubtensorModule::flow_sell(net, &b, 500.into(), 1000.into());
        assert_eq!(SubtensorModule::credited_flow(net), before);
    });
}
#[test]
fn conviction_holds_then_resumes_and_follows_ownership() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let a = U256::from(23);
        let b = U256::from(24);
        UnlockRate::<Test>::put(FLOW_TAU);
        SubtensorModule::flow_buy(net, &a, 1000.into());
        SubtensorModule::flow_lock(net, &a, 500.into(), 500.into());
        let held = mass(net);
        assert!((held - 367.8794).abs() < 0.01);
        System::set_block_number(FLOW_TAU / 2);
        SubtensorModule::flow_transfer(net, &a, &b, None);
        assert!(!FlowPosition::<Test>::contains_key(net, a));
        assert_eq!(mass(net), held);
        System::set_block_number(FLOW_TAU);
        assert_eq!(mass(net), held);
        System::set_block_number(2 * FLOW_TAU);
        assert!((mass(net) - 135.335).abs() < 0.01);
        SubtensorModule::flow_sell(net, &b, 500.into(), 1100.into());
        assert_eq!(mass(net), 0.0);
        assert_eq!(FlowNet::<Test>::get(net), -100);
    });
}
#[test]
fn migration_registration_reuse_and_no_timer() {
    new_test_ext(1).execute_with(|| {
        let n = start();
        let a = U256::from(12);
        SubtensorModule::flow_buy(n, &a, 1000.into());
        System::set_block_number(100 * FLOW_TAU);
        SubtensorModule::start_flow();
        assert_eq!(FlowStartBlock::<Test>::get(), Some(1));
        assert_eq!(FlowNet::<Test>::get(n), 1000);
        assert!(!FlowGateEnabled::<Test>::get());
        let new = add_dynamic_network(&U256::from(2), &a);
        assert!(FlowNet::<Test>::contains_key(new));
        SubtensorModule::flow_buy(new, &a, 123.into());
        assert_ok!(SubtensorModule::do_dissolve_network(new));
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
        assert_ok!(SubtensorModule::lending_buy_and_burn_deposited(
            n,
            proceeds,
            gamma::TAO.into(),
            true
        ));
        assert_eq!(FlowNet::<Test>::get(n), paid);
        assert_eq!(mass(n), 0.0);
    });
}
#[test]
fn disabled_parity_signed_gate_and_tied_price_weights() {
    new_test_ext(1).execute_with(|| {
        let a = NetUid::from(11);
        let b = NetUid::from(12);
        let c = NetUid::from(13);
        let nets = [a, b, c];
        for (n, p) in [(a, 1), (b, 2), (c, 3)] {
            NetworksAdded::<Test>::insert(n, true);
            SubnetMechanism::<Test>::insert(n, 1);
            SubnetMovingPrice::<Test>::insert(n, I96F32::from_num(p));
        }
        let emit = || SubtensorModule::get_subnet_block_emissions(&nets, U96F32::from_num(1000));
        let before = emit();
        SubtensorModule::start_flow();
        SubtensorModule::flow_out(c, 100.into());
        assert_eq!(emit(), before);
        SubtensorModule::flow_in(c, 100.into());
        FlowGateEnabled::<Test>::put(true);
        EmissionGateBar::<Test>::kill();
        assert_eq!(
            SubtensorModule::get_shares(&nets),
            SubtensorModule::get_shares_price_ema(&nets)
        );
        SubtensorModule::flow_out(c, 100.into());
        SubtensorModule::flow_in(a, 100.into());
        SubtensorModule::flow_in(b, 100.into());
        let shares = SubtensorModule::get_shares(&nets);
        assert_eq!(shares[&c], U64F64::default());
        assert!((shares[&a].to_num::<f64>() - 1.0 / 3.0).abs() < 0.00001);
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
        System::set_block_number(System::block_number() + FLOW_TAU);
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
        assert!(r.to_num::<f64>().abs() < 10.0);
    });
}
