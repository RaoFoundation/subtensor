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
    SubnetTAO::<Test>::insert(net, TaoBalance::from(10_000_000_000_000u64));
    SubnetAlphaIn::<Test>::insert(net, AlphaBalance::from(10_000_000_000_000u64));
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
        SubtensorModule::flow_buy(net, 1000.into());
        System::set_block_number(MONTH_BLOCKS);
        SubtensorModule::flow_buy(net, 1000.into());
        let expected = 1000.0 * (1.0 + (-1.5_f64).exp());
        assert!((mass(net) - expected).abs() < 0.01);
        // Subnet-level LIFO sell retires min(U.withheld, 900) = 900.
        SubtensorModule::flow_sell(net, 900.into());
        assert!((mass(net) - (expected - 900.0)).abs() < 0.01);
        assert_eq!(FlowNet::<Test>::get(net), 706);
        let before = SubtensorModule::credited_flow(net);
        SubtensorModule::flow_buy(net, 1000.into());
        SubtensorModule::flow_sell(net, 1000.into());
        assert_eq!(SubtensorModule::credited_flow(net), before);
    });
}
#[test]
fn locking_and_perpetual_toggle_leave_subnet_u_and_r_unchanged() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        assert_eq!(UnlockRate::<Test>::get(), 934_866);
        assert_eq!(MaturityRate::<Test>::get(), 934_866);
        let a = U256::from(23);
        let h = U256::from(77);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 1_000_000.into());
        SubtensorModule::flow_buy(net, 1000.into());
        let before = SubtensorModule::credited_flow(net);
        // Audit #1/#3/#7: pure subnet-level U — locking or toggling perpetual never accelerates U.
        assert_ok!(SubtensorModule::do_lock_stake(&a, net, &h, 1000.into()));
        assert_eq!(SubtensorModule::credited_flow(net), before);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, true));
        assert_eq!(SubtensorModule::credited_flow(net), before);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&a, net, false));
        assert_eq!(SubtensorModule::credited_flow(net), before);
        System::set_block_number(MONTH_BLOCKS);
        assert!((mass(net) - 1000.0 * (-1.5f64).exp()).abs() < 0.001);
    });
}

#[test]
fn owner_cut_auto_lock_leaves_subnet_u_unchanged() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let a = U256::from(23);
        let h = U256::from(77);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        SubnetOwner::<Test>::insert(net, a);
        SubnetOwnerHotkey::<Test>::insert(net, h);
        OwnerCutAutoLockEnabled::<Test>::insert(net, true);
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 2_000_000.into());
        SubtensorModule::flow_buy(net, 1000.into());
        SubtensorModule::auto_lock_owner_cut(net, 1_000_000.into());
        assert_eq!(mass(net), 1000.0);
        assert_eq!(SubtensorModule::credited_flow(net).2, I96F32::default());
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
        SubtensorModule::flow_buy(n, 1000.into());
        System::set_block_number(100 * MONTH_BLOCKS);
        SubtensorModule::start_flow();
        assert_eq!(FlowStartBlock::<Test>::get(), Some(1));
        assert_eq!(FlowNet::<Test>::get(n), 1000);
        assert!(!FlowGateEnabled::<Test>::get());
        let new = add_dynamic_network(&U256::from(2), &a);
        assert!(FlowNet::<Test>::contains_key(new));
        SubtensorModule::flow_buy(new, 123.into());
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
        // `lending_mint_and_sell` debits both `proceeds` and the block-author alpha-fee swap outflow.
        let after_short = FlowNet::<Test>::get(n);
        assert!(after_short < paid - i128::from(u64::from(proceeds)));
        let opened = SubtensorModule::flow_clock();
        let (_, fill) =
            SubtensorModule::lending_buy_and_burn_deposited(n, proceeds, gamma::TAO.into(), true)
                .unwrap();
        SubtensorModule::flow_cover(n, u64::from(fill), u64::from(proceeds), opened);
        let credit = i128::from(u64::from(fill.min(proceeds)));
        assert_eq!(FlowNet::<Test>::get(n), after_short + credit);
        // Covers restore R immediately and do not enter reported U.
        assert_eq!(mass(n), 0.0);
        assert_eq!(
            SubtensorModule::credited_flow(n).2,
            I96F32::from_num(after_short + credit)
        );
        System::set_block_number(System::block_number() + 1);
        assert!(SubtensorModule::pending_short_covers(n) > 0);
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

        // Enabling the flow gate with PriceGateEnabled off switches to the pure rank sigmoid and does not touch EmissionGateBar.
        PriceGateEnabled::<Test>::put(false);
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
        SubtensorModule::flow_buy(high, 1000.into());
        SubtensorModule::flow_out(high, 1.into());
        PriceGateEnabled::<Test>::put(false);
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

        // With PriceGateEnabled off and FlowGateEnabled on, EmissionGateBar is not recomputed.
        EmissionGateBar::<Test>::kill();
        PriceGateEnabled::<Test>::put(false);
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

        // Huge T with PriceGateEnabled off gives price-proportional emission.
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        SubtensorModule::flow_in(low, 100.into());
        SubtensorModule::flow_in(mid, 50.into());
        PriceGateEnabled::<Test>::put(false);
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
        SubtensorModule::flow_buy(net, 1_000_000.into());
        let raw = FlowUnmatured::<Test>::get(net);
        System::set_block_number(216_000);
        let (n, u, r) = SubtensorModule::credited_flow(net);
        assert_eq!(n, 606_530);
        assert!((u.to_num::<f64>() - 1e6 * (-1.5_f64).exp()).abs() < 0.001);
        assert_eq!(r, I96F32::from_num(n) - I96F32::from_num(u));
        assert_eq!(FlowNet::<Test>::get(net), 1_000_000);
        assert_eq!(FlowUnmatured::<Test>::get(net), raw);
        assert_eq!(FlowNetLast::<Test>::get(net), U64F64::default());
        SubtensorModule::flow_buy(net, 7.into());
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
        SubtensorModule::flow_buy(net, 1_000_000.into());
        System::set_block_number(108_000);
        let before = SubtensorModule::credited_flow(net);
        SubtensorModule::set_flow_decay_rate(20_000);
        SubtensorModule::set_flow_maturity_rate(40_000);
        assert_eq!(SubtensorModule::credited_flow(net), before);
        System::set_block_number(118_000);
        assert_eq!(SubtensorModule::credited_flow(net).0, 472_366);
        assert!((mass(net) - 223130.160).abs() < 0.01);
        SubtensorModule::flow_sell(net, 250_000.into());
        assert_eq!(mass(net), 0.0);
        assert_eq!(FlowNet::<Test>::get(net), 222_366);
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
        PriceGateEnabled::<Test>::put(false);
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
        PriceGateEnabled::<Test>::put(false);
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
fn escrow_uses_subnet_lifo_without_per_account_state() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        SubtensorModule::flow_buy(net, 1000.into());
        SubtensorModule::flow_sell(net, 250.into());
        assert_eq!(mass(net), 750.0);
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
        SubtensorModule::flow_buy(net, 1_000_000_000.into());
        assert_ok!(SubtensorModule::lending_take_stake(
            net,
            &a,
            &h,
            999_999.into()
        ));
        assert_eq!(mass(net), 1e9);
        SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 1.into());
        SubtensorModule::flow_sell(net, 1000.into());
        // Subnet-level LIFO retires only the 1000 RAO sold, leaving 999_999_000 unmatured.
        assert!((mass(net) - 999_999_000.0).abs() < 0.01);
        assert_ok!(SubtensorModule::lending_return_stake(
            net,
            &a,
            &h,
            999_999.into()
        ));
        assert!((mass(net) - 999_999_000.0).abs() < 0.01);
    });
}

#[test]
fn burn_and_recycle_immediately_mature_at_current_realizable_value() {
    for burn in [true, false] {
        new_test_ext(1).execute_with(|| {
            let net = gamma::gamma_subnet();
            SubtensorModule::start_flow();
            let a = U256::from(3);
            let h = U256::from(4);
            assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 1_000_000.into());
            let v = u64::from(SubtensorModule::lending_sim_sell(net, 1_000_000.into()));
            assert!(v > 0);
            SubtensorModule::flow_buy(net, v.into());
            if burn {
                assert_ok!(SubtensorModule::do_burn_alpha(
                    RuntimeOrigin::signed(a),
                    h,
                    1_000_000.into(),
                    net
                ));
                assert_eq!(mass(net), 0.0);
                assert_eq!(FlowNet::<Test>::get(net), i128::from(v));
            } else {
                FlowBurnBonusBps::<Test>::put(5000);
                assert_ok!(SubtensorModule::do_recycle_alpha(
                    RuntimeOrigin::signed(a),
                    h,
                    1_000_000.into(),
                    net
                ));
                assert_eq!(mass(net), 0.0);
                assert_eq!(FlowNet::<Test>::get(net), i128::from(v) + i128::from(v) / 2);
            }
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
        // Cover scales to 25% of the remaining debit (200), restores R, and does not enter U.
        assert_eq!(mass(net), 0.0);
        assert_eq!(
            SubtensorModule::credited_flow(net).2,
            before.2 + I96F32::from_num(200)
        );
        System::set_block_number(System::block_number() + 1);
        // One block of aging can round the pending cover by a rao.
        let pending = SubtensorModule::pending_short_covers(net);
        assert!(
            (199..=200).contains(&pending),
            "pending cover mass={pending}"
        );
        // Values above 10_000 bps still cannot credit more than 100% of the remaining debit.
        FlowCoverCapBps::<Test>::put(20_000);
        let mid = SubtensorModule::credited_flow(net);
        SubtensorModule::flow_cover(net, 500, 100, SubtensorModule::flow_clock());
        assert_eq!(
            SubtensorModule::credited_flow(net).2,
            mid.2 + I96F32::from_num(100)
        );
    });
}

