//! The slow price S (v2.2): one integer EMA of the spot alpha price per subnet,
//! `S += (spot - S) / tau` every block. It ranks subnets for deregistration and prices
//! lending; emission keeps the moving price.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use frame_support::assert_ok;
use sp_core::U256;
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::NetUid;
use subtensor_swap_interface::SwapHandler;

use super::mock::*;
use crate::migrations::migrate_seed_slow_price::{MIGRATION_NAME, migrate_seed_slow_price};
use crate::*;

const RAO: u64 = 1_000_000_000;

fn price(value: f64) -> U64F64 {
    U64F64::from_num(value)
}

fn subnet(seed: u64) -> NetUid {
    add_dynamic_network(&U256::from(seed), &U256::from(seed + 1))
}

fn spot(netuid: NetUid) -> U64F64 {
    <Test as Config>::SwapInterface::current_alpha_price(netuid)
}

fn slow(netuid: NetUid) -> U64F64 {
    SubnetSlowPrice::<Test>::get(netuid).expect("the subnet has a slow price")
}

#[test]
fn a_step_moves_one_tau_th_of_the_gap_and_never_passes_spot() {
    let step = SubtensorModule::slow_price_step;
    // Up and down by gap / tau, on the raw bits.
    assert_eq!(step(price(1.0), price(2.0), 4), price(1.25));
    assert_eq!(step(price(2.0), price(1.0), 4), price(1.75));
    assert_eq!(step(price(1.0), price(1.0), 4), price(1.0));
    // A time constant of one block is the spot price.
    assert_eq!(step(price(0.5), price(3.0), 1), price(3.0));
    assert_eq!(step(price(3.0), price(0.5), 1), price(0.5));
    // The gap is divided as an integer: a gap below tau bits does not move S.
    let near = U64F64::from_bits(price(1.0).to_bits() + 50_399);
    assert_eq!(step(price(1.0), near, 50_400), price(1.0));
    assert_eq!(step(near, price(1.0), 50_400), near);
    // The ends of the range do not overflow.
    let max = U64F64::from_bits(u128::MAX);
    assert_eq!(step(price(0.0), max, 1), max);
    assert_eq!(step(max, price(0.0), 1), price(0.0));
    assert!(step(max, price(0.0), 2) < max);
}

#[test]
fn s_converges_to_a_constant_spot_within_the_time_constant() {
    // The default time constant: 7 days of blocks.
    let tau = 50_400;
    for (start, target) in [(0.01, 0.04), (0.04, 0.01)] {
        let (start, target) = (price(start), price(target));
        let gap = |s: U64F64| s.max(target) - s.min(target);
        let mut s = start;
        for _ in 0..tau {
            let next = SubtensorModule::slow_price_step(s, target, tau);
            // Monotone toward spot.
            assert!(gap(next) <= gap(s));
            s = next;
        }
        // One time constant closes the gap to 1/e of it (0.3679).
        let left = gap(s).to_num::<f64>() / gap(start).to_num::<f64>();
        assert!((0.3678..0.3680).contains(&left), "{left}");
        for _ in 0..(9 * tau) {
            s = SubtensorModule::slow_price_step(s, target, tau);
        }
        // Ten time constants: within 0.005% of it.
        assert!(gap(s).to_num::<f64>() / gap(start).to_num::<f64>() < 0.00005);
    }
}

#[test]
fn registration_seeds_s_at_spot_and_dissolution_removes_it() {
    new_test_ext(1).execute_with(|| {
        let netuid = subnet(10);
        assert!(spot(netuid) > price(0.0));
        assert_eq!(slow(netuid), spot(netuid));

        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let mut guard = 0u32;
        while CurrentDissolveCleanupStatus::<Test>::get().is_some()
            || DissolveCleanupQueue::<Test>::get().contains(&netuid)
        {
            guard += 1;
            assert!(guard < 256, "dissolve cleanup stalled");
            run_block_idle();
        }
        assert!(!SubnetSlowPrice::<Test>::contains_key(netuid));
    });
}

#[test]
fn every_block_steps_s_for_every_live_subnet_with_shorting_off() {
    new_test_ext(1).execute_with(|| {
        assert!(!pallet_lending::IsShortingEnabled::<Test>::get());
        let started = subnet(10);
        let idle = add_dynamic_network_without_emission_block(&U256::from(20), &U256::from(21));
        SlowPriceTimeConstant::<Test>::put(4);
        for netuid in [started, idle] {
            SubnetSlowPrice::<Test>::insert(netuid, price(1.0));
            setup_reserves(netuid, (3_000 * RAO).into(), (1_000 * RAO).into());
            assert_eq!(spot(netuid), price(3.0));
        }
        SubnetSlowPrice::<Test>::insert(NetUid::ROOT, price(1.0));

        SubtensorModule::update_moving_prices();
        for netuid in [started, idle] {
            assert_eq!(slow(netuid), price(1.5));
        }
        SubtensorModule::update_moving_prices();
        assert_eq!(slow(started), price(1.875));
        // Root has no price of its own to follow.
        assert_eq!(slow(NetUid::ROOT), price(1.0));

        // A subnet without one starts at spot.
        SubnetSlowPrice::<Test>::remove(started);
        assert_eq!(SubtensorModule::get_slow_alpha_price(started), price(3.0));
        SubtensorModule::update_moving_prices();
        assert_eq!(slow(started), price(3.0));
    });
}

