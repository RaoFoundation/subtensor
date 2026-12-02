//! The slow price `S`: one integer moving average of the spot alpha price per subnet,
//! `S += (spot - S) / tau` every block. Lending alone reads it. The deregistration ranking
//! and emission keep the moving price, and nothing here changes either.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use frame_support::{assert_ok, traits::Hooks};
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

/// A small deterministic generator (xorshift), so the property tests repeat exactly.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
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
    // The gap is divided as an integer and rounded toward zero: a gap below tau bits does
    // not move S.
    let near = U64F64::from_bits(price(1.0).to_bits() + 50_399);
    assert_eq!(step(price(1.0), near, 50_400), price(1.0));
    assert_eq!(step(near, price(1.0), 50_400), near);
    let one_bit = U64F64::from_bits(price(1.0).to_bits() + 50_400);
    assert_eq!(
        step(price(1.0), one_bit, 50_400),
        U64F64::from_bits(price(1.0).to_bits() + 1)
    );
    // The ends of the range do not overflow.
    let max = U64F64::from_bits(u128::MAX);
    assert_eq!(step(price(0.0), max, 1), max);
    assert_eq!(step(max, price(0.0), 1), price(0.0));
    assert!(step(max, price(0.0), 2) < max);
    // A time constant of zero, which the setter refuses, leaves S where it is.
    assert_eq!(step(price(1.0), price(2.0), 0), price(1.0));
}

#[test]
fn a_step_stays_between_s_and_spot_for_any_inputs() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..20_000 {
        let s = U64F64::from_bits(u128::from(rng.next()) << rng.below(64));
        let spot = U64F64::from_bits(u128::from(rng.next()) << rng.below(64));
        let tau = 1 + rng.below(648_000);
        let next = SubtensorModule::slow_price_step(s, spot, tau);
        assert!(next >= s.min(spot) && next <= s.max(spot));
        // The move is the gap over tau, rounded toward zero.
        let gap = s.max(spot).to_bits() - s.min(spot).to_bits();
        let moved = next.max(s).to_bits() - next.min(s).to_bits();
        assert_eq!(moved, gap / u128::from(tau));
    }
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
fn a_step_moves_every_live_subnet_and_not_root() {
    new_test_ext(1).execute_with(|| {
        let started = subnet(10);
        let idle = add_dynamic_network_without_emission_block(&U256::from(20), &U256::from(21));
        SlowPriceTimeConstant::<Test>::put(4);
        for netuid in [started, idle] {
            SubnetSlowPrice::<Test>::insert(netuid, price(1.0));
            setup_reserves(netuid, (3_000 * RAO).into(), (1_000 * RAO).into());
            assert_eq!(spot(netuid), price(3.0));
        }
        SubnetSlowPrice::<Test>::insert(NetUid::ROOT, price(1.0));

        // A subnet with no first emission block is live too: it steps like the other.
        SubtensorModule::update_slow_prices();
        for netuid in [started, idle] {
            assert_eq!(slow(netuid), price(1.5));
        }
        SubtensorModule::update_slow_prices();
        assert_eq!(slow(started), price(1.875));
        // Root has no price of its own to follow.
        assert_eq!(slow(NetUid::ROOT), price(1.0));

        // A subnet with no stored value reads spot, and its first step stores spot.
        SubnetSlowPrice::<Test>::remove(started);
        assert_eq!(SubtensorModule::get_slow_alpha_price(started), price(3.0));
        SubtensorModule::update_slow_prices();
        assert_eq!(slow(started), price(3.0));
    });
}

#[test]
fn the_step_weight_counts_the_subnets_it_reads_and_writes() {
    new_test_ext(1).execute_with(|| {
        let db = <Test as frame_system::Config>::DbWeight::get();
        let listed = SubtensorModule::get_all_subnet_netuids().len() as u64;
        let stepped = SubtensorModule::get_all_subnet_netuids()
            .into_iter()
            .filter(|netuid| !netuid.is_root())
            .count() as u64;
        assert_eq!(
            SubtensorModule::update_slow_prices(),
            db.reads(listed + 1) + db.reads_writes(stepped * 5, stepped)
        );
        subnet(10);
        subnet(20);
        assert_eq!(
            SubtensorModule::update_slow_prices(),
            db.reads(listed + 3) + db.reads_writes((stepped + 2) * 5, stepped + 2)
        );
    });
}