#[test]
fn extreme_burn_bonus_saturates_and_immediate_sales_net_zero() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        SubtensorModule::flow_buy(net, u64::MAX.into());
        assert_eq!(SubtensorModule::credited_flow(net).2, I96F32::default());
        SubtensorModule::flow_sell(net, u64::MAX.into());
        assert_eq!(SubtensorModule::credited_flow(net).2, I96F32::default());
        FlowBurnBonusBps::<Test>::put(u64::MAX);
        FlowNet::<Test>::insert(net, i128::MAX - 1);
        SubtensorModule::flow_gamma(net, u64::MAX.into());
        assert_eq!(FlowNet::<Test>::get(net), i128::MAX);
    });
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
        let moving_before = SubnetMovingPrice::<Test>::get(high);

        // Lambda == 0 is dormant and bit-for-bit unchanged even with U > 0 and tau == 0.
        assert_eq!(FlowPriceMaturityLambda::<Test>::get(), U64F64::default());
        let baseline = SubtensorModule::get_shares_price_ema(&nets);
        SubtensorModule::flow_buy(high, 2_000_000.into());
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
        SubtensorModule::flow_buy(high, 1_000_000.into());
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
fn price_maturity_lambda_and_flow_gate_four_independent_combinations() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        for net in nets {
            SubnetTAO::<Test>::insert(net, TaoBalance::from(1_000_000u64));
        }
        // Give `high` (price 4) 50% unmatured liquid stake (U = 500k, tau = 1M -> factor 0.5 at lambda=1)
        // and give `low` (price 1) positive matured flow so flow rank reverses price rank (low=1, mid=2, high=3).
        let owner = U256::from(92);
        let _ = owner;
        SubtensorModule::flow_buy(high, 500_000.into());
        SubtensorModule::flow_in(low, 1_000.into());
        SubtensorModule::flow_in(mid, 500.into());
        assert_eq!(FlowGateTemperature::<Test>::get(), U64F64::from_num(50));

        // 1. (gate OFF, lambda 0): exact 508 price gate.
        FlowGateEnabled::<Test>::put(false);
        FlowPriceMaturityLambda::<Test>::put(U64F64::default());
        let off_zero = SubtensorModule::get_shares(&nets);

        // 2. (gate OFF, lambda 1): maturity discount halves `high`'s effective price (4 -> 2),
        //    so shares before Hill gate are 1:2:2 instead of 1:2:4, changing 508 Hill output.
        EmissionGateBar::<Test>::kill();
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));
        let off_one = SubtensorModule::get_shares(&nets);
        assert!(off_one[&high] < off_zero[&high]);
        assert!(off_one[&mid] > off_zero[&mid]);

        // 3. (gate ON, lambda 0, T = 50): pure rank sigmoid only on ungated prices 1:2:4.
        EmissionGateBar::<Test>::kill();
        FlowGateEnabled::<Test>::put(true);
        FlowPriceMaturityLambda::<Test>::put(U64F64::default());
        let on_zero = SubtensorModule::get_shares(&nets);
        assert!(on_zero[&low] > off_zero[&low]);
        assert!(on_zero[&high] < off_zero[&high]);

        // 4. (gate ON, lambda 1, T = 50): both maturity discount (4 -> 2) and rank sigmoid (T = 50).
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));
        let on_one = SubtensorModule::get_shares(&nets);
        assert!(on_one[&high] < on_zero[&high]);
        assert!(on_one[&low] > on_zero[&low]);
        assert!(on_one[&low] > off_one[&low]);
    });
}

#[test]
fn initial_pool_funding_discounts_new_pools_ages_clears_and_respects_existing_age() {
    new_test_ext(1).execute_with(|| {
        let nets @ [old_net, recent_net, new_net] = gate_subnets();
        // (d) Existing subnets at upgrade: seed SubnetLocked + NetworkRegisteredAt BEFORE start_flow()
        // so start_flow() snapshots each pre-upgrade subnet's aged initial funding once onto checkpointed clocks.
        System::set_block_number(5_000_000);
        for net in nets {
            SubnetTAO::<Test>::insert(net, TaoBalance::from(1_000_000u64));
        }
        // - old_net registered at block 100 (~5M blocks ago) -> fully matured (~0 pending).
        SubnetLocked::<Test>::insert(old_net, TaoBalance::from(1_000_000u64));
        NetworkRegisteredAt::<Test>::insert(old_net, 100);
        // - recent_net registered 1 month (216_000 blocks) ago -> carries exp(-1.5) * 1M pending.
        SubnetLocked::<Test>::insert(recent_net, TaoBalance::from(1_000_000u64));
        NetworkRegisteredAt::<Test>::insert(recent_net, 5_000_000 - MONTH_BLOCKS);
        SubtensorModule::start_flow();
        assert!(!SubnetInitialFunding::<Test>::contains_key(old_net));
        assert!(SubnetInitialFunding::<Test>::contains_key(recent_net));

        // Rate change after upgrade causes NO step jump in recent_net's pending initial funding (Spiigot re-audit #3).
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));
        let before_rate_change = SubtensorModule::get_shares_price_ema(&nets);
        SubtensorModule::set_flow_decay_rate(100_000);
        SubtensorModule::set_flow_maturity_rate(50_000);
        assert_eq!(
            SubtensorModule::get_shares_price_ema(&nets),
            before_rate_change
        );
        // Restore default rates for the rest of the assertions.
        SubtensorModule::set_flow_decay_rate(432_000);
        SubtensorModule::set_flow_maturity_rate(216_000);

        // (a) Newly registered subnet (SN135-style): actual initial pool TAO recorded at block 5_000_000.
        SubtensorModule::record_initial_pool_funding(new_net, TaoBalance::from(1_000_000u64));
        assert!(SubnetInitialFunding::<Test>::contains_key(new_net));

        // (c) CreditedFlow and flow ranking are completely unaffected by initial pool funding.
        assert_eq!(
            SubtensorModule::credited_flow(new_net),
            (0, U64F64::default(), I96F32::default())
        );
        assert_eq!(FlowNet::<Test>::get(new_net), 0);
        assert_eq!(FlowUnmatured::<Test>::get(new_net), Default::default());

        // With lambda = 0, emissions are completely unchanged.
        FlowPriceMaturityLambda::<Test>::put(U64F64::default());
        let dormant = SubtensorModule::get_shares_price_ema(&nets);
        assert!((dormant[&new_net].to_num::<f64>() - 4.0 / 7.0).abs() < 1e-9);

        // With lambda = 1:
        // - new_net has pending = 1M == tau -> ratio = 1 -> effective price = 0!
        // - old_net has pending ~ 0 -> effective price ~ 1.0 (full).
        // - recent_net has pending = exp(-1.5) * 1M (~22.3% of tau) -> effective price ~ 2 * (1 - 0.223).
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));
        let active = SubtensorModule::get_shares_price_ema(&nets);
        assert_eq!(active[&new_net], U64F64::default());
        assert!(active[&old_net] > dormant[&old_net]);
        assert!(active[&recent_net] > U64F64::default());
        let expected_recent_factor = 1.0 - (-1.5_f64).exp();
        let expected_old_share = 1.0 / (1.0 + 2.0 * expected_recent_factor);
        assert!((active[&old_net].to_num::<f64>() - expected_old_share).abs() < 1e-4);

        // Aging fades the new_net discount on the exact maturity+decay schedule.
        System::set_block_number(5_000_000 + MONTH_BLOCKS);
        let aged = SubtensorModule::get_shares_price_ema(&nets);
        assert!(aged[&new_net] > U64F64::default() && aged[&new_net] < dormant[&new_net]);

        // (b) Dissolution clears SubnetInitialFunding so a reused netuid has no leftover.
        assert_ok!(SubtensorModule::do_dissolve_network(new_net));
        assert!(!SubnetInitialFunding::<Test>::contains_key(new_net));
        // Re-registering with 0 initial funding leaves no stale entry.
        SubtensorModule::record_initial_pool_funding(new_net, TaoBalance::ZERO);
        assert!(!SubnetInitialFunding::<Test>::contains_key(new_net));
    });
}

