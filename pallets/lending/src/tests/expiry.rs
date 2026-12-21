//! The maximum duration and the chain's close (spec section 9; invariants 6 and 10): an
//! end is a full close, all of `q` or nothing, when the holdings can pay. Most of these
//! tests run on the block hashes that end a short at the first block of its end window,
//! `opened_at + duration` (`setup`); the ends on a chain with ordinary hashes are in
//! `schedule`. A short the chain cannot close in full is force-settled in that same
//! block as a default: interest is charged, proceeds and remaining collateral buy back
//! what they can, the rest is written off (or returned for a lift-funded short), and the
//! position is removed. There is no overdue state and no later retry.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::SubnetAlphaIn;
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    Event, ResidualAlpha, ShortParamsStore, TotalPositions, params::ShortParams, positions::Fee,
};

fn set_duration(blocks: u32) {
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        ShortParams {
            max_short_duration_blocks: blocks,
            ..ShortParamsStore::<Test>::get()
        }
    ));
}

/// The `ShortExpired` events since the last reset, as
/// `(who, alpha_bought, tao_spent, refund)`.
fn expiries() -> Vec<(U256, u64, u64, u64)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ShortExpired {
                who,
                alpha_bought,
                tao_spent,
                refund,
                ..
            } => Some((who, alpha_bought, tao_spent, refund)),
            _ => None,
        })
        .collect()
}

/// The `ShortDefaulted` events since the last reset, as
/// `(who, alpha_bought, tao_spent, tao_to_pool, residual_alpha, residual_burned)`.
fn defaults() -> Vec<(U256, u64, u64, u64, u64, u64)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ShortDefaulted {
                who,
                alpha_bought,
                tao_spent,
                tao_to_pool,
                residual_alpha,
                residual_burned,
                ..
            } => Some((
                who,
                alpha_bought,
                tao_spent,
                tao_to_pool,
                residual_alpha,
                residual_burned,
            )),
            _ => None,
        })
        .collect()
}

/// The `InterestCharged` events since the last reset, as `(tao, rate_bps)`.
fn charges() -> Vec<(u64, u32)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::InterestCharged { tao, rate_bps, .. } => Some((tao, rate_bps)),
            _ => None,
        })
        .collect()
}

/// The price of the pool of `netuid` times `factor`, by its alpha reserve. Returns the
/// reserve as it was, to put back.
fn pump(netuid: NetUid, factor: u64) -> u64 {
    let alpha = pool_alpha(netuid);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / factor));
    alpha
}