#[test]
fn every_block_steps_s_once_after_the_block_step() {
    new_test_ext(1).execute_with(|| {
        let netuid = subnet(10);
        setup_reserves(netuid, (3_000 * RAO).into(), (1_000 * RAO).into());
        SlowPriceTimeConstant::<Test>::put(7_200);
        SubnetSlowPrice::<Test>::insert(netuid, price(1.0));
        for _ in 0..5 {
            let before = slow(netuid);
            let block = System::block_number() + 1;
            System::set_block_number(block);
            let weight = SubtensorModule::on_initialize(block);
            // One step, toward the spot price the block's own emission left.
            let expected = SubtensorModule::slow_price_step(before, spot(netuid), 7_200);
            assert_eq!(slow(netuid), expected);
            assert!(expected > before);
            // The hook's weight includes the step.
            assert!(weight.ref_time() > 0);
        }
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
            SubtensorModule::update_slow_prices();
            assert_eq!(slow(netuid), price(expected));
        }
    });
}

#[test]
fn the_setter_stores_the_time_constant_and_emits_its_event() {
    new_test_ext(1).execute_with(|| {
        SubtensorModule::set_slow_price_time_constant(7_200);
        assert_eq!(SlowPriceTimeConstant::<Test>::get(), 7_200);
        System::assert_last_event(Event::SlowPriceTimeConstantSet(7_200).into());
    });
}

/// The deregistration rule of mainnet, written out again: among the live non-root subnets out
/// of immunity, the lowest moving price goes, and the earliest registration on a tie.
fn mainnet_prune_candidate() -> Option<NetUid> {
    let now = SubtensorModule::get_current_block_as_u64();
    let immunity = SubtensorModule::get_network_immunity_period();
    let mut candidate: Option<(NetUid, U64F64, u64)> = None;
    for (netuid, added) in NetworksAdded::<Test>::iter() {
        let registered_at = NetworkRegisteredAt::<Test>::get(netuid);
        if !added || netuid.is_root() || now < registered_at + immunity {
            continue;
        }
        let moving = SubtensorModule::get_moving_alpha_price(netuid);
        let goes = match candidate {
            None => true,
            Some((_, lowest, earliest)) => {
                moving < lowest || (moving == lowest && registered_at < earliest)
            }
        };
        if goes {
            candidate = Some((netuid, moving, registered_at));
        }
    }
    candidate.map(|(netuid, _, _)| netuid)
}

// Invariant 14: the deregistration ranking is mainnet's. It reads the moving price and the
// registration block, and the slow price never changes its answer.
#[test]
fn pruning_ranks_by_the_moving_price_and_never_by_s() {
    new_test_ext(0).execute_with(|| {
        let n1 = subnet(10);
        let n2 = subnet(20);
        System::set_block_number(SubtensorModule::get_network_immunity_period() + 10);

        // The moving price says n1 is the cheaper subnet; S says n2.
        for (netuid, moving, s) in [(n1, 0.001, 0.02), (n2, 0.5, 0.01)] {
            SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(moving));
            SubnetSlowPrice::<Test>::insert(netuid, price(s));
        }
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n1));

        // Whatever S is, the answer stays.
        for s in [0.0, 0.000_001, 0.5, 1_000.0] {
            SubnetSlowPrice::<Test>::insert(n1, price(s));
            assert_eq!(SubtensorModule::get_network_to_prune(), Some(n1));
        }
        SubnetSlowPrice::<Test>::remove(n1);
        SubnetSlowPrice::<Test>::remove(n2);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n1));

        // The moving price changes it.
        SubnetMovingPrice::<Test>::insert(n1, I96F32::from_num(0.75));
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n2));

        // Equal moving prices: the earlier registration goes, whatever S says.
        SubnetMovingPrice::<Test>::insert(n1, I96F32::from_num(0.5));
        SubnetSlowPrice::<Test>::insert(n1, price(9.0));
        SubnetSlowPrice::<Test>::insert(n2, price(0.001));
        NetworkRegisteredAt::<Test>::insert(n1, 1);
        NetworkRegisteredAt::<Test>::insert(n2, 2);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n1));
        NetworkRegisteredAt::<Test>::insert(n1, 2);
        NetworkRegisteredAt::<Test>::insert(n2, 1);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n2));
    });
}