#[test]
fn composable_three_stage_pipeline_all_eight_combinations() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        for net in nets {
            SubnetTAO::<Test>::insert(net, TaoBalance::from(1_000_000u64));
        }
        // `high` (price 4) has 50% unmatured liquid stake; flow rank is low=1, mid=2, high=3.
        let owner = U256::from(93);
        let _ = owner;
        SubtensorModule::flow_buy(high, 500_000.into());
        SubtensorModule::flow_in(low, 1_000.into());
        SubtensorModule::flow_in(mid, 500.into());
        let moving_before: Vec<_> = nets
            .iter()
            .map(|&n| SubnetMovingPrice::<Test>::get(n))
            .collect();
        let flow_before: Vec<_> = nets
            .iter()
            .map(|&n| SubtensorModule::credited_flow(n))
            .collect();

        // Upgrade defaults: lambda=0, PriceGateEnabled=true, FlowGateEnabled=false, T=50.
        assert_eq!(FlowPriceMaturityLambda::<Test>::get(), U64F64::default());
        assert!(PriceGateEnabled::<Test>::get());
        assert!(!FlowGateEnabled::<Test>::get());
        assert_eq!(FlowGateTemperature::<Test>::get(), U64F64::from_num(50));

        let run = |lambda: u64, price_gate: bool, flow_gate: bool| {
            EmissionGateBar::<Test>::kill();
            FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(lambda));
            PriceGateEnabled::<Test>::put(price_gate);
            FlowGateEnabled::<Test>::put(flow_gate);
            SubtensorModule::get_shares(&nets)
        };

        // 1. (0, false, false): raw EMA price shares (1/7, 2/7, 4/7), bar untouched.
        let s000 = run(0, false, false);
        assert_eq!(EmissionGateBar::<Test>::get(), U64F64::default());
        assert!((s000[&low].to_num::<f64>() - 1.0 / 7.0).abs() < 1e-9);
        assert!((s000[&high].to_num::<f64>() - 4.0 / 7.0).abs() < 1e-9);

        // 2. (0, true, false): upgrade default, bit-for-bit 508 Hill price gate.
        let s010 = run(0, true, false);
        assert!(s010[&high] > s000[&high]);
        assert!(s010[&low] < s000[&low]);

        // 3. (0, false, true): pure flow-gated price shares (price_share * g(rank)), bar untouched.
        let s001 = run(0, false, true);
        assert_eq!(EmissionGateBar::<Test>::get(), U64F64::default());
        assert!(s001[&low] > s000[&low]);
        assert!(s001[&high] < s000[&high]);

        // 4. (0, true, true): Hill price gate * flow gate (multiplicative composition).
        let s011 = run(0, true, true);
        // Compared to pure price gate (0, true, false), flow gate boosts rank-1 `low` and lowers rank-3 `high`.
        assert!(s011[&low] > s010[&low]);
        assert!(s011[&high] < s010[&high]);
        // Compared to pure flow gate (0, false, true), price gate boosts price-4 `high` and lowers price-1 `low`.
        assert!(s011[&high] > s001[&high]);
        assert!(s011[&low] < s001[&low]);

        // 5. (1, false, false): matured EMA shares only (`high` halved 4 -> 2 => 1:2:2).
        let s100 = run(1, false, false);
        assert!((s100[&low].to_num::<f64>() - 0.2).abs() < 1e-6);
        assert!((s100[&mid].to_num::<f64>() - 0.4).abs() < 1e-6);
        assert!((s100[&high].to_num::<f64>() - 0.4).abs() < 1e-6);

        // 6. (1, true, false): matured EMA shares + 508 Hill price gate.
        let s110 = run(1, true, false);
        assert!(s110[&high] < s010[&high]);
        assert!(s110[&mid] > s010[&mid]);

        // 7. (1, false, true): matured EMA shares + flow gate.
        let s101 = run(1, false, true);
        assert!(s101[&low] > s100[&low]);
        assert!(s101[&high] < s100[&high]);

        // 8. (1, true, true): matured * price gate * flow gate (all three active).
        let s111 = run(1, true, true);
        assert!(s111[&low] > s110[&low]);
        assert!(s111[&high] < s110[&high]);
        assert!(s111[&high] < s011[&high]);

        // SubnetMovingPrice and flow counters untouched across all 8 combinations.
        let moving_after: Vec<_> = nets
            .iter()
            .map(|&n| SubnetMovingPrice::<Test>::get(n))
            .collect();
        let flow_after: Vec<_> = nets
            .iter()
            .map(|&n| SubtensorModule::credited_flow(n))
            .collect();
        assert_eq!(moving_before, moving_after);
        assert_eq!(flow_before, flow_after);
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
        // Seed pending inflows on the source: emission conversion must lower R without
        // retiring U.withheld (emission alpha was never flow_buy-funded).
        SubtensorModule::flow_buy(src, gamma::TAO.into());
        let (_, u_before, r_before) = SubtensorModule::credited_flow(src);
        assert_eq!(r_before, I96F32::default());
        assert!(u_before > U64F64::default());

        let stake_before = SubtensorModule::total_coldkey_alpha_on_subnet(&owner, target);
        assert_ok!(SubtensorModule::mint_gamma_emission_share(src, target));
        // Target receives pure burn credit + FlowBurnBonusBps, zero unmatured U, and zero withdrawable stake.
        assert_eq!(
            SubtensorModule::total_coldkey_alpha_on_subnet(&owner, target),
            stake_before
        );
        let (src_n, src_u, src_r) = SubtensorModule::credited_flow(src);
        assert!(src_n < i128::from(gamma::TAO));
        // Block-author fee settlement may retire a tiny LIFO slice of U; the sale
        // principal itself must not.
        assert!(src_u.to_num::<f64>() > u_before.to_num::<f64>() * 0.99);
        assert!(src_r < I96F32::default());
        let (target_n, target_u, _) = SubtensorModule::credited_flow(target);
        assert!(target_n > 0);
        assert_eq!(target_u, U64F64::default());
        assert!(GammaDeposits::<Test>::get(target, hotkey).is_some());

        // Clear leftover seeded U so the stake-mint half still starts from a clean mass.
        SubtensorModule::flow_sell(src, src_u.saturating_to_num::<u64>().into());
        assert_eq!(mass(src), 0.0);

        // Minting gamma with stake retires U via burn_alpha, leaves zero stake, and adds no second principal.
        let a = U256::from(3);
        let h = U256::from(4);
        let dest_hk = U256::from(5);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, src, gamma::TAO.into());
        let burn_val = u64::from(SubtensorModule::lending_sim_sell(src, gamma::TAO.into()));
        SubtensorModule::flow_buy(src, burn_val.into());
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
        // Principal already counted at buy; burn credits 50% burn bonus on current realizable value.
        assert_eq!(after.0, before.0 + i128::from(burn_val) / 2);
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

// PROTECTED_REGRESSION: circular emission-funded gamma cannot mint credited flow from
// pending inflows; changes require explicit human approval.
#[test]
fn circular_gamma_emission_cannot_mint_credited_flow_from_pending_inflows() {
    use subtensor_swap_interface::SwapHandler;
    new_test_ext(1).execute_with(|| {
        let a = gamma::gamma_subnet();
        let b = gamma::gamma_subnet();
        // Deep pools keep sequential A→B then B→A price impact negligible.
        let deep_rao = 100_000 * gamma::TAO;
        for net in [a, b] {
            setup_reserves(
                net,
                TaoBalance::from(deep_rao),
                AlphaBalance::from(deep_rao),
            );
            let spot = <Test as Config>::SwapInterface::current_alpha_price(net);
            SubnetFastMovingPrice::<Test>::insert(net, spot);
            SubnetGammaEmissionWhitelisted::<Test>::insert(net, true);
            let owner = SubnetOwner::<Test>::get(net);
            let hotkey = SubnetOwnerHotkey::<Test>::get(net);
            assert_ok!(SubtensorModule::create_account_if_non_existent(
                &owner, &hotkey
            ));
        }
        // Enough emission alpha that each sale realizes about 100 TAO of proceeds.
        let pending = 100 * gamma::TAO;
        let sell = AlphaBalance::from(pending);
        UnconvertedGammaEmission::<Test>::insert(a, b, sell);
        UnconvertedGammaEmission::<Test>::insert(b, a, sell);
        SubtensorModule::start_flow();
        // Both subnets have 100 TAO of pending inflows. Under the old flow_out source
        // debit, circular gamma conversion left each with about +100 credited flow.
        SubtensorModule::flow_buy(a, pending.into());
        SubtensorModule::flow_buy(b, pending.into());
        assert_eq!(SubtensorModule::credited_flow(a).2, I96F32::default());
        assert_eq!(SubtensorModule::credited_flow(b).2, I96F32::default());
        let u_a = SubtensorModule::credited_flow(a).1;
        let u_b = SubtensorModule::credited_flow(b).1;

        assert_ok!(SubtensorModule::mint_gamma_emission_share(a, b));
        assert_ok!(SubtensorModule::mint_gamma_emission_share(b, a));

        let (n_a, after_u_a, r_a) = SubtensorModule::credited_flow(a);
        let (n_b, after_u_b, r_b) = SubtensorModule::credited_flow(b);
        // Pending inflows stay (aside from tiny author-fee LIFO). Credited flow nets
        // near zero — never a free +pending mint from circular gamma.
        assert!(after_u_a.to_num::<f64>() > u_a.to_num::<f64>() * 0.99);
        assert!(after_u_b.to_num::<f64>() > u_b.to_num::<f64>() * 0.99);
        let ra = r_a.to_num::<i128>();
        let rb = r_b.to_num::<i128>();
        let fee_band = pending as i128 / 100; // 1 TAO on a 100 TAO round trip
        assert!(
            ra.abs() <= fee_band,
            "subnet A circular gamma moved R to {ra} (N={n_a}); old bug was ~+{pending}"
        );
        assert!(
            rb.abs() <= fee_band,
            "subnet B circular gamma moved R to {rb} (N={n_b}); old bug was ~+{pending}"
        );
    });
}

#[test]
fn order_swap_transfer_staked_alpha_is_flow_noop_without_per_account_state() {
    use subtensor_swap_interface::OrderSwapInterface;
    new_test_ext(1).execute_with(|| {
        let net = gamma::gamma_subnet();
        SubtensorModule::start_flow();
        let seller = U256::from(101);
        let seller_hk1 = U256::from(102);
        let escrow = U256::from(104);
        let escrow_hk = U256::from(105);
        let buyer = U256::from(106);
        let buyer_hk = U256::from(107);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &seller,
            &seller_hk1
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
            (4 * gamma::TAO).into(),
        );
        SubtensorModule::flow_buy(net, (4 * gamma::TAO).into());
        let before = SubtensorModule::credited_flow(net);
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
        assert_eq!(SubtensorModule::credited_flow(net), before);
        assert_ok!(
            <SubtensorModule as OrderSwapInterface<U256>>::transfer_staked_alpha(
                &escrow,
                &escrow_hk,
                &buyer,
                &buyer_hk,
                net,
                gamma::TAO.into(),
                false,
                true,
            )
        );
        assert_eq!(SubtensorModule::credited_flow(net), before);
    });
}

