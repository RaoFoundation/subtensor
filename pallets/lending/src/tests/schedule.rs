//! When the chain acts on a position by itself (`schedule`; decision of 2026-12-05): once
//! in a window, at a random block, decided at that block. The coin of the rule, the
//! charges on a chain with ordinary block hashes, the block that takes every position the
//! draw picks (decision of 2026-12-05: no per-block budget) and the work of a block. The
//! chain never ends a position by time: a charge is all it schedules.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use codec::Encode;
use frame_support::assert_ok;
use sp_core::{H256, U256};
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::{
    Event,
    schedule::{arc, draw, fires, on_arc, ticket, window_end},
};

/// A place on the circle from a hash of `seed`: what a ticket or a draw looks like.
fn place(seed: impl Encode) -> u64 {
    draw(&sp_io::hashing::blake2_256(&seed.encode()))
}

/// The block of a window of `length` blocks at which a position with `ticket` fires, when
/// block `n` of the window, counted from zero, points at `draw_of(n)`: the first block
/// whose coin is true. `None` if no coin of the window is true.
fn fire_index(ticket: u64, length: u64, draw_of: impl Fn(u64) -> u64) -> Option<u64> {
    (0..length).find(|n| fires(ticket, draw_of(*n), length - n))
}

// The rule: at each block the coin is true with probability one in the blocks left, so it
// is true exactly once in the window if the position stops at its first true coin, and
// it is always true at the last block.
#[test]
fn the_coin_fires_once_in_every_window_and_never_after_its_last_block() {
    for length in [1u64, 2, 3, 7, 600, 1_800, 7_200] {
        for seed in 0..400u64 {
            let ticket = place(("ticket", length, seed));
            let fired = fire_index(ticket, length, |n| place(("draw", length, seed, n)));
            // It fires, and by the last block.
            let at = fired.expect("the coin of the last block is always true");
            assert!(at < length, "length {length} seed {seed}");
        }
    }
    // The last block of a window, and any block after it, fires whatever the hash.
    for seed in 0..1_000u64 {
        let (ticket, pointed) = (place(("t", seed)), place(("d", seed)));
        assert!(fires(ticket, pointed, 1));
        assert!(fires(ticket, pointed, 0));
    }
}

// Every block of the window is equally likely: over many positions and hashes, each block
// of a window of twenty takes about one twentieth of the fires.
#[test]
fn every_block_of_a_window_is_equally_likely() {
    const LENGTH: u64 = 20;
    const POSITIONS: u64 = 40_000;
    let mut fired_at = [0u64; LENGTH as usize];
    for seed in 0..POSITIONS {
        let ticket = place(("ticket", seed));
        let at = fire_index(ticket, LENGTH, |n| place(("draw", seed, n))).unwrap();
        fired_at[at as usize] += 1;
    }
    // 2,000 a block, give or take chance: the standard deviation is about 44.
    let expected = POSITIONS / LENGTH;
    for (block, count) in fired_at.iter().enumerate() {
        assert!(
            count.abs_diff(expected) < 220,
            "block {block}: {count} of {POSITIONS}"
        );
    }
    // The same on a window of the length of a charge window, by its quarters.
    let mut quarters = [0u64; 4];
    for seed in 0..12_000u64 {
        let ticket = place(("long", seed));
        let at = fire_index(ticket, 1_800, |n| place(("long draw", seed, n))).unwrap();
        quarters[(at / 450) as usize] += 1;
    }
    for (quarter, count) in quarters.iter().enumerate() {
        assert!(count.abs_diff(3_000) < 250, "quarter {quarter}: {count}");
    }
}

// The coin of a block is true for one part in the blocks left of all the places a block
// can point at.
#[test]
fn the_coin_is_true_for_one_part_in_the_blocks_left() {
    for blocks_left in [2u64, 3, 10, 1_800, 7_200] {
        let ticket = place(("fixed", blocks_left));
        let trials = 200_000u64;
        let hits = (0..trials)
            .filter(|n| fires(ticket, place(("draw", blocks_left, n)), blocks_left))
            .count() as u64;
        let expected = trials / blocks_left;
        // Within five standard deviations, and a floor for the small counts.
        let slack = 5 * (expected as f64).sqrt() as u64 + 5;
        assert!(
            hits.abs_diff(expected) <= slack,
            "{blocks_left} blocks left: {hits} of {trials}"
        );
    }
}