/// Opens Alice's standard short with a duration of 7,200 blocks and pumps the price so
/// its proceeds and collateral cannot buy `q` back. Leaves the short open just before
/// its end block. Returns the position before the end.
fn underwater_before_end(netuid: NetUid) -> crate::types::Position<u64> {
    open_standard(alice(), netuid);
    set_duration(7_200);
    let _ = pump(netuid, 6);
    run_lending_to(7_200);
    let before = position(alice(), netuid).expect("the short is open before its end");
    let interest = flat_interest(&before, netuid, 2_000, 1_800).owed;
    let funds = before.proceeds + before.collateral - interest;
    assert!(Lending::buy_cost(netuid, Q, Fee::None).unwrap() > funds);
    assert_eq!(
        chain_close_next_block(alice(), netuid),
        Err(crate::Error::<Test>::CloseInsolvent.into())
    );
    before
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

#[test]
fn a_short_expires_at_its_maximum_duration_and_closes_in_full() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        let issued = alpha_issuance(netuid);
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let custody_account = custody(alice(), netuid);
        assert_eq!(Lending::ends_from(Side::Short, opened.opened_at), 50_401);
        // Seven days of charges on the way; no expiry before the block.
        System::reset_events();
        run_lending_to(50_400);
        assert!(expiries().is_empty());
        let before = position(alice(), netuid).unwrap();
        let tao_issued = tao_issuance();
        let alpha_issued = alpha_issuance(netuid);
        let author = balance(&U256::from(BLOCK_AUTHOR));
        let interest = flat_interest(&before, netuid, 2_000, 1_800).owed;
        // The chain's close: its buy-back pays no swap fee, so it costs less than the
        // holder's own close would.
        let close = chain_close_next_block(alice(), netuid).unwrap();
        let cost = close.cost;
        assert_eq!(close.interest, interest);
        assert!(cost < Lending::buy_cost(netuid, Q, Fee::Normal).unwrap());
        System::reset_events();

        run_lending_to(50_401);

        // The expiry is a full close: the interest since the last charge first, then the
        // buy-back of all of `q`, with no slippage bound, and the refund.
        let refund = before.proceeds + before.collateral - interest - cost;
        assert_eq!(close.refund, refund);
        // The anti-squeeze cap: the buy-back's TAO above the proceeds is burned out of the
        // pool. At a flat price that is the swap fee of the open's sale and the buy-back's
        // margin.
        let squeezed = cost - before.proceeds;
        assert!(squeezed > 0 && squeezed < cost / 100);
        assert_eq!(
            lending_events(),
            vec![
                Event::InterestCharged {
                    who: alice(),
                    netuid,
                    tao: interest,
                    rate_bps: 2_000,
                },
                Event::ShortSqueezeBurned {
                    who: alice(),
                    netuid,
                    tao: squeezed,
                },
                Event::ShortExpired {
                    who: alice(),
                    netuid,
                    alpha_bought: Q,
                    tao_spent: cost,
                    refund,
                },
            ]
        );
        assert!(defaults().is_empty());
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(balance(&custody_account), 0);
        assert_eq!(balance(&alice()), START_BALANCE - COLLATERAL + refund);
        // Invariant 6: all of `q` was bought and burned, and no other alpha: the 27
        // charges on the way burned none. Invariant 7: the interest and the squeezed TAO
        // left issuance, and no other TAO, and no fee went to the block author.
        assert_eq!(alpha_issued, issued + Q);
        assert_eq!(alpha_issuance(netuid), alpha_issued - Q);
        assert_eq!(tao_issuance(), tao_issued - interest - squeezed);
        assert_eq!(balance(&U256::from(BLOCK_AUTHOR)), author);
        assert_invariants();
    });
}

#[test]
fn raising_the_duration_extends_open_shorts() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(50_000);
        set_duration(100_000);
        assert_eq!(Lending::ends_from(Side::Short, 1), 100_001);
        System::reset_events();
        run_lending_to(100_000);
        assert!(expiries().is_empty());
        assert!(position(alice(), netuid).is_some());
        run_lending_to(100_001);
        assert_eq!(expiries().len(), 1);
        assert_invariants();
    });
}

#[test]
fn lowering_the_duration_ends_older_shorts_at_once() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(9_000);
        open_standard(bob(), netuid);
        run_lending_to(10_000);
        // One day: Alice's short, 9,999 blocks old, ends; Bob's, 1,000 old, does not.
        set_duration(7_200);
        System::reset_events();
        run_lending_to(10_001);
        assert_eq!(expiries().len(), 1);
        assert_eq!(expiries()[0].0, alice());
        assert!(position(bob(), netuid).is_some());
        // Bob's expires on its own day.
        System::reset_events();
        run_lending_to(9_000 + 7_199);
        assert!(expiries().is_empty());
        run_lending_to(9_000 + 7_200);
        assert_eq!(expiries()[0].0, bob());
        assert_invariants();
    });
}

#[test]
fn expiries_whose_window_ended_run_in_one_block_oldest_first() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let holders: Vec<U256> = (0..10).map(trader).collect();
        // One open in each set of opening blocks, in an order that is not the order of
        // the account ids.
        for (index, who) in holders.iter().rev().enumerate() {
            System::set_block_number(100 + index as u64 * END_SET_BLOCKS);
            open_small(*who, netuid);
        }
        run_lending_to(20_000);
        assert_eq!(TotalPositions::<Test>::get(), 10);
        // After a cut, the end window of all ten has ended. There is no per-block budget:
        // the next block closes all ten, oldest set of opening blocks first.
        set_duration(7_200);
        System::reset_events();
        run_lending_to(20_001);
        let order: Vec<U256> = expiries().into_iter().map(|expired| expired.0).collect();
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
        let oldest_first: Vec<U256> = holders.iter().rev().copied().collect();
        assert_eq!(order, oldest_first);
        System::reset_events();
        run_lending_to(20_010);
        assert!(expiries().is_empty());
    });
}