#[test]
fn finding1_two_wallet_atomic_self_sandwich_nets_zero_r_and_u_and_leaves_p_eff_unaffected() {
    use subtensor_swap_interface::SwapHandler;
    new_test_ext(1).execute_with(|| {
        let net = gamma::gamma_subnet();
        // Seed a large pool (100k TAO / 100k alpha) so 45k + 10k trades execute cleanly.
        SubnetTAO::<Test>::insert(net, TaoBalance::from(100_000 * gamma::TAO));
        SubnetAlphaIn::<Test>::insert(net, AlphaBalance::from(100_000 * gamma::TAO));
        SubnetMovingPrice::<Test>::insert(net, I96F32::from_num(1));
        SubtensorModule::start_flow();
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));
        let other = NetUid::from(98);
        NetworksAdded::<Test>::insert(other, true);
        SubnetMechanism::<Test>::insert(other, 1);
        SubnetMovingPrice::<Test>::insert(other, I96F32::from_num(1));
        SubnetTAO::<Test>::insert(other, TaoBalance::from(100_000 * gamma::TAO));

        let wallet_a = U256::from(301);
        let hk_a = U256::from(302);
        let wallet_b = U256::from(303);
        let hk_b = U256::from(304);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &wallet_a, &hk_a
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &wallet_b, &hk_b
        ));
        add_balance_to_coldkey_account(&wallet_b, (50_000 * gamma::TAO).into());
        add_balance_to_coldkey_account(&wallet_a, (15_000 * gamma::TAO).into());

        // B buys 45k TAO, A buys 10k TAO, B sells 100% of B's alpha in the same block.
        let alpha_b = SubtensorModule::stake_into_subnet(
            &hk_b,
            &wallet_b,
            net,
            (45_000 * gamma::TAO).into(),
            <Test as Config>::SwapInterface::max_price(),
            true,
        )
        .unwrap();
        let _alpha_a = SubtensorModule::stake_into_subnet(
            &hk_a,
            &wallet_a,
            net,
            (10_000 * gamma::TAO).into(),
            <Test as Config>::SwapInterface::max_price(),
            true,
        )
        .unwrap();
        let _proceeds_b = SubtensorModule::unstake_from_subnet(
            &hk_b,
            &wallet_b,
            &wallet_b,
            net,
            alpha_b,
            <Test as Config>::SwapInterface::min_price(),
            true,
            false,
        )
        .unwrap();

        let (n, u, r) = SubtensorModule::credited_flow(net);
        // Subnet-level LIFO retires B's full proceeds from U: R <= 0 (no fake matured credit),
        // and U equals the net remaining inflow N (~4.2k TAO from A's un-exited stake).
        assert!(
            r <= I96F32::from_num(1),
            "2-wallet self-sandwich must not mint positive R: N={n}, U={u}, R={r}"
        );
        assert!((n as f64 - u.to_num::<f64>()).abs() < 2.0);
        // p_eff reflects only the real net unmatured stake U/tau (~4%), not inflated 55k.
        let shares = SubtensorModule::get_shares_price_ema(&[net, other]);
        assert!(shares[&net].to_num::<f64>() > 0.45);
    });
}

#[test]
fn finding1_same_wallet_buy_sell_with_preexisting_alpha_gives_zero_delta_r() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        let a = U256::from(310);
        let h = U256::from(311);
        assert_ok!(SubtensorModule::create_account_if_non_existent(&a, &h));
        // Pre-existing matured alpha on the same wallet before flow collection.
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(&h, &a, net, 10_000_000.into());
        let before = SubtensorModule::credited_flow(net);
        SubtensorModule::flow_buy(net, 1_000_000.into());
        SubtensorModule::flow_sell(net, 1_000_000.into());
        assert_eq!(SubtensorModule::credited_flow(net), before);
    });
}

#[test]
fn finding2_burn_alpha_after_self_sandwich_uses_current_realizable_value() {
    use subtensor_swap_interface::SwapHandler;
    new_test_ext(1).execute_with(|| {
        let net = gamma::gamma_subnet();
        SubnetTAO::<Test>::insert(net, TaoBalance::from(10_000 * gamma::TAO));
        SubnetAlphaIn::<Test>::insert(net, AlphaBalance::from(10_000 * gamma::TAO));
        SubtensorModule::start_flow();
        FlowBurnBonusBps::<Test>::put(10_000); // 100% burn bonus

        let wallet_a = U256::from(320);
        let hk_a = U256::from(321);
        let wallet_b = U256::from(322);
        let hk_b = U256::from(323);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &wallet_a, &hk_a
        ));
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &wallet_b, &hk_b
        ));
        add_balance_to_coldkey_account(&wallet_b, (20_000 * gamma::TAO).into());
        add_balance_to_coldkey_account(&wallet_a, (5_000 * gamma::TAO).into());

        // B pumps price, A buys at inflated price, B dumps back to normal price.
        let alpha_b = SubtensorModule::stake_into_subnet(
            &hk_b,
            &wallet_b,
            net,
            (15_000 * gamma::TAO).into(),
            <Test as Config>::SwapInterface::max_price(),
            true,
        )
        .unwrap();
        let alpha_a = SubtensorModule::stake_into_subnet(
            &hk_a,
            &wallet_a,
            net,
            (4_000 * gamma::TAO).into(),
            <Test as Config>::SwapInterface::max_price(),
            true,
        )
        .unwrap();
        let _ = SubtensorModule::unstake_from_subnet(
            &hk_b,
            &wallet_b,
            &wallet_b,
            net,
            alpha_b,
            <Test as Config>::SwapInterface::min_price(),
            true,
            false,
        )
        .unwrap();

        let realizable = u64::from(SubtensorModule::lending_sim_sell(net, alpha_a));
        // Realizable value after B's dump is far below A's 4,000 TAO historical fill!
        assert!(realizable < 2_000 * gamma::TAO);
        let n_before = FlowNet::<Test>::get(net);
        assert_ok!(SubtensorModule::do_burn_alpha(
            RuntimeOrigin::signed(wallet_a),
            hk_a,
            alpha_a,
            net
        ));
        // Burn bonus is credited ONLY on `realizable`, NOT on the 4,000 TAO historical fill.
        assert_eq!(FlowNet::<Test>::get(net) - n_before, i128::from(realizable));
    });
}

#[test]
fn audit_4_5_6_8_9_pipeline_bar_ranks_view_edge_cases_and_genesis() {
    use sp_runtime::BuildStorage;
    // Audit #8: GenesisConfig::build initializes FlowStartBlock and FlowNet on fresh genesis chains.
    let mut storage = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();
    crate::GenesisConfig::<Test>::default()
        .assimilate_storage(&mut storage)
        .unwrap();
    sp_io::TestExternalities::new(storage).execute_with(|| {
        assert!(FlowStartBlock::<Test>::exists());
        assert!(FlowNet::<Test>::contains_key(NetUid::from(1)));
    });

    new_test_ext(1).execute_with(|| {
        SubtensorModule::start_flow();

        let nets @ [low, mid, high] = gate_subnets();
        for net in nets {
            FirstEmissionBlockNumber::<Test>::insert(net, 1);
            SubtokenEnabled::<Test>::insert(net, true);
            NetworkRegistrationAllowed::<Test>::insert(net, true);
            SubnetTAO::<Test>::insert(net, TaoBalance::from(1_000_000u64));
            SubtensorModule::init_flow(net);
        }
        // Disable the high-price subnet (`high`, price 4) and give it unmatured U + initial funding.
        SubnetEmissionEnabled::<Test>::insert(high, false);
        SubtensorModule::flow_buy(high, 250_000.into());
        SubtensorModule::record_initial_pool_funding(high, TaoBalance::from(100_000u64));
        SubtensorModule::flow_in(low, 1_000.into());
        SubtensorModule::flow_in(mid, 500.into());

        // Audit #4: Stage-2 EmissionGateBar is identical whether FlowGateEnabled is true or false
        // when a disabled high-price subnet exists.
        EmissionGateBar::<Test>::kill();
        PriceGateEnabled::<Test>::put(true);
        FlowGateEnabled::<Test>::put(false);
        let _ = SubtensorModule::get_shares(&nets);
        let bar_flow_off = EmissionGateBar::<Test>::get();
        assert_eq!(bar_flow_off, U64F64::from_num(2) / U64F64::from_num(7));

        EmissionGateBar::<Test>::kill();
        FlowGateEnabled::<Test>::put(true);
        let _ = SubtensorModule::get_shares(&nets);
        let bar_flow_on = EmissionGateBar::<Test>::get();
        assert_eq!(bar_flow_on, bar_flow_off);

        // Audit #5: Read-only get_all_emission_gate_info computes effective EmissionGateBar in memory
        // when stored bar is empty, matching live get_shares without writing EmissionGateBar storage.
        EmissionGateBar::<Test>::kill();
        let ro = SubtensorModule::get_all_emission_gate_info();
        assert_eq!(EmissionGateBar::<Test>::get(), U64F64::default());
        let live = SubtensorModule::get_shares(&nets);
        for info in &ro {
            assert_eq!(U64F64::from_bits(info.final_weight), live[&info.netuid]);
        }

        // Audit #9: disabled subnet still populates unmatured_u & initial_funding_u and reports
        // final_weight == 0 even when FlowGateEnabled == false.
        let high_info = ro.iter().find(|i| i.netuid == high).unwrap();
        assert!(high_info.unmatured_u > 0);
        assert!(high_info.initial_funding_u > 0);
        assert_eq!(high_info.final_weight, 0);
        assert_eq!(high_info.flow_rank, 0);

        FlowGateEnabled::<Test>::put(false);
        let ro_off = SubtensorModule::get_all_emission_gate_info();
        let high_off = ro_off.iter().find(|i| i.netuid == high).unwrap();
        assert_eq!(high_off.final_weight, 0);
        assert!(high_off.unmatured_u > 0);
        assert!(high_off.initial_funding_u > 0);

        // Audit #6: get_all_credited_flow ranks only enabled positive-weight subnets (low=1, mid=2)
        // and returns flow_rank = 0 for disabled `high`, matching EmissionGateInfo.flow_rank.
        let all_cf = SubtensorModule::get_all_credited_flow();
        assert_eq!(all_cf.iter().find(|r| r.0 == low).unwrap().4, 1);
        assert_eq!(all_cf.iter().find(|r| r.0 == mid).unwrap().4, 2);
        assert_eq!(all_cf.iter().find(|r| r.0 == high).unwrap().4, 0);

        // Audit #9: Stage-3 zero-denominator fallback reports flow_gate_mult == 1.
        FlowGateEnabled::<Test>::put(true);
        SubtensorModule::set_emission_bar_rank(0);
        FlowGateTemperature::<Test>::put(U64F64::from_bits(1));
        let ro_fallback = SubtensorModule::get_all_emission_gate_info();
        let one_bits = U64F64::from_num(1).to_bits();
        for info in ro_fallback {
            if info.netuid != high {
                assert_eq!(info.flow_gate_mult, one_bits);
            }
        }
    });
}

