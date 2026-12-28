#![allow(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]
use super::{gamma, mock::*};
use crate::coinbase::emission_reserve_cap::{BLOCKS_PER_DAY, cap_and_redistribute};
use crate::*;
use alloc::collections::BTreeMap;
use sp_core::U256;
use substrate_fixed::types::{I96F32, U96F32};
use subtensor_runtime_common::{NetUid, Token};

const TAO: u64 = gamma::TAO;
/// Half a TAO per block, as on mainnet.
const BLOCK_EMISSION: u64 = TAO / 2;

/// Subnets 11.. with the given `(moving price, reserve in TAO)`; price gate off so a
/// subnet's uncapped share is its price share.
fn subnets(pools: &[(f64, u64)]) -> Vec<NetUid> {
    System::set_block_number(1);
    PriceGateEnabled::<Test>::put(false);
    let nets = pools
        .iter()
        .enumerate()
        .map(|(i, &(price, reserve))| {
            let net = NetUid::from(11 + i as u16);
            NetworksAdded::<Test>::insert(net, true);
            SubnetMechanism::<Test>::insert(net, 1);
            SubnetMovingPrice::<Test>::insert(net, I96F32::from_num(price));
            SubnetTAO::<Test>::insert(net, TaoBalance::from(reserve * TAO));
            net
        })
        .collect();
    // After the subnets exist, so their flow counters are initialized.
    SubtensorModule::start_flow();
    nets
}

fn emit(nets: &[NetUid]) -> BTreeMap<NetUid, U96F32> {
    SubtensorModule::get_subnet_block_emissions(nets, U96F32::from_num(BLOCK_EMISSION))
}

fn total(emissions: &BTreeMap<NetUid, U96F32>) -> U96F32 {
    emissions.values().fold(U96F32::from_num(0), |s, &e| s + e)
}

/// Per-block cap in rao for a matured reserve of `reserve` TAO.
fn cap(reserve: f64, bps: u16) -> f64 {
    reserve * TAO as f64 * f64::from(bps) / 10_000.0 / BLOCKS_PER_DAY as f64
}

fn close(a: U96F32, b: f64) {
    let a = a.to_num::<f64>();
    assert!((a - b).abs() < 1.0, "{a} != {b}");
}

#[test]
fn blocks_per_day_is_a_twelve_second_day() {
    assert_eq!(BLOCKS_PER_DAY, 7_200);
}

#[test]
fn zero_bps_leaves_emissions_bit_for_bit() {
    new_test_ext(1).execute_with(|| {
        let nets = subnets(&[(0.02, 350), (0.12, 190_000), (0.01, 0)]);
        assert_eq!(EmissionReserveCapBps::<Test>::get(), 0);
        let before = emit(&nets);
        // A cap no subnet reaches changes nothing either.
        SubnetTAO::<Test>::insert(nets[2], TaoBalance::from(1_000_000 * TAO));
        SubnetTAO::<Test>::insert(nets[0], TaoBalance::from(1_000_000 * TAO));
        EmissionReserveCapBps::<Test>::put(u16::MAX);
        assert_eq!(emit(&nets), before);
    });
}

#[test]
fn high_price_in_a_shallow_pool_is_capped_and_the_rest_redistributed() {
    new_test_ext(1).execute_with(|| {
        // The thin pool would take a third of all emission on price alone.
        let nets = subnets(&[(0.1, 400), (0.15, 400_000), (0.05, 200_000)]);
        let uncapped = emit(&nets);
        EmissionReserveCapBps::<Test>::put(100);
        let capped = emit(&nets);

        close(capped[&nets[0]], cap(400.0, 100));
        assert!(uncapped[&nets[0]] > capped[&nets[0]] * U96F32::from_num(100));
        // Nothing is lost, and the other two keep their 3:1 ratio.
        let total = total(&capped);
        assert!(total <= U96F32::from_num(BLOCK_EMISSION));
        assert!(U96F32::from_num(BLOCK_EMISSION) - total < 1);
        let ratio = capped[&nets[1]].to_num::<f64>() / capped[&nets[2]].to_num::<f64>();
        assert!((ratio - 3.0).abs() < 1e-6);
    });
}