// Invariant 14, as a property: on random subnets with random moving prices, registration
// blocks and slow prices, `get_network_to_prune` is the mainnet rule, and it is the same
// before and after the slow prices are shuffled, stepped and removed.
#[test]
fn pruning_is_the_mainnet_rule_for_any_slow_prices() {
    new_test_ext(0).execute_with(|| {
        let subnets: Vec<NetUid> = (0..6).map(|index| subnet(100 + 10 * index)).collect();
        let mut rng = Rng(0x00C0_FFEE_1234_5678);
        let immunity = SubtensorModule::get_network_immunity_period();
        for _ in 0..300 {
            System::set_block_number(immunity + 1_000);
            for netuid in subnets.iter().copied() {
                // A few price levels, so ties happen; some subnets are still immune.
                let moving = [0.0, 0.01, 0.01, 0.2, 3.0][rng.below(5) as usize];
                SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(moving));
                NetworkRegisteredAt::<Test>::insert(netuid, rng.below(immunity + 1_200));
                SubnetSlowPrice::<Test>::insert(netuid, U64F64::from_bits(u128::from(rng.next())));
            }
            let expected = mainnet_prune_candidate();
            assert_eq!(SubtensorModule::get_network_to_prune(), expected);

            for netuid in subnets.iter().copied() {
                match rng.below(3) {
                    0 => SubnetSlowPrice::<Test>::remove(netuid),
                    1 => SubnetSlowPrice::<Test>::insert(netuid, price(0.0)),
                    _ => SubnetSlowPrice::<Test>::insert(
                        netuid,
                        U64F64::from_bits(u128::from(rng.next()) << 32),
                    ),
                }
            }
            assert_eq!(SubtensorModule::get_network_to_prune(), expected);
            SubtensorModule::update_slow_prices();
            assert_eq!(SubtensorModule::get_network_to_prune(), expected);
        }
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
fn the_step_writes_nothing_the_coinbase_or_the_ranking_reads() {
    new_test_ext(1).execute_with(|| {
        let n1 = subnet(10);
        let n2 = subnet(20);
        setup_reserves(n1, (3_000 * RAO).into(), (1_000 * RAO).into());
        let snapshot = || {
            [n1, n2].map(|netuid| {
                (
                    SubnetMovingPrice::<Test>::get(netuid),
                    SubnetTAO::<Test>::get(netuid),
                    SubnetAlphaIn::<Test>::get(netuid),
                    SubnetAlphaOut::<Test>::get(netuid),
                    spot(netuid),
                )
            })
        };
        let before = snapshot();
        for _ in 0..10 {
            SubtensorModule::update_slow_prices();
        }
        assert_eq!(snapshot(), before);
    });
}

#[test]
fn the_migration_seeds_s_from_the_moving_price_once() {
    new_test_ext(1).execute_with(|| {
        let n1 = subnet(10);
        let n2 = subnet(20);
        let kept = subnet(30);
        for (netuid, moving) in [(n1, 0.0125), (n2, 0.5), (kept, 0.3)] {
            SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(moving));
            SubnetSlowPrice::<Test>::remove(netuid);
            setup_reserves(netuid, (3_000 * RAO).into(), (1_000 * RAO).into());
        }
        // A subnet that already has a slow price keeps it.
        SubnetSlowPrice::<Test>::insert(kept, price(0.07));
        SlowPriceTimeConstant::<Test>::kill();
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
        assert_eq!(slow(kept), price(0.07));
        assert!(!SubnetSlowPrice::<Test>::contains_key(NetUid::ROOT));
        // The default time constant is written, so a later change of the default does not
        // move a live chain.
        assert!(SlowPriceTimeConstant::<Test>::exists());
        assert_eq!(SlowPriceTimeConstant::<Test>::get(), 50_400);

        // A second run leaves S where the blocks since have taken it.
        SubnetSlowPrice::<Test>::insert(n1, price(7.0));
        SlowPriceTimeConstant::<Test>::put(9_000);
        let weight = migrate_seed_slow_price::<Test>();
        assert_eq!(slow(n1), price(7.0));
        assert_eq!(SlowPriceTimeConstant::<Test>::get(), 9_000);
        assert_eq!(
            weight,
            <Test as frame_system::Config>::DbWeight::get().reads(1)
        );
    });
}