#[test]
fn add_stake_and_lock_happy_path_partial_fill_atomicity_and_lock_modes() {
    use frame_support::assert_noop;
    use subtensor_swap_interface::SwapHandler;
    // Works identically for both decaying and perpetual lock settings on the coldkey.
    for perpetual in [false, true] {
        new_test_ext(1).execute_with(|| {
            let net = gamma::gamma_subnet();
            SubtensorModule::start_flow();
            let cold = U256::from(501);
            let hk1 = U256::from(502);
            let hk2 = U256::from(503);
            assert_ok!(SubtensorModule::create_account_if_non_existent(&cold, &hk1));
            assert_ok!(SubtensorModule::create_account_if_non_existent(&cold, &hk2));
            add_balance_to_coldkey_account(&cold, (20 * gamma::TAO).into());
            if perpetual {
                assert_ok!(SubtensorModule::do_set_perpetual_lock(&cold, net, true));
            }

            // Root subnet rejected.
            assert_noop!(
                SubtensorModule::add_stake_and_lock(
                    RuntimeOrigin::signed(cold),
                    hk1,
                    NetUid::ROOT,
                    gamma::TAO.into(),
                    None,
                    false
                )
                .map_err(|e| e.error),
                Error::<Test>::InvalidValue
            );

            // 1. FlowLockBonusBps == 0 -> exact parity with add_stake + lock_stake (R == 0).
            assert_eq!(FlowLockBonusBps::<Test>::get(), 0);
            assert_eq!(SubtensorModule::get_flow_params().flow_lock_bonus_bps, 0);
            let old_tao_flow = SubnetTaoFlow::<Test>::get(net);
            assert_ok!(SubtensorModule::add_stake_and_lock(
                RuntimeOrigin::signed(cold),
                hk1,
                net,
                gamma::TAO.into(),
                None,
                false
            ));
            let tao_spent_0 =
                u64::try_from(SubnetTaoFlow::<Test>::get(net) - old_tao_flow).unwrap();
            assert!(tao_spent_0 > 0);
            let (n0, u0, r0) = SubtensorModule::credited_flow(net);
            assert_eq!(n0, i128::from(tao_spent_0));
            assert_eq!(u0, U64F64::from_num(tao_spent_0));
            assert_eq!(r0, I96F32::default());
            assert_eq!(
                SubtensorModule::get_current_locked(&cold, net),
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hk1, &cold, net)
            );

            // 2. FlowLockBonusBps > 0 -> credits tao_spent * bps / 10_000 to FlowNet only,
            //    without mutating U.withheld for the bonus.
            FlowLockBonusBps::<Test>::put(5_000); // 50%
            assert_eq!(
                SubtensorModule::get_flow_params().flow_lock_bonus_bps,
                5_000
            );
            let old_tao_flow = SubnetTaoFlow::<Test>::get(net);
            let (n_before, u_before, _) = SubtensorModule::credited_flow(net);
            assert_ok!(SubtensorModule::add_stake_and_lock(
                RuntimeOrigin::signed(cold),
                hk1,
                net,
                gamma::TAO.into(),
                None,
                false
            ));
            let tao_spent_1 =
                u64::try_from(SubnetTaoFlow::<Test>::get(net) - old_tao_flow).unwrap();
            let expected_bonus = i128::from(tao_spent_1) / 2;
            let (n1, u1, r1) = SubtensorModule::credited_flow(net);
            assert_eq!(n1, n_before + i128::from(tao_spent_1) + expected_bonus);
            assert_eq!(u1, u_before + U64F64::from_num(tao_spent_1));
            assert_eq!(r1, I96F32::from_num(expected_bonus));

            // 3. Atomicity / revert: locking on a different hotkey `hk2` fails with
            //    `LockHotkeyMismatch` and reverts the entire buy (no TAO spent, no alpha,
            //    no FlowNet or U change).
            let bal_before = Balances::free_balance(cold);
            let flow_before = SubtensorModule::credited_flow(net);
            let hk2_stake_before =
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hk2, &cold, net);
            assert_noop!(
                SubtensorModule::add_stake_and_lock(
                    RuntimeOrigin::signed(cold),
                    hk2,
                    net,
                    gamma::TAO.into(),
                    None,
                    false
                )
                .map_err(|e| e.error),
                Error::<Test>::LockHotkeyMismatch
            );
            assert_eq!(Balances::free_balance(cold), bal_before);
            assert_eq!(SubtensorModule::credited_flow(net), flow_before);
            assert_eq!(
                SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&hk2, &cold, net),
                hk2_stake_before
            );

            // 4. Partial fill (`allow_partial = true` with tight `limit_price`):
            //    bonus is strictly on actual `tao_spent`, NOT requested `amount_staked`.
            let spot: U64F64 = <Test as Config>::SwapInterface::current_alpha_price(net.into());
            // Tight limit ~0.2% above spot (in RAO per alpha) so a 10 TAO request only partially fills.
            let tight_limit = TaoBalance::from(
                spot.saturating_mul(U64F64::from_num(1_002_000_000u64))
                    .saturating_to_num::<u64>(),
            );
            let old_tao_flow = SubnetTaoFlow::<Test>::get(net);
            let (n_pre, u_pre, _) = SubtensorModule::credited_flow(net);
            let requested = TaoBalance::from(10 * gamma::TAO);
            assert_ok!(SubtensorModule::add_stake_and_lock(
                RuntimeOrigin::signed(cold),
                hk1,
                net,
                requested,
                Some(tight_limit),
                true
            ));
            let partial_spent =
                u64::try_from(SubnetTaoFlow::<Test>::get(net) - old_tao_flow).unwrap();
            assert!(partial_spent > 0 && partial_spent < u64::from(requested));
            let (n_post, u_post, _) = SubtensorModule::credited_flow(net);
            let expected_partial_bonus = i128::from(partial_spent) / 2;
            assert_eq!(
                n_post,
                n_pre + i128::from(partial_spent) + expected_partial_bonus
            );
            assert_eq!(u_post, u_pre + U64F64::from_num(partial_spent));

            // 5. Standalone `do_lock_stake` on pre-existing alpha still gives ZERO bonus.
            let pre_n = FlowNet::<Test>::get(net);
            mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hk1,
                &cold,
                net,
                gamma::TAO.into(),
            );
            assert_ok!(SubtensorModule::do_lock_stake(
                &cold,
                net,
                &hk1,
                gamma::TAO.into()
            ));
            assert_eq!(FlowNet::<Test>::get(net), pre_n);
        });
    }
}

#[test]
fn spiigot_terminal_write_off_and_deferred_claim_retire_current_value() {
    new_test_ext(1).execute_with(|| {
        let net = start();
        SubtensorModule::flow_buy(net, 1_000_000.into());
        // Terminal write-off of 400_000 alpha (1:1 on stable mock net) retires 400_000 from U.
        SubtensorModule::flow_burn(net, 400_000.into());
        assert!((mass(net) - 600_000.0).abs() < 1.0);
        // Deferred claim sell of 600_000 TAO retires remaining 600_000 from U.
        SubtensorModule::flow_sell(net, 600_000.into());
        assert_eq!(mass(net), 0.0);
    });
}

#[test]
fn spiigot_reaudit_1_root_sell_flag_uses_raw_undiscounted_moving_price_sum() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        for net in nets {
            SubnetTAO::<Test>::insert(net, TaoBalance::from(1_000_000u64));
        }
        // Give `high` (price 4) 100% unmatured liquid stake and disable `low` (price 1).
        SubtensorModule::flow_buy(high, 1_000_000.into());
        SubnetEmissionEnabled::<Test>::insert(low, false);
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));
        FlowGateEnabled::<Test>::put(true);

        // Raw moving-price sum over `nets` is 1 + 2 + 4 = 7, even though `high` is discounted
        // to p_eff = 0 and `low` is emission-disabled.
        let (_emissions, raw_total) = SubtensorModule::get_subnet_block_emissions_with_total_price(
            &nets,
            U96F32::from_num(1000),
        );
        assert_eq!(raw_total, U64F64::from_num(7));
        let _ = mid;
    });
}

#[test]
fn maciej_3_settle_alpha_fee_to_author_accounts_for_pool_tao_outflow() {
    use subtensor_swap_interface::SwapHandler;
    new_test_ext(1).execute_with(|| {
        let net = gamma::gamma_subnet();
        SubtensorModule::start_flow();
        let owner = U256::from(401);
        let hot = U256::from(402);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &owner, &hot
        ));
        add_balance_to_coldkey_account(&owner, (5 * gamma::TAO).into());
        let alpha = SubtensorModule::stake_into_subnet(
            &hot,
            &owner,
            net,
            gamma::TAO.into(),
            <Test as Config>::SwapInterface::max_price(),
            true,
        )
        .unwrap();
        let _ = SubtensorModule::unstake_from_subnet(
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
        // With a block author receiving the alpha-fee swap outflow (~500,000 RAO on 1 TAO),
        // balanced buy+sell leaves FlowNet within 2 RAO rounding (no +0.05% = +500,000 RAO leak).
        assert!(
            FlowNet::<Test>::get(net) <= 2,
            "0.05% fee leak: FlowNet={}",
            FlowNet::<Test>::get(net)
        );
        assert!(SubtensorModule::credited_flow(net).2 <= I96F32::from_num(2));
    });
}