#[test]
fn an_arc_is_one_part_of_the_circle_and_goes_around_its_end() {
    // The whole circle at the last block of a window.
    assert_eq!(arc(1), None);
    assert_eq!(arc(0), None);
    assert_eq!(arc(2), Some(u64::MAX / 2));
    assert_eq!(arc(1_800), Some(u64::MAX / 1_800));
    // An arc holds its first place and not the place after its last.
    assert!(on_arc(100, 100, Some(10)));
    assert!(on_arc(109, 100, Some(10)));
    assert!(!on_arc(110, 100, Some(10)));
    assert!(!on_arc(99, 100, Some(10)));
    // Around the end of the circle.
    assert!(on_arc(u64::MAX, u64::MAX - 4, Some(10)));
    assert!(on_arc(0, u64::MAX - 4, Some(10)));
    assert!(on_arc(4, u64::MAX - 4, Some(10)));
    assert!(!on_arc(5, u64::MAX - 4, Some(10)));
    assert!(on_arc(12_345, 999, None));
}

#[test]
fn the_charge_windows_are_the_blocks_cut_into_runs_of_the_interval() {
    assert_eq!(window_end(0, 1_800), 1_799);
    assert_eq!(window_end(1, 1_800), 1_799);
    assert_eq!(window_end(1_799, 1_800), 1_799);
    assert_eq!(window_end(1_800, 1_800), 3_599);
    assert_eq!(window_end(3_599, 1_800), 3_599);
    // A window of one block, and an interval of zero read as one.
    assert_eq!(window_end(77, 1), 77);
    assert_eq!(window_end(77, 0), 77);
    // The largest block number does not overflow.
    assert!(window_end(u64::MAX, 1_800) >= u64::MAX - 1_800);
    new_test_ext().execute_with(|| {
        // A position opened or charged in a window has its next charge in the next one.
        assert_eq!(Lending::next_charge_by(1, 1_800), 3_599);
        assert_eq!(Lending::next_charge_by(1_799, 1_800), 3_599);
        assert_eq!(Lending::next_charge_by(1_800, 1_800), 5_399);
    });
}

// The ticket of a position is its own: another window, side, subnet or holder is another
// place.
#[test]
fn a_ticket_is_of_one_position_in_one_window() {
    let who = alice().encode();
    let base = ticket(Lane::Charge, 3_599, Side::Short, NetUid::from(1), &who);
    assert_eq!(
        base,
        ticket(Lane::Charge, 3_599, Side::Short, NetUid::from(1), &who)
    );
    let others = [
        ticket(Lane::Charge, 5_399, Side::Short, NetUid::from(1), &who),
        ticket(Lane::Charge, 3_599, Side::Long, NetUid::from(1), &who),
        ticket(Lane::Charge, 3_599, Side::Short, NetUid::from(2), &who),
        ticket(
            Lane::Charge,
            3_599,
            Side::Short,
            NetUid::from(1),
            &bob().encode(),
        ),
    ];
    for other in others {
        assert_ne!(base, other);
    }
    // The draw of a block is the start of the hash of its parent.
    let hash = H256::repeat_byte(0xAB);
    assert_eq!(draw(hash.as_ref()), 0xABAB_ABAB_ABAB_ABAB);
}

/// Opens a short of 120 alpha (about 12 TAO) for `who`.
fn open_small(who: U256, netuid: NetUid) {
    ensure_block_began(netuid);
    assert_ok!(Lending::open_short(
        RuntimeOrigin::signed(who),
        netuid,
        120 * RAO,
        48 * RAO,
        0
    ));
}

/// The charges of shorts since the last reset of the events, by holder.
fn short_charges() -> Vec<U256> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::InterestCharged { who, .. } => Some(who),
            _ => None,
        })
        .collect()
}