#[test]
fn a_cut_that_makes_many_shorts_due_ends_them_all_in_the_next_block() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        for index in 0..150 {
            open_small(trader(index), netuid);
        }
        // The hook has not run for a long time, and root cuts the duration: the end window
        // of every short has ended.
        System::set_block_number(15_000);
        set_duration(7_200);
        assert!(Lending::ends_by(Side::Short, 1) < 15_000);
        // Per-block retirement budget caps how many shorts end in a single block,
        // and subsequent blocks finish the remaining due shorts.
        System::reset_events();
        step_lending(1);
        let first_block = expiries().len();
        assert!(
            first_block > 0 && first_block < 150,
            "first block must make progress while capping retirements (got {first_block})"
        );
        for _ in 0..10 {
            if TotalPositions::<Test>::get() == 0 {
                break;
            }
            step_lending(1);
        }
        assert_eq!(expiries().len(), 150);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(books(netuid).0, 0);
        assert_invariants();
    });
}

// A short whose proceeds and collateral cannot buy all of `q` back is force-settled at
// its end block: interest first, then a default buy-back of what P+C can pay. A lift-funded
// short returns the bought alpha and `L` to the pool, writes nothing to ResidualAlpha, and
// is removed. The holder gets nothing, and no further interest runs.
#[test]
fn an_underwater_lift_funded_end_force_settles_in_that_block() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        let before = underwater_before_end(netuid);
        assert_eq!(before.kind, crate::types::ShortKind::Lift);
        assert!(before.lifted_tao > 0);
        let interest = flat_interest(&before, netuid, 2_000, 1_800).owed;
        let funds = before.proceeds + before.collateral - interest;
        let buys = fee_free_buy(netuid, funds);
        assert!(buys > 0 && buys < Q);
        let holder = balance(&alice());
        let issued = (alpha_issuance(netuid), tao_issuance());
        let pool = (pool_tao(netuid), pool_alpha(netuid));
        System::reset_events();

        run_lending_to(7_201);

        let events = lending_events();
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::InterestCharged { who, tao, .. } if *who == alice() && *tao == interest
            )),
            "{events:?}"
        );
        let defaulted = defaults();
        assert_eq!(defaulted.len(), 1, "{events:?}");
        assert_eq!(defaulted[0].0, alice());
        let alpha_bought = defaulted[0].1;
        assert!(
            alpha_bought > 0 && alpha_bought <= buys,
            "{defaulted:?} buys={buys}"
        );
        assert_eq!(defaulted[0].4, 0);
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::ShortLiftReturned {
                    who,
                    lifted_tao,
                    alpha_returned,
                    ..
                } if *who == alice()
                    && *lifted_tao == before.lifted_tao
                    && *alpha_returned == alpha_bought
            )),
            "{events:?}"
        );
        assert!(expiries().is_empty());
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(ResidualAlpha::<Test>::get(netuid), 0);
        // Lift-funded: nothing minted or burned as alpha issuance; bought alpha went back
        // to the pool with `L`. Leftover collateral above P+L is burned as a squeeze.
        let excess = before.collateral.saturating_sub(interest);
        assert_eq!(alpha_issuance(netuid), issued.0);
        assert_eq!(tao_issuance(), issued.1 - interest - excess);
        assert_eq!(balance(&alice()), holder);
        // A lift buy-back takes alpha out of the pool and deposits it again: SubnetAlphaIn
        // is unchanged. The pool keeps P+L (what the open removed); excess C is burned.
        assert_eq!(pool_alpha(netuid), pool.1);
        assert_eq!(
            pool_tao(netuid),
            pool.0 + before.proceeds + before.lifted_tao
        );
        assert_eq!(
            lending_events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::ShortSqueezeBurned { tao, .. } => Some(tao),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            if excess > 0 { vec![excess] } else { vec![] }
        );
        // No further interest: the position is gone.
        System::reset_events();
        run_lending_to(9_001);
        assert!(charges().is_empty());
        assert!(defaults().is_empty());
        assert_ok!(Lending::do_try_state());
        assert_invariants();
    });
}