#[test]
fn runtime_api_v5_read_only_flow_gate_and_params_match_live_pipeline_without_writes() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        for net in nets {
            FirstEmissionBlockNumber::<Test>::insert(net, 1);
            SubtokenEnabled::<Test>::insert(net, true);
            NetworkRegistrationAllowed::<Test>::insert(net, true);
            SubnetTAO::<Test>::insert(net, TaoBalance::from(1_000_000u64));
        }
        SubtensorModule::start_flow();
        SubtensorModule::flow_buy(high, 500_000.into());
        SubtensorModule::flow_in(low, 1_000.into());
        SubtensorModule::flow_in(mid, 500.into());

        // 1. get_all_credited_flow matches get_credited_flow and ranks descending by R (low=1, mid=2, high=3).
        let all_flow = SubtensorModule::get_all_credited_flow();
        assert_eq!(all_flow.len(), 3);
        assert_eq!(all_flow[0].0, low);
        assert_eq!(all_flow[0].4, 1);
        assert_eq!(all_flow[1].0, mid);
        assert_eq!(all_flow[1].4, 2);
        assert_eq!(all_flow[2].0, high);
        assert_eq!(all_flow[2].4, 3);
        for &(net, n, u_bits, r_bits, _) in &all_flow {
            let (sn, su, sr) = SubtensorModule::credited_flow(net);
            assert_eq!((n, u_bits, r_bits), (sn, su.to_bits(), sr.to_bits()));
        }

        // 2. get_flow_params returns live defaults accurately.
        let params = SubtensorModule::get_flow_params();
        assert_eq!(params.start_block, FlowStartBlock::<Test>::get());
        assert!(params.price_gate_enabled);
        assert!(!params.flow_gate_enabled);
        assert_eq!(params.price_maturity_lambda, 0);
        assert_eq!(params.decay_rate, 432_000);
        assert_eq!(params.maturity_rate, 216_000);
        assert_eq!(params.bar_rank, 2);
        assert_eq!(params.temperature, U64F64::from_num(50).to_bits());

        // 3. get_all_emission_gate_info / get_emission_gate_info:
        //    - NEVER mutates EmissionGateBar (pure read-only)
        //    - final_weight matches get_shares across all 8 combinations of (lambda, price_gate, flow_gate)
        //    - single-subnet call equals batch entry.
        for lambda in [0u64, 1] {
            for price_gate in [false, true] {
                for flow_gate in [false, true] {
                    FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(lambda));
                    PriceGateEnabled::<Test>::put(price_gate);
                    FlowGateEnabled::<Test>::put(flow_gate);
                    // First populate bar if price_gate is on so both read-only and live see the same bar,
                    // then verify read-only call does not mutate a cleared bar.
                    EmissionGateBar::<Test>::kill();
                    let ro_before_bar = SubtensorModule::get_all_emission_gate_info();
                    assert_eq!(EmissionGateBar::<Test>::get(), U64F64::default());
                    assert_eq!(ro_before_bar.len(), 3);

                    let live = SubtensorModule::get_shares(&nets);
                    let ro = SubtensorModule::get_all_emission_gate_info();
                    for info in &ro {
                        assert_eq!(
                            U64F64::from_bits(info.final_weight),
                            live[&info.netuid],
                            "mismatch at lambda={lambda} price_gate={price_gate} flow_gate={flow_gate} net={:?}",
                            info.netuid
                        );
                        assert_eq!(
                            SubtensorModule::get_emission_gate_info(info.netuid),
                            Some(info.clone())
                        );
                    }
                }
            }
        }
    });
}

#[test]
fn reserve_adjusted_flow_is_a_total_order_even_at_integer_limits() {
    use crate::coinbase::subnet_emissions::FlowRankKey;

    // Best to worst. Check every pair, including all ties, in both directions.
    let max = u64::MAX;
    let rows = [
        (1, 1, 0),
        (2, i128::MAX, 0),
        (9, i128::MAX, max - 1),
        (8, i128::MAX, max),
        (7, i128::MAX - 1, max),
        (6, 20, 100),
        (3, 10, 100),
        (4, 20, 400),
        (5, 10, 400),
        (10, 0, max),
        (11, 0, 0),
        (12, 0, 1),
        (18, -10, 400),
        (16, -20, 400),
        (17, -10, 100),
        (15, -20, 100),
        (14, i128::MIN + 1, max),
        (13, i128::MIN, max),
        (19, i128::MIN, max - 1),
        (20, i128::MIN, 0),
        (21, -1, 0),
    ];
    let keys = rows.map(|(net, bits, reserve)| FlowRankKey::new(NetUid::from(net), bits, reserve));
    for (i, a) in keys.iter().enumerate() {
        for (j, b) in keys.iter().enumerate() {
            assert_eq!(a.compare(b), i.cmp(&j), "rows {i}, {j}");
        }
    }
}

#[test]
fn reserve_adjusted_ranks_match_live_emissions_and_both_views() {
    new_test_ext(1).execute_with(|| {
        let nets @ [large, small, disabled] = gate_subnets();
        for (net, reserve) in nets.into_iter().zip([400u64, 25, 0]) {
            FirstEmissionBlockNumber::<Test>::insert(net, 1);
            SubtokenEnabled::<Test>::insert(net, true);
            NetworkRegistrationAllowed::<Test>::insert(net, true);
            SubnetMovingPrice::<Test>::insert(net, I96F32::from_num(1));
            SubnetTAO::<Test>::insert(net, TaoBalance::from(reserve));
        }
        SubnetEmissionEnabled::<Test>::insert(disabled, false);
        SubtensorModule::start_flow();
        SubtensorModule::flow_in(large, 20.into());
        SubtensorModule::flow_in(small, 10.into());
        SubtensorModule::flow_in(disabled, 100.into());
        PriceGateEnabled::<Test>::put(false);
        let one = U64F64::from_num(1);
        FlowGateTemperature::<Test>::put(one);
        for enabled in [false, true] {
            FlowGateEnabled::<Test>::put(enabled);
            let rows = SubtensorModule::get_all_credited_flow();
            assert_eq!(
                rows.iter().map(|r| (r.0, r.4)).collect::<Vec<_>>(),
                [(small, 1), (large, 2), (disabled, 0)]
            );
            let infos = SubtensorModule::get_all_emission_gate_info();
            let live = SubtensorModule::get_subnet_block_emissions(&nets, U96F32::from_num(1));
            let mut total = 0;
            for (net, rank) in [(small, 1), (large, 2), (disabled, 0)] {
                let info = infos.iter().find(|i| i.netuid == net).unwrap();
                assert_eq!(info.flow_rank, rank);
                if rank != 0 {
                    let expected = if enabled {
                        SubtensorModule::flow_multiplier(u64::from(rank), 2, one)
                    } else {
                        one
                    };
                    assert_eq!(info.flow_gate_mult, expected.to_bits());
                } else {
                    assert_eq!(info.final_weight, 0);
                }
                total += info.final_weight;
                let expected = U96F32::from_num(U64F64::from_bits(info.final_weight));
                assert!(live[&net].to_bits().abs_diff(expected.to_bits()) <= 1);
            }
            assert!(total.abs_diff(one.to_bits()) <= 2);
            assert_eq!(live[&disabled], U96F32::default());
            assert_eq!(live[&small] > live[&large], enabled);
        }
    });
}

#[test]
fn add_stake_and_lock_declares_walk_bound_and_refunds_to_actual() {
    new_test_ext(0).execute_with(|| {
        use frame_support::dispatch::GetDispatchInfo;

        let net = NetUid::from(1);
        let owner_hk = U256::from(1);
        let owner_ck = U256::from(2);
        let cold = U256::from(10);
        let hk = U256::from(11);
        add_network(net, 10, 0);
        register_ok_neuron(net, owner_hk, owner_ck, 0);
        SubtokenEnabled::<Test>::insert(net, true);
        SubnetTAO::<Test>::insert(net, TaoBalance::from(100 * gamma::TAO));
        SubnetAlphaIn::<Test>::insert(net, AlphaBalance::from(100 * gamma::TAO));
        assert_ok!(SubtensorModule::create_account_if_non_existent(&cold, &hk));
        add_balance_to_coldkey_account(&cold, (10 * gamma::TAO).into());

        let call = crate::Call::<Test>::add_stake_and_lock {
            hotkey: hk,
            netuid: net,
            amount_staked: gamma::TAO.into(),
            limit_price: None,
            allow_partial: false,
        };
        let declared = call.get_dispatch_info().call_weight;
        assert!(
            declared.all_gte(SubtensorModule::staking_hotkeys_walk_bound()),
            "add_stake_and_lock declared weight {declared:?} must include staking_hotkeys_walk_bound"
        );
        let post = SubtensorModule::add_stake_and_lock(
            RuntimeOrigin::signed(cold),
            hk,
            net,
            gamma::TAO.into(),
            None,
            false,
        )
        .unwrap();
        let actual = post.actual_weight.unwrap();
        assert!(
            actual.ref_time() < declared.ref_time(),
            "add_stake_and_lock actual {actual:?} must refund unused walk bound from {declared:?}"
        );
    });
}

#[test]
fn pool_depth_liquidity_k_zero_is_exact_noop() {
    new_test_ext(1).execute_with(|| {
        let nets @ [low, mid, high] = gate_subnets();
        SubtensorModule::start_flow();
        // Default K is 0.
        assert_eq!(FlowPriceLiquidityK::<Test>::get(), 0);
        // Set wildly different reserves including 0.
        SubnetTAO::<Test>::insert(low, TaoBalance::ZERO);
        SubnetTAO::<Test>::insert(mid, TaoBalance::from(371 * gamma::TAO));
        SubnetTAO::<Test>::insert(high, TaoBalance::from(30_000 * gamma::TAO));
        SubtensorModule::flow_buy(high, (10_000 * gamma::TAO).into());

        // With lambda = 0 and K = 0: pure moving-price ratios 1:2:4 (even with SubnetTAO == 0).
        let shares_ema = SubtensorModule::get_shares_price_ema(&nets);
        assert_eq!(
            shares_ema[&low],
            U64F64::from_num(1)
                .checked_div(U64F64::from_num(7))
                .unwrap()
        );
        assert_eq!(
            shares_ema[&mid],
            U64F64::from_num(2)
                .checked_div(U64F64::from_num(7))
                .unwrap()
        );
        assert_eq!(
            shares_ema[&high],
            U64F64::from_num(4)
                .checked_div(U64F64::from_num(7))
                .unwrap()
        );

        // Live evaluate_emission_gate fast path and read-only view agree bit-for-bit on effective prices.
        let (shares_live, raw_total, _) = SubtensorModule::evaluate_emission_gate(&nets, true);
        let (_, raw_total_ro, infos) = SubtensorModule::evaluate_emission_gate(&nets, false);
        assert_eq!(raw_total, U64F64::from_num(7));
        assert_eq!(raw_total_ro, raw_total);
        assert_eq!(infos[0].effective_price, infos[0].raw_price);
        assert_eq!(infos[1].effective_price, infos[1].raw_price);
        assert_eq!(infos[2].effective_price, infos[2].raw_price);
        assert_eq!(shares_live.len(), 3);

        // With lambda = 1 and K = 0: exact maturity-only formula (high has U = 10k, tau = 30k -> factor 2/3).
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));
        let (_, _, infos_mat) = SubtensorModule::evaluate_emission_gate(&nets, false);
        let high_info = infos_mat.iter().find(|i| i.netuid == high).unwrap();
        let expected_high_eff = U64F64::from_num(4).saturating_mul(
            U64F64::from_num(1).saturating_sub(
                U64F64::from_num(10_000 * gamma::TAO)
                    .checked_div(U64F64::from_num(30_000 * gamma::TAO))
                    .unwrap(),
            ),
        );
        assert_eq!(
            U64F64::from_bits(high_info.effective_price),
            expected_high_eff
        );
    });
}