// On a chain with ordinary block hashes every position is charged exactly once in every
// charge window after the one of its open, shorts and longs alike, and the charges of a
// window are spread over its blocks.
#[test]
fn on_an_ordinary_chain_every_position_is_charged_once_in_every_window() {
    new_test_ext().execute_with(|| {
        OrdinaryHashes::set(true);
        let netuid = long_subnet();
        uncap(netuid);
        uncap_longs();
        // Twelve shorts and four longs, opened in the first window.
        let shorts: Vec<U256> = (0..12).map(trader).collect();
        for (index, who) in shorts.iter().enumerate() {
            run_lending_to(1 + index as u64 * 40);
            open_small(*who, netuid);
        }
        let longs = [alice(), bob(), carol(), dave()];
        for who in longs {
            open_standard_long(who, netuid);
        }
        System::reset_events();
        run_lending_to(1_799);
        assert!(lending_events().is_empty());
        let mut offsets = Vec::new();
        for window in 1..=6u64 {
            let mut charged_shorts = Vec::new();
            let mut charged_longs = Vec::new();
            for block in window * 1_800..(window + 1) * 1_800 {
                run_lending_to(block);
                for who in short_charges() {
                    charged_shorts.push(who);
                    offsets.push(block % 1_800);
                }
                for (who, _, _, _) in long_charges() {
                    charged_longs.push(who);
                    offsets.push(block % 1_800);
                }
                System::reset_events();
            }
            // Each position once, in this window.
            charged_shorts.sort();
            charged_longs.sort();
            assert_eq!(charged_shorts, shorts, "window {window}");
            assert_eq!(charged_longs, longs.to_vec(), "window {window}");
            assert_invariants();
        }
        // 96 charges over six windows of 1,800 blocks: they are spread over the windows,
        // early blocks and late blocks alike, and no two windows repeat a pattern.
        assert_eq!(offsets.len(), 96);
        let mut distinct = offsets.clone();
        distinct.sort();
        distinct.dedup();
        assert!(distinct.len() > 80, "{} distinct blocks", distinct.len());
        for quarter in 0..4u64 {
            let count = offsets
                .iter()
                .filter(|offset| **offset / 450 == quarter)
                .count();
            assert!((10..=40).contains(&count), "quarter {quarter}: {count}");
        }
    });
}

// The block of a charge follows the hashes of the chain and nothing stored: the same
// position on chains that differ only in their block hashes is charged at different
// blocks of the same window.
#[test]
fn the_block_of_a_charge_follows_the_hashes_of_the_chain() {
    let mut blocks = Vec::new();
    for salt in 0..40u64 {
        new_test_ext().execute_with(|| {
            OrdinaryHashes::set(true);
            HashSalt::set(salt);
            let netuid = lending_subnet();
            open_standard(alice(), netuid);
            // The stored position says the window and nothing more.
            assert_eq!(position(alice(), netuid).unwrap().charge_by, 3_599);
            let at = short_charge_block(alice(), netuid);
            assert!((1_800..=3_599).contains(&at), "salt {salt}: {at}");
            blocks.push(at);
        });
    }
    let mut distinct = blocks.clone();
    distinct.sort();
    distinct.dedup();
    assert!(distinct.len() >= 38, "{blocks:?}");
    // Early and late in the window.
    assert!(blocks.iter().any(|at| *at < 2_400));
    assert!(blocks.iter().any(|at| *at > 3_000));
}

// Every position on the arc of a block fires in that block, however many there are: there
// is no per-block budget. A position off the arc does not fire and stays in its window
// under the coin, so no one learns its block one block ahead. At the last block of the
// window every position that is left fires.
#[test]
fn every_position_on_the_arc_fires_and_the_others_stay_under_the_coin() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        let holders: Vec<U256> = (0..30).map(trader).collect();
        for who in &holders {
            open_small(*who, netuid);
        }
        // Three blocks before the end of the window: the arc of a block is a third of the
        // circle. The hash of the parent block points at place zero.
        let now = 3_597u64;
        let places = arc(3).unwrap();
        let mut on_the_arc: Vec<(u64, U256)> = holders
            .iter()
            .map(|who| {
                (
                    ticket(Lane::Charge, 3_599, Side::Short, netuid, &who.encode()),
                    *who,
                )
            })
            .filter(|(place, _)| on_arc(*place, 0, Some(places)))
            .collect();
        on_the_arc.sort();
        // About ten of the thirty.
        assert!(on_the_arc.len() > 5, "{}", on_the_arc.len());
        System::set_block_number(now);
        System::set_parent_hash(H256::zero());
        Lending::step_debt_indexes(now);
        System::reset_events();
        let collected = Lending::collect_due(now);
        // Every one on the arc, in its order. The others are not charged.
        let expected: Vec<U256> = on_the_arc.iter().map(|(_, who)| *who).collect();
        assert_eq!(collected.taken() as usize, expected.len());
        assert_eq!(short_charges(), expected);
        let left = 30 - expected.len();
        assert_eq!(scheduled_in(Lane::Charge, 3_599), left);
        assert_ok!(Lending::do_try_state());
        // The next block points at the far side of the circle, just after the arc of
        // before: it charges the ones on its own arc.
        let mut far = H256::zero();
        far.as_mut()[..8].copy_from_slice(&places.to_be_bytes());
        System::set_block_number(now + 1);
        System::set_parent_hash(far);
        Lending::step_debt_indexes(now + 1);
        let collected = Lending::collect_due(now + 1);
        let left = left - collected.taken() as usize;
        assert_eq!(scheduled_in(Lane::Charge, 3_599), left);
        // The last block of the window: every position that is left fires there.
        System::set_block_number(3_599);
        System::set_parent_hash(far);
        Lending::step_debt_indexes(3_599);
        let collected = Lending::collect_due(3_599);
        assert_eq!(collected.taken() as usize, left);
        assert_eq!(scheduled_in(Lane::Charge, 3_599), 0);
        assert_eq!(scheduled_charges(), 30);
        assert_invariants();
    });
}