#[test]
fn the_time_constant_sets_the_step() {
    new_test_ext(1).execute_with(|| {
        assert_eq!(SlowPriceTimeConstant::<Test>::get(), 50_400);
        let netuid = subnet(10);
        setup_reserves(netuid, (2_000 * RAO).into(), (1_000 * RAO).into());
        for (tau, expected) in [(2u64, 1.5), (4, 1.25), (1, 2.0)] {
            SlowPriceTimeConstant::<Test>::put(tau);
            SubnetSlowPrice::<Test>::insert(netuid, price(1.0));
            SubtensorModule::update_moving_prices();
            assert_eq!(slow(netuid), price(expected));
        }
    });
}

#[test]
fn pruning_ranks_by_s_and_not_by_the_moving_prices() {
    new_test_ext(0).execute_with(|| {
        let n1 = subnet(10);
        let n2 = subnet(20);
        System::set_block_number(SubtensorModule::get_network_immunity_period() + 10);

        // Every faster price says n1 is the cheaper subnet; S says n2.
        for (netuid, fast, s) in [(n1, 0.001, 0.02), (n2, 0.5, 0.01)] {
            SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(fast));
            SubnetFastMovingPrice::<Test>::insert(netuid, price(fast));
            SubnetSlowPrice::<Test>::insert(netuid, price(s));
        }
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n2));

        SubnetSlowPrice::<Test>::insert(n1, price(0.009));
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n1));

        // Equal S: the earlier registration goes, whatever the moving prices say.
        SubnetSlowPrice::<Test>::insert(n1, price(0.01));
        NetworkRegisteredAt::<Test>::insert(n1, 2);
        NetworkRegisteredAt::<Test>::insert(n2, 1);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n2));
        NetworkRegisteredAt::<Test>::insert(n1, 1);
        NetworkRegisteredAt::<Test>::insert(n2, 2);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n1));
    });
}

#[test]
fn emission_shares_follow_the_moving_price_and_not_s() {
    new_test_ext(1).execute_with(|| {
        let n1 = subnet(10);
        let n2 = subnet(20);
        let shares = || {
            let shares = SubtensorModule::get_shares(&[n1, n2]);
            (shares[&n1], shares[&n2])
        };
        for netuid in [n1, n2] {
            SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(0.25));
        }
        SubnetSlowPrice::<Test>::insert(n1, price(0.01));
        SubnetSlowPrice::<Test>::insert(n2, price(1.0));
        let equal = shares();
        assert_eq!(equal.0, equal.1);

        // S the other way round changes nothing.
        SubnetSlowPrice::<Test>::insert(n1, price(1.0));
        SubnetSlowPrice::<Test>::insert(n2, price(0.01));
        assert_eq!(shares(), equal);

        // The moving price does.
        SubnetMovingPrice::<Test>::insert(n1, I96F32::from_num(0.75));
        let (s1, s2) = shares();
        assert!(s1 > s2);
    });
}

#[test]
fn the_migration_seeds_s_from_the_moving_price_once() {
    new_test_ext(1).execute_with(|| {
        let n1 = subnet(10);
        let n2 = subnet(20);
        for (netuid, moving) in [(n1, 0.0125), (n2, 0.5)] {
            SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(moving));
            SubnetSlowPrice::<Test>::remove(netuid);
            setup_reserves(netuid, (3_000 * RAO).into(), (1_000 * RAO).into());
        }
        HasMigrationRun::<Test>::remove(MIGRATION_NAME);

        migrate_seed_slow_price::<Test>();

        assert!(HasMigrationRun::<Test>::get(MIGRATION_NAME));
        for netuid in [n1, n2] {
            assert_eq!(
                slow(netuid),
                SubtensorModule::get_moving_alpha_price(netuid)
            );
            assert_ne!(slow(netuid), spot(netuid));
        }
        assert!(!SubnetSlowPrice::<Test>::contains_key(NetUid::ROOT));

        // A second run leaves S where the blocks since have taken it.
        SubnetSlowPrice::<Test>::insert(n1, price(7.0));
        let weight = migrate_seed_slow_price::<Test>();
        assert_eq!(slow(n1), price(7.0));
        assert_eq!(
            weight,
            <Test as frame_system::Config>::DbWeight::get().reads(1)
        );
    });
}