#[test]
fn pool_depth_liquidity_k_scaling_and_general_lambda() {
    new_test_ext(1).execute_with(|| {
        let nets @ [shallow, deep, stable] = gate_subnets();
        SubtensorModule::start_flow();
        // Give all three the same raw moving price = 1.0 (stable uses SubnetMechanism == 0 -> 1.0).
        SubnetMovingPrice::<Test>::insert(shallow, I96F32::from_num(1));
        SubnetMovingPrice::<Test>::insert(deep, I96F32::from_num(1));
        SubnetMechanism::<Test>::insert(stable, 0);

        let k = 3_000 * gamma::TAO;
        let tau_shallow = 371 * gamma::TAO;
        let tau_deep = 30_000 * gamma::TAO;
        let tau_stable = 3_000 * gamma::TAO;
        SubnetTAO::<Test>::insert(shallow, TaoBalance::from(tau_shallow));
        SubnetTAO::<Test>::insert(deep, TaoBalance::from(tau_deep));
        SubnetTAO::<Test>::insert(stable, TaoBalance::from(tau_stable));

        FlowPriceLiquidityK::<Test>::put(k);
        PriceGateEnabled::<Test>::put(false);

        // lambda = 0: effective price = moving_price * tau / (tau + K).
        let (shares, raw_total, infos) = SubtensorModule::evaluate_emission_gate(&nets, false);
        // Raw total moving price is untouched (1 + 1 + 1 = 3).
        assert_eq!(raw_total, U64F64::from_num(3));

        let eff_shallow = U64F64::from_bits(
            infos
                .iter()
                .find(|i| i.netuid == shallow)
                .unwrap()
                .effective_price,
        )
        .to_num::<f64>();
        let eff_deep = U64F64::from_bits(
            infos
                .iter()
                .find(|i| i.netuid == deep)
                .unwrap()
                .effective_price,
        )
        .to_num::<f64>();
        let eff_stable = U64F64::from_bits(
            infos
                .iter()
                .find(|i| i.netuid == stable)
                .unwrap()
                .effective_price,
        )
        .to_num::<f64>();

        // 371 / (371 + 3000) ≈ 0.110056 (~11% credit).
        assert!((eff_shallow - 371.0 / 3371.0).abs() < 1e-12);
        // 30,000 / (30,000 + 3,000) ≈ 0.909091 (~91% credit).
        assert!((eff_deep - 30_000.0 / 33_000.0).abs() < 1e-12);
        // Stable subnet (SubnetMechanism == 0) is discounted identically: 3000 / (3000 + 3000) = 0.5.
        assert!((eff_stable - 0.5).abs() < 1e-12);

        // Live get_shares matches read-only evaluate_emission_gate.
        let live_shares = SubtensorModule::get_shares(&nets);
        assert_eq!(live_shares, shares);

        // General lambda = 0.5 with unmatured U = 15,000 TAO on `deep`:
        // (1 - 0.5 * 15000 / 30000) * (30000 / 33000) = 0.75 * 10/11 = 7.5/11.
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(0.5));
        SubtensorModule::flow_buy(deep, (15_000 * gamma::TAO).into());
        let (_, _, infos_gen) = SubtensorModule::evaluate_emission_gate(&nets, false);
        let eff_deep_gen = U64F64::from_bits(
            infos_gen
                .iter()
                .find(|i| i.netuid == deep)
                .unwrap()
                .effective_price,
        )
        .to_num::<f64>();
        assert!((eff_deep_gen - (0.75 * 30_000.0 / 33_000.0)).abs() < 1e-12);

        // Weight accounts for active FlowPriceLiquidityK reads even when lambda == 0.
        let db = frame_support::weights::constants::RocksDbWeight::get();
        TotalNetworks::<Test>::put(128);
        FlowGateEnabled::<Test>::put(false);
        FlowPriceMaturityLambda::<Test>::put(U64F64::default());
        let active_weight = SubtensorModule::flow_gate_weight();
        FlowPriceLiquidityK::<Test>::put(0);
        let dormant_weight = SubtensorModule::flow_gate_weight();
        assert!(active_weight.all_gte(dormant_weight.saturating_add(db.reads(128))));
    });
}

#[test]
fn pool_depth_liquidity_k_flash_buy_resistance() {
    new_test_ext(1).execute_with(|| {
        let nets @ [target, peer, _] = gate_subnets();
        SubtensorModule::start_flow();
        let k = 3_000 * gamma::TAO;
        FlowPriceLiquidityK::<Test>::put(k);
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(1));

        let init_tau = 1_000 * gamma::TAO;
        let init_u = 200 * gamma::TAO;
        SubnetTAO::<Test>::insert(target, TaoBalance::from(init_tau));
        SubnetTAO::<Test>::insert(peer, TaoBalance::from(10_000 * gamma::TAO));
        SubtensorModule::flow_buy(target, init_u.into());

        let (_, _, before_infos) = SubtensorModule::evaluate_emission_gate(&nets, false);
        let eff_before = U64F64::from_bits(
            before_infos
                .iter()
                .find(|i| i.netuid == target)
                .unwrap()
                .effective_price,
        );

        // Flash buy: increase both SubnetTAO and unmatured U by delta = 5,000 TAO.
        let delta = 5_000 * gamma::TAO;
        SubnetTAO::<Test>::insert(target, TaoBalance::from(init_tau + delta));
        SubtensorModule::flow_buy(target, delta.into());

        let (_, _, after_infos) = SubtensorModule::evaluate_emission_gate(&nets, false);
        let eff_after = U64F64::from_bits(
            after_infos
                .iter()
                .find(|i| i.netuid == target)
                .unwrap()
                .effective_price,
        );

        // Numerator (tau - U) stays 800 TAO while denominator (tau + K) grows from 4,000 to 9,000 TAO,
        // so effective price strictly decreases (never rises).
        assert!(
            eff_after < eff_before,
            "flash buy must not raise effective price: before={eff_before}, after={eff_after}"
        );
        // Check exact ratio: (800 / 9000) vs (800 / 4000) -> after / before == 4 / 9.
        let ratio = eff_after.to_num::<f64>() / eff_before.to_num::<f64>();
        assert!((ratio - 4.0 / 9.0).abs() < 1e-12);
    });
}

#[test]
fn pool_depth_liquidity_k_edge_cases_zero_tau_and_u64_max() {
    new_test_ext(1).execute_with(|| {
        let nets @ [empty, full, huge] = gate_subnets();
        SubtensorModule::start_flow();
        SubnetMovingPrice::<Test>::insert(empty, I96F32::from_num(10));
        SubnetMovingPrice::<Test>::insert(full, I96F32::from_num(1));
        SubnetMovingPrice::<Test>::insert(huge, I96F32::from_num(1));

        // K > 0 and SubnetTAO == 0 -> effective price is 0 (for both lambda = 0 and lambda = 1).
        SubnetTAO::<Test>::insert(empty, TaoBalance::ZERO);
        SubnetTAO::<Test>::insert(full, TaoBalance::from(10_000 * gamma::TAO));
        SubnetTAO::<Test>::insert(huge, TaoBalance::from(u64::MAX));
        FlowPriceLiquidityK::<Test>::put(3_000 * gamma::TAO);

        for lambda in [U64F64::default(), U64F64::from_num(1)] {
            FlowPriceMaturityLambda::<Test>::put(lambda);
            let (_, _, infos) = SubtensorModule::evaluate_emission_gate(&nets, false);
            assert_eq!(
                infos
                    .iter()
                    .find(|i| i.netuid == empty)
                    .unwrap()
                    .effective_price,
                0
            );
            assert!(
                infos
                    .iter()
                    .find(|i| i.netuid == full)
                    .unwrap()
                    .effective_price
                    > 0
            );
        }

        // K = u64::MAX and SubnetTAO = u64::MAX -> no panic/overflow; tau / (tau + K) = 0.5 exactly.
        FlowPriceLiquidityK::<Test>::put(u64::MAX);
        FlowPriceMaturityLambda::<Test>::put(U64F64::default());
        let (_, _, infos_max) = SubtensorModule::evaluate_emission_gate(&nets, false);
        let eff_huge = U64F64::from_bits(
            infos_max
                .iter()
                .find(|i| i.netuid == huge)
                .unwrap()
                .effective_price,
        );
        assert_eq!(eff_huge, U64F64::from_num(0.5));
        assert_eq!(
            infos_max
                .iter()
                .find(|i| i.netuid == empty)
                .unwrap()
                .effective_price,
            0
        );

        // Also test K = u64::MAX with lambda = 2 (saturating_mul > tau) and U = u64::MAX -> factor = 0, no panic.
        FlowPriceMaturityLambda::<Test>::put(U64F64::from_num(2));
        SubtensorModule::flow_buy(huge, TaoBalance::from(u64::MAX));
        let (_, _, infos_sat) = SubtensorModule::evaluate_emission_gate(&nets, false);
        assert_eq!(
            infos_sat
                .iter()
                .find(|i| i.netuid == huge)
                .unwrap()
                .effective_price,
            0
        );
    });
}