// The same end on a minted short: bought alpha is burned, the unbought residual is burned
// from the alpha reserve, ResidualAlpha stays 0, and the position is removed.
#[test]
fn an_underwater_minted_end_force_settles_in_that_block() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        let before = underwater_before_end(netuid);
        assert_eq!(before.kind, crate::types::ShortKind::Mint);
        assert_eq!(before.lifted_tao, 0);
        let interest = flat_interest(&before, netuid, 2_000, 1_800).owed;
        let funds = before.proceeds + before.collateral - interest;
        let buys = fee_free_buy(netuid, funds);
        assert!(buys > 0 && buys < Q);
        let holder = balance(&alice());
        let issued = (alpha_issuance(netuid), tao_issuance());
        let pool_before = pool_tao(netuid);
        System::reset_events();

        run_lending_to(7_201);

        let events = lending_events();
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::InterestCharged { who, tao, .. } if *who == alice() && *tao == interest
            )),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::ShortLiftReturned { .. }))
        );
        let defaulted = defaults();
        assert_eq!(defaulted.len(), 1, "{events:?}");
        let (who, alpha_bought, _spent, _to_pool, residual, burned) = defaulted[0];
        assert_eq!(who, alice());
        assert_eq!(alpha_bought, buys);
        assert_eq!(burned, Q - buys);
        assert_eq!(residual, 0);
        assert!(expiries().is_empty());
        assert!(position(alice(), netuid).is_none());
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(books(netuid), (0, 0, 0));
        assert_eq!(ResidualAlpha::<Test>::get(netuid), 0);
        let excess = before.collateral.saturating_sub(interest);
        assert_eq!(alpha_issuance(netuid), issued.0 - alpha_bought - burned);
        assert_eq!(tao_issuance(), issued.1 - interest - excess);
        assert_eq!(balance(&alice()), holder);
        assert_eq!(pool_tao(netuid), pool_before + before.proceeds);
        assert_eq!(
            lending_events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::ShortSqueezeBurned { tao, .. } => Some(tao),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            if excess > 0 { vec![excess] } else { vec![] }
        );
        System::reset_events();
        run_lending_to(9_001);
        assert!(charges().is_empty());
        assert_ok!(Lending::do_try_state());
        assert_invariants();
    });
}

// A pool that cannot sell `q` at any price: the end force-settles in that block. Nothing
// is bought; for a minted short the whole of `q` is residual. Locked TAO above what the
// open removed is burned as a squeeze so the pool keeps only `P`.
#[test]
fn an_expiry_on_a_pool_that_cannot_trade_force_settles_in_that_block() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        let pool_before_open = pool_tao(netuid);
        open_standard(alice(), netuid);
        set_duration(7_200);
        run_lending_to(7_200);
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(1_000));
        assert!(Lending::buy_cost(netuid, Q, Fee::None).is_none());
        let before = position(alice(), netuid).unwrap();
        let holder = balance(&alice());
        let pool = pool_tao(netuid);
        let issued = tao_issuance();
        System::reset_events();
        run_lending_to(7_201);
        let events = lending_events();
        let Event::InterestCharged { tao: interest, .. } = events[0] else {
            panic!("{events:?}");
        };
        assert!(
            interest > 0 && interest <= before.collateral,
            "{interest} / {before:?}"
        );
        let excess = before.collateral.saturating_sub(interest);
        // Remaining custody after interest goes into the pool, then excess above P burns.
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::ShortDefaulted {
                    who,
                    alpha_bought: 0,
                    tao_spent: 0,
                    tao_to_pool,
                    residual_alpha: Q,
                    residual_burned: 0,
                    ..
                } if *who == alice()
                    && *tao_to_pool == before.proceeds + before.collateral - interest
            )),
            "{events:?}"
        );
        assert_eq!(
            events
                .iter()
                .filter_map(|e| match e {
                    Event::ShortSqueezeBurned { tao, .. } => Some(*tao),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            if excess > 0 { vec![excess] } else { vec![] }
        );
        assert!(expiries().is_empty());
        assert_eq!(balance(&alice()), holder);
        assert_eq!(pool_tao(netuid), pool + before.proceeds);
        assert!(pool_tao(netuid) <= pool_before_open);
        assert_eq!(tao_issuance(), issued - interest - excess);
        assert!(position(alice(), netuid).is_none());
        assert_eq!(books(netuid), (0, Q, 0));
        assert_ok!(Lending::do_try_state());
        assert_invariants();
    });
}