#[test]
fn redistribution_cannot_push_a_subnet_over_its_own_cap() {
    let nets: Vec<NetUid> = (1u16..=4).map(NetUid::from).collect();
    let map = |v: [u64; 4]| -> BTreeMap<NetUid, U96F32> {
        nets.iter().copied().zip(v.map(U96F32::from_num)).collect()
    };
    // 1 is over its cap. Its excess alone lifts 2 over its cap, whose excess lifts 3.
    let mut emissions = map([600, 200, 150, 50]);
    let caps = map([100, 300, 400, 10_000]);
    cap_and_redistribute(&mut emissions, &caps);
    assert_eq!(emissions[&nets[0]], U96F32::from_num(100));
    assert_eq!(emissions[&nets[1]], U96F32::from_num(300));
    assert_eq!(emissions[&nets[2]], U96F32::from_num(400));
    close(emissions[&nets[3]], 200.0);
}

#[test]
fn emission_no_subnet_can_take_is_left_over() {
    new_test_ext(1).execute_with(|| {
        let nets = subnets(&[(0.1, 400), (0.2, 100)]);
        EmissionReserveCapBps::<Test>::put(100);
        let capped = emit(&nets);
        close(capped[&nets[0]], cap(400.0, 100));
        close(capped[&nets[1]], cap(100.0, 100));
    });
}

#[test]
fn coinbase_injects_the_cap_and_burns_what_no_subnet_can_take() {
    new_test_ext(1).execute_with(|| {
        let net = add_dynamic_network(&U256::from(1), &U256::from(2));
        setup_reserves(net, (400 * TAO).into(), (40_000 * TAO).into());
        SubnetMovingPrice::<Test>::insert(net, I96F32::from_num(0.01));
        SubtensorModule::init_flow(net);
        let run = || {
            let before = (SubnetTAO::<Test>::get(net), TotalTaoBurned::<Test>::get());
            SubtensorModule::run_coinbase(SubtensorModule::mint_tao(BLOCK_EMISSION.into()));
            (
                (SubnetTAO::<Test>::get(net) - before.0).to_u64(),
                (TotalTaoBurned::<Test>::get() - before.1).to_u64(),
            )
        };
        // Without the cap the only subnet takes the whole block.
        let (pool, burned) = run();
        assert!(
            pool.abs_diff(BLOCK_EMISSION) <= 2 && burned <= 2,
            "{pool} {burned}"
        );

        EmissionReserveCapBps::<Test>::put(100);
        // Registration funded the pool in this block, so none of that TAO counts yet.
        let funding = SubnetInitialFunding::<Test>::get(net).unwrap().0;
        assert!(funding > 0);
        let matured = SubnetTAO::<Test>::get(net).to_u64() - funding;
        let (pool, burned) = run();
        assert!(
            (pool as f64 - cap(matured as f64 / TAO as f64, 100)).abs() <= 2.0,
            "{pool}"
        );
        assert!(
            (pool + burned).abs_diff(BLOCK_EMISSION) <= 2,
            "{pool} {burned}"
        );
    });
}