#[test]
fn max_subnet_emission_share_default_is_bit_for_bit_noop() {
    new_test_ext(1).execute_with(|| {
        assert_eq!(MaxSubnetEmissionShare::<Test>::get(), 10_000);
        let nets @ [low, mid, high] = gate_subnets();
        let baseline = SubtensorModule::get_subnet_block_emissions(&nets, U96F32::from_num(1000));
        let ro_baseline = SubtensorModule::get_all_emission_gate_info();

        // Explicit 10_000 is bit-for-bit identical to default.
        MaxSubnetEmissionShare::<Test>::put(10_000);
        let explicit = SubtensorModule::get_subnet_block_emissions(&nets, U96F32::from_num(1000));
        let ro_explicit = SubtensorModule::get_all_emission_gate_info();
        assert_eq!(explicit, baseline);
        assert_eq!(ro_explicit, ro_baseline);

        // High subnet has > 50% share by default (prices 1, 2, 4).
        assert!(baseline[&high] > baseline[&mid]);
        assert!(baseline[&mid] > baseline[&low]);
    });
}

#[test]
fn max_subnet_emission_share_single_subnet_clamped_and_redistributed_proportionally() {
    new_test_ext(1).execute_with(|| {
        let nets @ [a, b, c] = gate_subnets();
        for net in nets {
            FirstEmissionBlockNumber::<Test>::insert(net, 1);
            SubtokenEnabled::<Test>::insert(net, true);
            NetworkRegistrationAllowed::<Test>::insert(net, true);
        }
        // Raw prices: a = 7, b = 2, c = 1 => uncapped shares 0.70, 0.20, 0.10.
        PriceGateEnabled::<Test>::put(false);
        SubnetMovingPrice::<Test>::insert(a, I96F32::from_num(7));
        SubnetMovingPrice::<Test>::insert(b, I96F32::from_num(2));
        SubnetMovingPrice::<Test>::insert(c, I96F32::from_num(1));

        // Cap at 40% (4_000 bps):
        // Round 1: a (0.70) clamped to 0.40, excess 0.30 split 2:1 between b and c -> b = 0.40, c = 0.20.
        MaxSubnetEmissionShare::<Test>::put(4_000);
        let emissions =
            SubtensorModule::get_subnet_block_emissions(&nets, U96F32::from_num(10_000));
        assert!(
            emissions[&a]
                .to_bits()
                .abs_diff(U96F32::from_num(4_000).to_bits())
                <= 2
        );
        assert!(
            emissions[&b]
                .to_bits()
                .abs_diff(U96F32::from_num(4_000).to_bits())
                <= 2
        );
        assert!(
            emissions[&c]
                .to_bits()
                .abs_diff(U96F32::from_num(2_000).to_bits())
                <= 2
        );
        let total: U96F32 = emissions
            .values()
            .copied()
            .fold(U96F32::from_num(0), |acc, x| acc + x);
        assert!(total.to_bits().abs_diff(U96F32::from_num(10_000).to_bits()) <= 4);

        // Read-only API matches live emissions.
        let infos = SubtensorModule::get_all_emission_gate_info();
        for net in nets {
            let info = infos.iter().find(|i| i.netuid == net).unwrap();
            let expected = U96F32::from_num(
                U64F64::from_num(10_000u64).saturating_mul(U64F64::from_bits(info.final_weight)),
            );
            assert!(emissions[&net].to_bits().abs_diff(expected.to_bits()) <= 2);
        }
    });
}

#[test]
fn max_subnet_emission_share_cascading_multi_round_water_filling() {
    new_test_ext(1).execute_with(|| {
        let [a, b, c] = gate_subnets();
        let d = NetUid::from(14);
        NetworksAdded::<Test>::insert(d, true);
        SubnetMechanism::<Test>::insert(d, 1);
        let all_nets = [a, b, c, d];
        for net in all_nets {
            FirstEmissionBlockNumber::<Test>::insert(net, 1);
            SubtokenEnabled::<Test>::insert(net, true);
            NetworkRegistrationAllowed::<Test>::insert(net, true);
        }

        // Uncapped shares: a = 0.60, b = 0.30, c = 0.08, d = 0.02.
        // Cap = 35% (3_500 bps):
        // Round 1: a (0.60) -> 0.35. Remaining 0.65 split across b:c:d = 30:8:2 (sum 40):
        //   b -> 0.65 * 30/40 = 0.4875 (> 0.35!), c -> 0.13, d -> 0.0325.
        // Round 2: b (0.4875) -> 0.35. Remaining 0.30 split across c:d = 8:2 (sum 10):
        //   c -> 0.30 * 8/10 = 0.24, d -> 0.30 * 2/10 = 0.06.
        // Done: a = 0.35, b = 0.35, c = 0.24, d = 0.06 (sum = 1.00).
        PriceGateEnabled::<Test>::put(false);
        SubnetMovingPrice::<Test>::insert(a, I96F32::from_num(60));
        SubnetMovingPrice::<Test>::insert(b, I96F32::from_num(30));
        SubnetMovingPrice::<Test>::insert(c, I96F32::from_num(8));
        SubnetMovingPrice::<Test>::insert(d, I96F32::from_num(2));
        MaxSubnetEmissionShare::<Test>::put(3_500);

        let emissions =
            SubtensorModule::get_subnet_block_emissions(&all_nets, U96F32::from_num(10_000));
        let expected = [(a, 3_500u64), (b, 3_500), (c, 2_400), (d, 600)];
        for (net, exp) in expected {
            assert!(
                emissions[&net]
                    .to_bits()
                    .abs_diff(U96F32::from_num(exp).to_bits())
                    <= 4,
                "net {net:?}: got {:?}, expected {exp}",
                emissions[&net]
            );
        }
        let total: U96F32 = emissions
            .values()
            .copied()
            .fold(U96F32::from_num(0), |acc, x| acc + x);
        assert!(total.to_bits().abs_diff(U96F32::from_num(10_000).to_bits()) <= 4);
    });
}

#[test]
fn max_subnet_emission_share_impossible_cap_distributes_equally_preserving_total() {
    new_test_ext(1).execute_with(|| {
        let nets @ [a, b, c] = gate_subnets();
        PriceGateEnabled::<Test>::put(false);
        SubnetMovingPrice::<Test>::insert(a, I96F32::from_num(70));
        SubnetMovingPrice::<Test>::insert(b, I96F32::from_num(20));
        SubnetMovingPrice::<Test>::insert(c, I96F32::from_num(10));

        // 3 eligible subnets with cap = 2_000 bps (20%): 3 * 2_000 = 6_000 < 10_000.
        // Cannot cap all 3 at 20% while summing to 100%, so distribute equally (1/3 each).
        MaxSubnetEmissionShare::<Test>::put(2_000);
        let emissions = SubtensorModule::get_subnet_block_emissions(&nets, U96F32::from_num(9_000));
        for net in nets {
            assert!(
                emissions[&net]
                    .to_bits()
                    .abs_diff(U96F32::from_num(3_000).to_bits())
                    <= 2,
                "net {net:?}: got {:?}",
                emissions[&net]
            );
        }
        let total: U96F32 = emissions
            .values()
            .copied()
            .fold(U96F32::from_num(0), |acc, x| acc + x);
        assert!(total.to_bits().abs_diff(U96F32::from_num(9_000).to_bits()) <= 4);
    });
}

#[test]
fn max_subnet_emission_share_zero_and_disabled_subnets_receive_no_excess_and_matches_read_api() {
    new_test_ext(1).execute_with(|| {
        let [a, b, disabled] = gate_subnets();
        let zero_price = NetUid::from(14);
        NetworksAdded::<Test>::insert(zero_price, true);
        SubnetMechanism::<Test>::insert(zero_price, 1);
        let all_nets = [a, b, disabled, zero_price];
        for net in all_nets {
            FirstEmissionBlockNumber::<Test>::insert(net, 1);
            SubtokenEnabled::<Test>::insert(net, true);
            NetworkRegistrationAllowed::<Test>::insert(net, true);
        }

        PriceGateEnabled::<Test>::put(false);
        SubnetMovingPrice::<Test>::insert(a, I96F32::from_num(80));
        SubnetMovingPrice::<Test>::insert(b, I96F32::from_num(20));
        SubnetMovingPrice::<Test>::insert(disabled, I96F32::from_num(50));
        SubnetMovingPrice::<Test>::insert(zero_price, I96F32::from_num(0));
        SubnetEmissionEnabled::<Test>::insert(disabled, false);

        // Only 2 positive enabled subnets (a, b) with cap = 4_000 bps (40%):
        // 2 * 4_000 < 10_000 => equal split 50/50 between a and b; disabled and zero_price stay 0.
        MaxSubnetEmissionShare::<Test>::put(4_000);
        let emissions =
            SubtensorModule::get_subnet_block_emissions(&all_nets, U96F32::from_num(10_000));
        assert!(
            emissions[&a]
                .to_bits()
                .abs_diff(U96F32::from_num(5_000).to_bits())
                <= 2
        );
        assert!(
            emissions[&b]
                .to_bits()
                .abs_diff(U96F32::from_num(5_000).to_bits())
                <= 2
        );
        assert_eq!(emissions[&disabled], U96F32::from_num(0));
        assert_eq!(emissions[&zero_price], U96F32::from_num(0));

        // Read-only API matches live emissions for every subnet.
        let infos = SubtensorModule::get_all_emission_gate_info();
        for net in all_nets {
            let info = infos.iter().find(|i| i.netuid == net).unwrap();
            let expected = U96F32::from_num(
                U64F64::from_num(10_000u64).saturating_mul(U64F64::from_bits(info.final_weight)),
            );
            assert!(emissions[&net].to_bits().abs_diff(expected.to_bits()) <= 2);
        }
    });
}
