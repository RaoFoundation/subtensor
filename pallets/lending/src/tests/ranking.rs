//! Invariant 14: the deregistration ranking is mainnet's. `get_network_to_prune` reads the
//! moving price and the registration block of each subnet, as on `main`, and nothing lending
//! stores or does changes its answer.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::{NetworkRegisteredAt, NetworksAdded, SubnetMovingPrice};
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::{DebtIndexes, TotalPositions};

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

/// Three lending subnets out of immunity.
fn three_subnets() -> [NetUid; 3] {
    let subnets = [lending_subnet(), another_subnet(1), another_subnet(2)];
    System::set_block_number(SubtensorModule::get_network_immunity_period() + 1_000);
    subnets
}

#[test]
fn the_ranking_reads_the_moving_price_and_the_registration_block() {
    new_test_ext().execute_with(|| {
        let [n1, n2, n3] = three_subnets();
        for (netuid, moving) in [(n1, 0.5), (n2, 0.001), (n3, 0.2)] {
            set_moving(netuid, moving);
        }
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n2));
        // The spot price of a pool does not count: only its moving price does.
        set_spot(n1, 0.000_001);
        set_spot(n2, 9.0);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n2));
        set_moving(n2, 0.75);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n3));
        // Equal moving prices: the earlier registration goes.
        set_moving(n1, 0.2);
        NetworkRegisteredAt::<Test>::insert(n1, 1);
        NetworkRegisteredAt::<Test>::insert(n3, 2);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n1));
        NetworkRegisteredAt::<Test>::insert(n1, 2);
        NetworkRegisteredAt::<Test>::insert(n3, 1);
        assert_eq!(SubtensorModule::get_network_to_prune(), Some(n3));
    });
}

// Invariant 12 of the longs: opening or holding a long does not by itself move the price the
// ranking reads. A lift takes TAO and alpha out of the pool in the pool's own ratio.
#[test]
fn opening_and_holding_longs_does_not_move_the_ranking() {
    new_test_ext().execute_with(|| {
        let [n1, n2, n3] = three_subnets();
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        for (netuid, moving) in [(n1, 0.5), (n2, 0.3), (n3, 0.2)] {
            set_moving(netuid, moving);
        }
        let ranked = || {
            (
                SubtensorModule::get_network_to_prune(),
                [n1, n2, n3].map(moving),
                [n1, n2, n3].map(spot),
            )
        };
        let before = ranked();
        assert_eq!(before.0, Some(n3));
        // The largest long the cap allows, on the subnet that is next to go.
        give_stake(alice(), long_hotkey(), n3, START_STAKE);
        begin_block_on(n3);
        assert_ok!(open_long(alice(), n3, POOL_TAO / 101, 50_000 * RAO));
        // Neither the moving price nor the spot price of any subnet moved.
        assert_eq!(ranked(), before);
        assert_eq!(mainnet_prune_candidate(), Some(n3));
        // A charge sells a little collateral for the interest: the spot price of that
        // subnet falls by that sale, as by any sale. The ranking reads the moving price,
        // which lending never writes.
        step_lending(2_000);
        assert_eq!(long_charges().len(), 1);
        assert!(spot(n3) < before.2[2]);
        assert_eq!([n1, n2].map(spot), [before.2[0], before.2[1]]);
        assert_eq!(SubtensorModule::get_network_to_prune(), before.0);
        assert_eq!([n1, n2, n3].map(moving), before.1);
        // A default deposits alpha with no TAO: the spot price falls further, and the
        // ranking still does not move. A long with one rao of collateral left defaults at
        // its next charge.
        let after_charge = spot(n3);
        set_long_collateral(n3, alice(), 1);
        run_lending_to(charge_block(Side::Long, alice(), n3));
        assert!(long(alice(), n3).is_none());
        assert!(spot(n3) < after_charge);
        assert_eq!(SubtensorModule::get_network_to_prune(), before.0);
        assert_eq!([n1, n2, n3].map(moving), before.1);
        assert_invariants();
    });
}

#[test]
fn property_the_ranking_is_the_mainnet_rule_whatever_lending_holds() {
    new_test_ext().execute_with(|| {
        let subnets = three_subnets();
        let immunity = SubtensorModule::get_network_immunity_period();
        let mut rng = Rng(0x00C0_FFEE_1234_5678);
        uncap(subnets[0]);
        for round in 0..120u64 {
            for netuid in subnets {
                // A few price levels, so ties happen; some subnets are still immune.
                let moving = [0.0, 0.01, 0.01, 0.2, 3.0][rng.range(0, 4) as usize];
                SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(moving));
                NetworkRegisteredAt::<Test>::insert(netuid, rng.range(0, immunity + 1_200));
            }
            let expected = mainnet_prune_candidate();
            assert_eq!(SubtensorModule::get_network_to_prune(), expected);

            // Lending works on the subnets: opens that move the pools, closes, and blocks
            // of the lending hook with their charges and defaults.
            let netuid = subnets[rng.range(0, 2) as usize];
            let who = trader(round % 6);
            if position(who, netuid).is_none() {
                begin_block_on(netuid);
                if let Ok(quote) = Lending::quote_open_short(netuid, 200 * RAO) {
                    assert_ok!(Lending::open_short(
                        RuntimeOrigin::signed(who),
                        netuid,
                        200 * RAO,
                        quote.min_collateral,
                        0
                    ));
                }
            } else if rng.chance(40) {
                let _ = Lending::close_short(RuntimeOrigin::signed(who), netuid, u64::MAX);
            } else {
                leave_collateral(who, netuid, rng.range(0, 100_000));
            }
            assert_eq!(SubtensorModule::get_network_to_prune(), expected);
            step_lending(rng.range(1, 700));
            // The clock moved, so a subnet may have left its immunity: read the rule again.
            assert_eq!(
                SubtensorModule::get_network_to_prune(),
                mainnet_prune_candidate()
            );
            assert_invariants();
        }
        // Lending did hold state while the ranking was read.
        assert!(TotalPositions::<Test>::get() > 0 || DebtIndexes::<Test>::iter().count() == 0);
    });
}
