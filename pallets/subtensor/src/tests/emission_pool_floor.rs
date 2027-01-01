#![allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
use super::{gamma, mock::*};
use crate::*;
use alloc::collections::BTreeMap;
use substrate_fixed::types::{I96F32, U96F32};
use subtensor_runtime_common::NetUid;

const BLOCK_EMISSION: u64 = 500_000_000;

fn nets() -> Vec<NetUid> {
    let pools = [(300u64, 0.4), (600, 0.6), (5_000, 1.0), (40_000, 1.5)];
    SubtensorModule::set_emission_bar_rank(2);
    pools
        .iter()
        .enumerate()
        .map(|(i, &(pool, price))| {
            let net = NetUid::from(11 + i as u16);
            NetworksAdded::<Test>::insert(net, true);
            SubnetMechanism::<Test>::insert(net, 1);
            SubnetMovingPrice::<Test>::insert(net, I96F32::from_num(price));
            SubnetTAO::<Test>::insert(net, TaoBalance::from(pool * gamma::TAO));
            net
        })
        .collect()
}

fn emit(nets: &[NetUid], ramp: u64, floor: (u64, u16)) -> BTreeMap<NetUid, U96F32> {
    EmissionGateBar::<Test>::kill();
    FlowPriceLiquidityK::<Test>::put(ramp * gamma::TAO);
    EmissionPoolFloor::<Test>::put((floor.0 * gamma::TAO, floor.1));
    SubtensorModule::get_subnet_block_emissions(nets, U96F32::from_num(BLOCK_EMISSION))
}

fn total(emissions: &BTreeMap<NetUid, U96F32>) -> f64 {
    emissions.values().map(|e| e.to_num::<f64>()).sum()
}

#[test]
fn off_by_default_and_without_the_ramp() {
    new_test_ext(1).execute_with(|| {
        let nets = nets();
        assert_eq!(EmissionPoolFloor::<Test>::get(), (0, 0));
        let ramped = emit(&nets, 1_000, (0, 0));
        assert_eq!(emit(&nets, 1_000, (500, 0)), ramped);
        assert_eq!(emit(&nets, 1_000, (0, 100)), ramped);
        assert_eq!(emit(&nets, 0, (500, 100)), emit(&nets, 0, (0, 0)));
    });
}

#[test]
fn small_pools_keep_the_protected_amount() {
    new_test_ext(1).execute_with(|| {
        let nets = nets();
        let free = emit(&nets, 0, (0, 0));
        let ramped = emit(&nets, 1_000, (0, 0));
        let bar = EmissionGateBar::<Test>::get();
        let raised = emit(&nets, 1_000, (500, 100));
        assert_eq!(EmissionGateBar::<Test>::get(), bar);
        assert!((total(&raised) - BLOCK_EMISSION as f64).abs() < 1.0);
        for (net, pool) in nets.iter().zip([300.0, 500.0, 500.0, 500.0]) {
            let limit: f64 = pool * 1e9 * 0.01 / 7_200.0;
            let floor = limit.min(free[net].to_num::<f64>());
            assert!(raised[net].to_num::<f64>() > floor - 2.0);
            assert!(raised[net] <= ramped[net].max(free[net]));
        }
        let limit = 300.0 * 1e9 * 0.01 / 7_200.0;
        assert!(ramped[&nets[0]].to_num::<f64>() < limit);
        assert!((raised[&nets[0]].to_num::<f64>() - limit).abs() < 2.0);
    });
}

#[test]
fn a_subnet_without_price_or_emission_gets_nothing() {
    new_test_ext(1).execute_with(|| {
        let nets = nets();
        SubnetMovingPrice::<Test>::insert(nets[0], I96F32::from_num(0));
        SubnetEmissionEnabled::<Test>::insert(nets[1], false);
        let raised = emit(&nets, 1_000, (500, 100));
        assert_eq!(raised[&nets[0]], U96F32::from_num(0));
        assert_eq!(raised[&nets[1]], U96F32::from_num(0));
        assert!((total(&raised) - BLOCK_EMISSION as f64).abs() < 1.0);
    });
}

#[test]
fn every_floor_holds_and_the_total_is_kept() {
    let mut seed = 7u64;
    let mut next = |limit: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % limit
    };
    for _ in 0..500 {
        let count = 1 + next(140) as u16;
        let weights = |next: &mut dyn FnMut(u64) -> u64| -> Vec<u64> {
            (0..count).map(|_| next(4) * next(1_000_000)).collect()
        };
        let (paid, free) = (weights(&mut next), weights(&mut next));
        let (paid_sum, free_sum) = (paid.iter().sum::<u64>(), free.iter().sum::<u64>());
        if paid_sum == 0 || free_sum == 0 {
            continue;
        }
        let limit = 1 + next(5_000_000);
        let spread = |values: &[u64], sum: u64, cap: u64| -> BTreeMap<NetUid, U96F32> {
            values
                .iter()
                .enumerate()
                .map(|(i, &v)| {
                    let e = U96F32::from_num(BLOCK_EMISSION) * U96F32::from_num(v)
                        / U96F32::from_num(sum);
                    (NetUid::from(i as u16), e.min(U96F32::from_num(cap)))
                })
                .collect()
        };
        let before = spread(&paid, paid_sum, u64::from(u32::MAX));
        let floors = spread(&free, free_sum, limit);
        let mut after = before.clone();
        SubtensorModule::raise_to_floors(&mut after, &floors);
        assert!((total(&after) - total(&before)).abs() < 1.0);
        for (net, floor) in &floors {
            assert!(after[net].to_num::<f64>() > floor.to_num::<f64>() - 1.0);
            assert!(after[net] <= before[net].max(*floor));
        }
    }
}