// Dissolution of a normal open short still settles it; an underwater end would have
// force-settled first, so this covers the live dissolution path without overdue state.
#[test]
fn a_dissolution_settles_an_open_short() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(100);
        let events = dissolve_to_completion(netuid);
        assert!(events.iter().any(|event| matches!(
            event,
            Event::ShortSettledOnDissolution { who, .. } if *who == alice()
        )));
        assert!(position(alice(), netuid).is_none());
        assert!(!has_lending_records(netuid));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn an_expiry_has_no_slippage_bound() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        set_duration(7_200);
        run_lending_to(7_200);
        // The price triples in the block before the expiry. The holdings still pay for it,
        // so the close goes through at that price.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(pool_alpha(netuid) / 3));
        let cost = chain_close_next_block(alice(), netuid).unwrap().cost;
        let opened = position(alice(), netuid).unwrap();
        assert!(cost > 2 * opened.proceeds);
        System::reset_events();
        run_lending_to(7_201);
        let expired = expiries();
        assert_eq!(expired.len(), 1);
        assert_eq!((expired[0].1, expired[0].2), (Q, cost));
        assert!(defaults().is_empty());
        assert_invariants();
    });
}

#[test]
fn a_short_of_a_dissolving_subnet_is_skipped() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let other = another_subnet(1);
        System::set_block_number(5);
        open_standard(bob(), other);
        set_duration(7_200);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        System::reset_events();
        run_lending_to(7_201);
        // Alice's short is the oldest and is due, but its subnet is being dissolved: its
        // index entry is dropped and the position is left to the settlement.
        assert!(expiries().is_empty());
        assert!(position(alice(), netuid).is_some());
        assert_eq!(scheduled_ends(), 1);
        // It does not hold up the shorts behind it.
        run_lending_to(7_205);
        assert_eq!(expiries().len(), 1);
        assert_eq!(expiries()[0].0, bob());
        assert!(position(alice(), netuid).is_some());
        assert_invariants();
    });
}

#[test]
fn a_closed_short_never_expires() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        assert_eq!(scheduled_ends(), 1);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert_eq!(scheduled_ends(), 0);
        // A short opened later on the same subnet has its own entry and its own clock.
        System::set_block_number(40_000);
        open_standard(alice(), netuid);
        System::reset_events();
        run_lending_to(50_401);
        assert!(expiries().is_empty());
        run_lending_to(40_000 + 50_400);
        assert_eq!(expiries().len(), 1);
        assert_invariants();
    });
}

#[test]
fn the_schedule_iterates_sets_in_number_order_past_byte_boundaries() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        uncap(netuid);
        // Opening blocks whose sets have numbers whose little-endian bytes would sort the
        // other way round: the sets 255, 256, 511, 65,535, 65,536 and 70,000.
        let sets = [255u64, 256, 511, 65_535, 65_536, 70_000];
        for (index, set) in sets.iter().enumerate() {
            System::set_block_number(set * END_SET_BLOCKS + 7);
            open_small(trader(index as u64), netuid);
        }
        let stored: Vec<u64> = crate::Schedule::<Test>::iter_key_prefix((Lane::ShortEnd,))
            .map(|(set, _, _)| u64::from_be_bytes(set))
            .collect();
        assert_eq!(stored, sets.to_vec());
        set_duration(7_200);
        // Every window has ended: one block ends all six, the oldest set first.
        System::set_block_number(70_000 * END_SET_BLOCKS + 20_000);
        System::reset_events();
        step_lending(1);
        let order: Vec<U256> = expiries().into_iter().map(|expired| expired.0).collect();
        let expected: Vec<U256> = (0..6).map(trader).collect();
        assert_eq!(order, expected);
        assert_invariants();
    });
}