#[test]
fn fresh_stake_and_initial_funding_do_not_raise_the_cap() {
    new_test_ext(1).execute_with(|| {
        let nets = subnets(&[(0.1, 400), (0.2, 1_000_000)]);
        EmissionReserveCapBps::<Test>::put(100);
        let before = emit(&nets)[&nets[0]];

        // A flash buy raises the reserve and the unmatured stake by the same amount.
        SubnetTAO::<Test>::insert(nets[0], TaoBalance::from(5_400 * TAO));
        SubtensorModule::flow_buy(nets[0], (5_000 * TAO).into());
        assert_eq!(emit(&nets)[&nets[0]], before);

        // It counts once it has stayed.
        System::set_block_number(1 + 60 * 216_000);
        close(emit(&nets)[&nets[0]], cap(5_400.0, 100));

        // The registration deposit in a new pool counts the same way.
        let fresh = NetUid::from(20);
        NetworksAdded::<Test>::insert(fresh, true);
        SubnetMechanism::<Test>::insert(fresh, 1);
        SubnetMovingPrice::<Test>::insert(fresh, I96F32::from_num(0.1));
        SubnetTAO::<Test>::insert(fresh, TaoBalance::from(150 * TAO));
        SubtensorModule::record_initial_pool_funding(fresh, (150 * TAO).into());
        assert_eq!(emit(&[nets[1], fresh])[&fresh], U96F32::from_num(0));
    });
}

#[test]
fn splitting_a_deposit_across_subnets_does_not_raise_its_cap() {
    new_test_ext(1).execute_with(|| {
        let nets = subnets(&[
            (0.1, 900),
            (0.1, 300),
            (0.1, 300),
            (0.1, 300),
            (0.6, 500_000),
        ]);
        EmissionReserveCapBps::<Test>::put(100);
        let emissions = emit(&nets);
        let split = nets[1..4]
            .iter()
            .fold(0.0, |s, n| s + emissions[n].to_num::<f64>());
        assert!((emissions[&nets[0]].to_num::<f64>() - split).abs() < 1.0);
    });
}

#[test]
fn disabled_subnets_stay_at_zero() {
    new_test_ext(1).execute_with(|| {
        let nets = subnets(&[(0.1, 400), (0.2, 200_000), (0.3, 300_000)]);
        SubnetEmissionEnabled::<Test>::insert(nets[2], false);
        EmissionReserveCapBps::<Test>::put(100);
        let capped = emit(&nets);
        assert_eq!(capped[&nets[2]], U96F32::from_num(0));
        close(capped[&nets[0]], cap(400.0, 100));
    });
}

#[test]
fn random_emissions_never_exceed_caps_or_the_block_total() {
    // xorshift64: deterministic without a dependency.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |bound: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    };
    for _ in 0..500 {
        let n = 1 + next(160) as u16;
        let mut emissions = BTreeMap::new();
        let mut caps = BTreeMap::new();
        for id in 1..=n {
            let net = NetUid::from(id);
            let magnitude = 10u64.pow(next(9) as u32);
            emissions.insert(net, U96F32::from_num(next(10 * magnitude)));
            let magnitude = 10u64.pow(next(9) as u32);
            caps.insert(net, U96F32::from_num(next(10 * magnitude)));
        }
        let original = emissions.clone();
        cap_and_redistribute(&mut emissions, &caps);
        assert!(total(&emissions) <= total(&original));
        let mut all_capped = true;
        for (net, &e) in &emissions {
            assert!(e <= caps[net] || original[net] == 0);
            if original[net] > 0 && e < caps[net] {
                all_capped = false;
                assert!(e.to_num::<f64>() >= original[net].to_num::<f64>() * (1.0 - 1e-6) - 1e-3);
            }
        }
        if !all_capped {
            let lost = (total(&original) - total(&emissions)).to_num::<f64>();
            assert!(lost < 1.0, "lost {lost}");
        }
    }
}

#[test]
fn weight_charges_the_cap_reads() {
    new_test_ext(1).execute_with(|| {
        let db = frame_support::weights::constants::RocksDbWeight::get();
        TotalNetworks::<Test>::put(128);
        let off = SubtensorModule::flow_gate_weight();
        EmissionReserveCapBps::<Test>::put(100);
        let on = SubtensorModule::flow_gate_weight();
        assert!(on.all_gte(off.saturating_add(db.reads(3 * 128))));
    });
}