// Decision of 2026-12-05 (no per-block budget). Mallory picks accounts whose charge
// tickets sit just before Sam's on the circle and opens many small shorts with them in
// Sam's window. With a per-block budget those positions filled every block that reached
// Sam and pushed Sam's charge to a later block. A block takes every position on its arc:
// Sam is charged at the very block he is charged at without them.
#[test]
fn a_cluster_of_positions_next_to_sam_does_not_delay_sam() {
    for salt in 0..3u64 {
        new_test_ext().execute_with(|| {
            OrdinaryHashes::set(true);
            HashSalt::set(salt);
            let netuid = lending_subnet();
            let others: Vec<NetUid> = (0..4).map(another_subnet).collect();
            for other in &others {
                uncap(*other);
            }
            let sam = alice();
            open_standard(sam, netuid);
            let window = position(sam, netuid).unwrap().charge_by;
            // Sam's block without the cluster.
            let alone = short_charge_block(sam, netuid);
            // Forty positions, more than the old budget of sixteen a block, with tickets in
            // the part of the circle just before Sam's.
            let sams = ticket(Lane::Charge, window, Side::Short, netuid, &sam.encode());
            let near = u64::MAX / 1_800;
            let mut cluster = Vec::new();
            let mut index = 1_000u64;
            while cluster.len() < 40 {
                let who = U256::from(5_000 + index);
                index += 1;
                for other in &others {
                    let gap = sams.wrapping_sub(ticket(
                        Lane::Charge,
                        window,
                        Side::Short,
                        *other,
                        &who.encode(),
                    ));
                    if (1..=near).contains(&gap) {
                        open_small(trader(index - 1), *other);
                        cluster.push(who);
                        break;
                    }
                }
            }
            System::reset_events();
            let mut sam_charged = None;
            let mut charged = 0;
            for block in 2..=window {
                run_lending_to(block);
                for who in short_charges() {
                    charged += 1;
                    if who == sam {
                        sam_charged = Some(block);
                    }
                }
                System::reset_events();
            }
            assert_eq!(sam_charged, Some(alone), "salt {salt}");
            assert_eq!(charged, 41, "salt {salt}");
            assert_eq!(scheduled_in(Lane::Charge, window), 0);
            assert_invariants();
        });
    }
}

// The work of a block does not grow with the open positions: a walk reads the positions
// that fire, and a few keys to find them.
#[test]
fn a_block_reads_the_positions_that_fire_and_not_the_others() {
    new_test_ext().execute_with(|| {
        OrdinaryHashes::set(true);
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..150 {
            open_small(trader(index), netuid);
        }
        assert_eq!(scheduled_charges(), 150);
        // No window is in play in the first charge window: the walk finds the first window
        // and stops.
        begin_block(900);
        Lending::step_debt_indexes(900);
        let collected = Lending::collect_due(900);
        assert_eq!((collected.taken(), collected.reads), (0, 1));
        // In the second window the charges are in play. Over a hundred blocks, the reads
        // of a block are a few keys and the positions it charged.
        let mut charged = 0;
        for block in 1_800..1_900u64 {
            begin_block(block);
            Lending::step_debt_indexes(block);
            let collected = Lending::collect_due(block);
            assert!(
                collected.reads <= 5 + collected.taken(),
                "block {block}: {} reads for {} charges",
                collected.reads,
                collected.taken()
            );
            charged += collected.taken();
        }
        // About one in eighteen of the 150 in a hundred of 1,800 blocks.
        assert!((1..=30).contains(&charged), "{charged}");
        // The last block of the window fires all that are left, and reads a few keys and
        // those positions.
        begin_block(3_599);
        Lending::step_debt_indexes(3_599);
        let collected = Lending::collect_due(3_599);
        assert_eq!(collected.taken(), 150 - charged);
        assert!(collected.reads <= 5 + collected.taken());
        assert_invariants();
    });
}