/// A property test of the ends: random opens over time and random changes of the duration,
/// on a chain with ordinary block hashes. Every end is of a short whose end window has
/// started, the oldest sets first; there is no per-block budget, so every short whose window
/// has ended is taken in that block and none is left behind (invariant 10).
#[test]
fn property_ends_are_in_their_window_ordered_and_bounded() {
    for seed in 1..=10u64 {
        new_test_ext().execute_with(|| {
            minted_shorts();
            OrdinaryHashes::set(true);
            let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
            let netuid = lending_subnet();
            uncap(netuid);
            let mut next_trader = 0u64;
            let mut burned_alpha = 0u64;
            let issued = alpha_issuance(netuid);
            let mut minted = 0u64;
            let mut ended_in_all = 0usize;
            for _ in 0..120 {
                if rng.chance(60) && TotalPositions::<Test>::get() < 60 {
                    for _ in 0..rng.range(1, 4) {
                        open_small(trader(next_trader), netuid);
                        next_trader += 1;
                        minted += 120 * RAO;
                    }
                }
                if rng.chance(15) {
                    set_duration(rng.range(7_200, 60_000) as u32);
                }
                let now = System::block_number() + rng.range(1, 3_000);
                // The shorts whose end window has started at `now`, with their set, and
                // those of them whose window has ended.
                let open: Vec<(u64, U256, bool)> = crate::Positions::<Test>::iter_prefix(netuid)
                    .filter(|(_, pos)| Lending::ends_from(Side::Short, pos.opened_at) <= now)
                    .map(|(who, pos)| {
                        (
                            Lending::end_set(pos.opened_at),
                            who,
                            Lending::ends_by(Side::Short, pos.opened_at) < now,
                        )
                    })
                    .collect();
                let past = open.iter().filter(|(_, _, ended)| *ended).count();
                System::reset_events();
                jump_lending_to(now);
                let mut expired = expiries();
                if expired.len() < past {
                    // Per-block retirement cap may defer excess past-window shorts to
                    // subsequent blocks; step until all past-window shorts are retired.
                    assert!(
                        !expired.is_empty(),
                        "seed {seed}: must make progress on due expiries"
                    );
                    while expired.len() < past {
                        step_lending(1);
                        expired = expiries();
                    }
                }
                assert!(expired.len() >= past, "seed {seed}");
                ended_in_all += expired.len();
                // The oldest set first; shorts of one set in the order of their tickets.
                let mut last_set = 0;
                for (who, bought, _, _) in &expired {
                    let (set, _, _) = open
                        .iter()
                        .find(|(_, holder, _)| holder == who)
                        .expect("the end window of the short had started");
                    assert!(last_set <= *set, "seed {seed}");
                    last_set = *set;
                    // Every end is a full close.
                    assert_eq!(*bought, 120 * RAO);
                    burned_alpha += bought;
                }
                // No interest mints or burns alpha.
                // Invariant 10: no short is left whose window ended.
                assert!(
                    crate::Positions::<Test>::iter_prefix(netuid)
                        .all(|(_, pos)| Lending::ends_by(Side::Short, pos.opened_at) >= now),
                    "seed {seed}"
                );
                // Invariant 6.
                assert_eq!(
                    alpha_issuance(netuid),
                    issued + minted - burned_alpha,
                    "seed {seed}"
                );
                assert_invariants();
            }
            assert!(ended_in_all > 0, "seed {seed}: no short ever ended");
        });
    }
}
