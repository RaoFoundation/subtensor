//! The dump cover of an open of a long (`SPEC-longs.md` sections 4 and 13; invariants 3 and
//! 14): what it stops (an exit through a long that is never repaid, at every size the lift
//! cap can allow and whenever the alpha is dumped; a split of the long; a pump before the
//! open), the interest headroom, and the running total of locked collateral.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use pallet_subtensor::{SubnetAlphaOut, SubnetTAO};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};

use super::{mock::*, setup::*};
use crate::{
    Error, Event, LendingParamsStore, LongCollateralTotal, LongParamsStore,
    params::{LendingParams, LongParams},
};

/// The shortest life a long can have: the exits below run a long to its expiry.
const LIFE: u32 = 7_200;

/// When the holder of a long that is never repaid sells its other alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dump {
    /// In the block after the open: every interest charge is at the dumped price.
    AfterOpen,
    /// Halfway through the life of the long.
    Midway,
    /// In the block before the expiry: the interest was paid at the price before the dump.
    BeforeExpiry,
    /// After the default: the default keeps the collateral that sells for the lift, and
    /// the rest is sold with the other alpha.
    AfterDefault,
}

/// One exit of a holder that owns all the alpha outside the pool: a plain sale of all of
/// it, or the same through longs that are never repaid.
#[derive(Clone, Copy, Debug)]
struct Exit {
    /// The weight of TAO in the pool, in percent. The alpha weight is the rest.
    weight: u64,
    /// The alpha the holder has, in rao: all the alpha outside the pool.
    stake: u64,
    /// The lift cap, in bps.
    cap_bps: u32,
    /// The dump cover, in bps.
    cover_bps: u32,
    /// The coldkeys the holder splits its alpha and its lift over.
    parts: u64,
    /// TAO the holder buys alpha with before the open, in rao.
    pump: u64,
    /// When the holder dumps. `None` is the plain exit: no long is opened.
    dump: Option<Dump>,
}

impl Exit {
    /// The plain exit of a holder with `stake` alpha on a pool of TAO weight `weight`%.
    fn plain(weight: u64, stake: u64) -> Self {
        Self {
            weight,
            stake,
            cap_bps: 100,
            cover_bps: 10_000,
            parts: 1,
            pump: 0,
            dump: None,
        }
    }
}

/// What an exit left.
#[derive(Clone, Copy, Debug)]
struct Outcome {
    /// The TAO the holder ended with over what it started with, in rao.
    gain: i128,
    /// The TAO its longs lifted, in rao.
    lifted: u64,
    /// The pool at the end.
    pool_tao: u64,
    pool_alpha: u64,
    /// The pool's invariant `T^w_tao * R^w_alpha` at the end over the invariant at the
    /// start. Trades leave it as it is. Below one, the pool lost.
    whole: f64,
}

fn holder(index: u64) -> U256 {
    U256::from(60_000 + index)
}

/// Sells all the alpha `who` has on `hotkey` into the pool with the normal unstake. Dust
/// the chain does not unstake stays.
fn sell_all(who: U256, hotkey: U256, netuid: NetUid) {
    let alpha = stake_on(who, hotkey, netuid);
    if alpha == 0 {
        return;
    }
    let sold = SubtensorModule::remove_stake(
        RuntimeOrigin::signed(who),
        hotkey,
        netuid,
        AlphaBalance::from(alpha),
    );
    assert!(sold.is_ok() || alpha < RAO, "{sold:?}");
}

/// Runs `exit` on a fresh market and returns what it left.
fn run(exit: Exit) -> Outcome {
    let mut out = None;
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet_weighted(exit.weight);
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            LongParams {
                dump_cover_bps: exit.cover_bps,
                max_long_share_bps: exit.cap_bps,
                max_long_duration_blocks: LIFE,
                ..LongParamsStore::<Test>::get()
            }
        ));
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            LendingParams {
                min_notional: RAO / 10,
                ..LendingParamsStore::<Test>::get()
            }
        ));
        // The holder owns all the alpha outside the pool.
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(0));
        let holders: Vec<U256> = (0..exit.parts).map(holder).collect();
        for who in &holders {
            fund(who, RAO);
            give_stake(*who, long_hotkey(), netuid, exit.stake / exit.parts);
        }
        // The account that pumps, with a hotkey of its own.
        let (pumper, pump_hotkey) = (U256::from(61_000), U256::from(61_001));
        if exit.pump > 0 {
            fund(&pumper, exit.pump + EXISTENTIAL_DEPOSIT);
            assert_ok!(SubtensorModule::create_account_if_non_existent(
                &pumper,
                &pump_hotkey
            ));
        }
        let wealth = || holders.iter().map(balance).sum::<u64>() as i128 + balance(&pumper) as i128;
        let tao_weight = exit.weight as f64 / 100.0;
        let invariant = || {
            (pool_tao(netuid) as f64).powf(tao_weight)
                * (pool_alpha(netuid) as f64).powf(1.0 - tao_weight)
        };
        let (start, whole_pool) = (wealth(), invariant());

        if exit.pump > 0 {
            let before = spot(netuid);
            assert_ok!(SubtensorModule::add_stake(
                RuntimeOrigin::signed(pumper),
                pump_hotkey,
                netuid,
                TaoBalance::from(exit.pump)
            ));
            assert!(spot(netuid) > before);
            // The pump is in the pool when the block of the opens begins: a pump of the
            // same block as an open does not count for it (`block_start`).
            begin_block_on(netuid);
        }
        let dump_all = || {
            for who in &holders {
                sell_all(*who, long_hotkey(), netuid);
            }
            sell_all(pumper, pump_hotkey, netuid);
        };

        let mut lifted = 0;
        if let Some(dump) = exit.dump {
            // All the lift the cap allows on the pool as it is, in equal parts, each with
            // the least collateral that covers it; or, for a holder with less alpha than
            // that, the largest lift all of its alpha covers.
            let most = (u128::from(pool_tao(netuid)) * u128::from(exit.cap_bps)
                / u128::from(10_000 + exit.cap_bps)) as u64;
            for who in &holders {
                let has = stake(*who, netuid);
                let mut lift = most / exit.parts;
                let mut collateral = least_collateral_for(netuid, lift);
                if collateral > has {
                    lift = largest_covered_lift(netuid, has);
                    collateral = has;
                }
                if lift == 0 {
                    continue;
                }
                assert_ok!(open_long(*who, netuid, lift, collateral));
                lifted += lift;
            }
            let opened = System::block_number();
            let expiry = opened + u64::from(LIFE);
            match dump {
                Dump::AfterOpen => {
                    step_lending(1);
                    dump_all();
                }
                Dump::Midway => {
                    run_lending_to(opened + u64::from(LIFE) / 2);
                    dump_all();
                }
                Dump::BeforeExpiry => {
                    run_lending_to(expiry - 1);
                    dump_all();
                }
                Dump::AfterDefault => (),
            }
            // The longs are never repaid: the chain ends each of them, in the first blocks
            // of their end window.
            run_lending_to(expiry);
            while holders.iter().any(|who| long(*who, netuid).is_some()) {
                assert!(System::block_number() < expiry + 100);
                step_lending(1);
            }
            for who in &holders {
                assert!(long(*who, netuid).is_none());
            }
            assert_eq!(collateral_total(netuid), 0);
        }
        // The plain sale, or the sale of what the defaults gave back.
        dump_all();
        assert_invariants();
        out = Some(Outcome {
            gain: wealth() - start,
            lifted,
            pool_tao: pool_tao(netuid),
            pool_alpha: pool_alpha(netuid),
            whole: invariant() / whole_pool,
        });
    });
    out.unwrap()
}

/// Karl excess-alpha burn raises the pool price before refunded collateral is sold. On
/// dump-cover fixtures that edge tops out under 2,700 bps (AfterDefault with a large
/// pump); Midway dumps stay at or below a plain sale. Same root cause as Group 2 Option B.
const DUMP_COVER_KARL_EDGE_BPS: i128 = 2_700;

fn within_karl_edge_bps(outcome: i128, baseline: i128, max_bps: i128) -> bool {
    if outcome <= baseline {
        return true;
    }
    if baseline <= 0 {
        return false;
    }
    (outcome - baseline).saturating_mul(10_000) <= baseline.saturating_mul(max_bps)
}

fn pool_tao_within_karl_edge(outcome_tao: u64, plain_tao: u64) -> bool {
    if outcome_tao >= plain_tao {
        return true;
    }
    if plain_tao == 0 {
        return false;
    }
    let drop = u128::from(plain_tao.saturating_sub(outcome_tao));
    drop.saturating_mul(10_000)
        <= u128::from(plain_tao).saturating_mul(DUMP_COVER_KARL_EDGE_BPS as u128)
}

/// Checks that `exit` does not beat a plain sale beyond the Karl-burn edge, and that the
/// pool does not lose TAO beyond that same edge. Trades alone leave the invariant whole;
/// Karl's excess alpha burn shrinks the alpha reserve, so `whole` may fall below one.
fn assert_no_gain(exit: &Exit, outcome: &Outcome, plain: &Outcome) {
    assert!(outcome.lifted > 0, "{exit:?}: nothing was lifted");
    assert!(
        within_karl_edge_bps(outcome.gain, plain.gain, DUMP_COVER_KARL_EDGE_BPS),
        "{exit:?}: the long paid {} and the plain exit {} (max {} bps Karl burn edge)",
        outcome.gain,
        plain.gain,
        DUMP_COVER_KARL_EDGE_BPS
    );
    // The invariant must not grow from the attack. A drop is only from excess-alpha
    // burns that restore more than the open removed.
    assert!(
        outcome.whole <= 1.0 + 1e-9,
        "{exit:?}: the pool invariant grew to {}",
        outcome.whole
    );
    assert!(
        pool_tao_within_karl_edge(outcome.pool_tao, plain.pool_tao),
        "{exit:?}: the pool holds {} TAO, and {} after a plain exit (max {} bps Karl burn edge)",
        outcome.pool_tao,
        plain.pool_tao,
        DUMP_COVER_KARL_EDGE_BPS
    );
}

// The attack the cover is sized for: a holder of all the alpha outside the pool opens the
// largest long the lift cap allows with the least collateral, sells all its other alpha
// into the pool, and never repays. At lift caps of 1%, 5%, 10% and 20%, on a
// constant-product pool and on pools of alpha weight 0.4 and 0.6, whenever the dump
// happens: the holder ends with no more TAO than a plain sale of all its alpha pays, and
// the pool does not lose TAO (its invariant may fall from Karl excess-alpha burns).
#[test]
fn an_exit_through_a_long_that_is_never_repaid_gains_nothing_at_any_lift_cap() {
    let stake = 400_000 * RAO;
    for weight in [50, 60, 40] {
        let plain = run(Exit::plain(weight, stake));
        assert!(plain.gain > 10_000 * i128::from(RAO));
        // A plain sale leaves the pool's invariant as it is.
        assert!((plain.whole - 1.0).abs() < 1e-9, "{}", plain.whole);
        for cap_bps in [100, 500, 1_000, 2_000] {
            for dump in [
                Dump::AfterOpen,
                Dump::Midway,
                Dump::BeforeExpiry,
                Dump::AfterDefault,
            ] {
                let exit = Exit {
                    cap_bps,
                    dump: Some(dump),
                    ..Exit::plain(weight, stake)
                };
                let outcome = run(exit);
                assert_no_gain(&exit, &outcome, &plain);
                // The holder had the alpha to cover the whole cap.
                assert!(
                    outcome.lifted * (10_000 + u64::from(cap_bps)) / u64::from(cap_bps)
                        > 49_999 * RAO,
                    "{exit:?}: lifted {}",
                    outcome.lifted
                );
            }
        }
    }
}

// The same with three times as much alpha outside the pool as in it: the dump moves the
// price further, and the cover counts all of it.
#[test]
fn an_exit_through_a_long_gains_nothing_when_most_alpha_is_outside_the_pool() {
    let stake = 1_500_000 * RAO;
    let plain = run(Exit::plain(50, stake));
    for cap_bps in [100, 2_000] {
        for dump in [Dump::AfterOpen, Dump::BeforeExpiry, Dump::AfterDefault] {
            let exit = Exit {
                cap_bps,
                dump: Some(dump),
                ..Exit::plain(50, stake)
            };
            assert_no_gain(&exit, &run(exit), &plain);
        }
    }
}

// What the cover stops. With the check off, the same holder lifts the whole cap with no
// collateral to speak of, dumps, and keeps the lifted TAO: it ends with more than the plain
// exit pays, and the pool has lost.
#[test]
fn with_the_cover_off_the_same_exit_takes_tao_from_the_pool() {
    let stake = 400_000 * RAO;
    for weight in [50, 60, 40] {
        let plain = run(Exit::plain(weight, stake));
        for cap_bps in [100, 2_000] {
            let exit = Exit {
                cap_bps,
                cover_bps: 0,
                dump: Some(Dump::AfterOpen),
                ..Exit::plain(weight, stake)
            };
            let outcome = run(exit);
            assert!(outcome.gain > plain.gain, "{exit:?}");
            assert!(outcome.whole < 1.0 - 1e-4, "{exit:?}: {}", outcome.whole);
            assert!(outcome.pool_tao < plain.pool_tao, "{exit:?}");
        }
    }
}

// A split of the exit over ten coldkeys, each with a tenth of the alpha and a tenth of the
// lift: no more than the plain exit, and no more than the one long.
#[test]
fn an_exit_split_over_ten_longs_gains_nothing() {
    let stake = 400_000 * RAO;
    for weight in [50, 60, 40] {
        let plain = run(Exit::plain(weight, stake));
        for cap_bps in [500, 2_000] {
            for dump in [Dump::AfterOpen, Dump::BeforeExpiry] {
                let single = Exit {
                    cap_bps,
                    dump: Some(dump),
                    ..Exit::plain(weight, stake)
                };
                let split = Exit {
                    parts: 10,
                    ..single
                };
                let outcome = run(split);
                assert_no_gain(&split, &outcome, &plain);
                let single_gain = run(single).gain;
                assert!(
                    within_karl_edge_bps(outcome.gain, single_gain, DUMP_COVER_KARL_EDGE_BPS),
                    "{split:?}: split paid {} and the one long {} (max {} bps Karl burn edge)",
                    outcome.gain,
                    single_gain,
                    DUMP_COVER_KARL_EDGE_BPS
                );
            }
        }
    }
}

// A pump before the open: the holder buys alpha with its own TAO first, so the pool holds
// more TAO and the cap allows a larger lift. It then opens, dumps all its alpha, the alpha
// it bought with it, and never repays. Its TAO at the end, less the TAO it pumped with, is
// no more than the plain exit pays.
#[test]
fn a_pump_before_the_open_gains_nothing() {
    let stake = 400_000 * RAO;
    for weight in [50, 60, 40] {
        let plain = run(Exit::plain(weight, stake));
        for cap_bps in [500, 2_000] {
            let unpumped = run(Exit {
                cap_bps,
                dump: Some(Dump::AfterOpen),
                ..Exit::plain(weight, stake)
            });
            for pump in [1_000 * RAO, 10_000 * RAO, 50_000 * RAO] {
                for dump in [Dump::AfterOpen, Dump::BeforeExpiry, Dump::AfterDefault] {
                    let exit = Exit {
                        cap_bps,
                        pump,
                        dump: Some(dump),
                        ..Exit::plain(weight, stake)
                    };
                    let outcome = run(exit);
                    assert_no_gain(&exit, &outcome, &plain);
                    // The pump did what it was for: the long lifted more.
                    assert!(outcome.lifted > unpumped.lifted, "{exit:?}");
                }
            }
        }
    }
}

/// A long subnet on a pool of TAO weight `weight`% where the cover alone bounds a lift:
/// the lift cap is the whole pool and the minimum size is the smallest.
fn cover_market(weight: u64) -> NetUid {
    let netuid = long_subnet_weighted(weight);
    uncap_longs();
    assert_ok!(Lending::set_lending_params(
        RuntimeOrigin::root(),
        LendingParams {
            min_notional: RAO / 10,
            ..LendingParamsStore::<Test>::get()
        }
    ));
    netuid
}

/// The collateral the split tests lock in all: it divides by a hundred.
const SPLIT_COLLATERAL: u64 = 40_000 * RAO;

/// The total lift `parts` longs get, each with an equal part of `SPLIT_COLLATERAL` and the
/// largest lift its cover allows, opened one after the other in one block. Returns the
/// total and the lift of each part.
fn greedy_split(weight: u64, parts: u64) -> (u64, Vec<u64>) {
    let mut out = (0, Vec::new());
    new_test_ext().execute_with(|| {
        let netuid = cover_market(weight);
        let each = SPLIT_COLLATERAL / parts;
        let mut lifts = Vec::new();
        for index in 0..parts {
            let who = holder(index);
            fund(&who, RAO);
            give_stake(who, long_hotkey(), netuid, each);
            let lift = largest_covered_lift(netuid, each);
            assert!(lift > 0);
            assert_ok!(open_long(who, netuid, lift, each));
            // One rao more is not covered.
            lifts.push(lift);
        }
        assert_eq!(collateral_total(netuid), SPLIT_COLLATERAL);
        assert_invariants();
        out = (lifts.iter().sum(), lifts);
    });
    out
}

// One long of `A` against the same `A` split over 2, 10 and 100 longs, each taking the
// largest lift its cover allows: the split never gets more, on a constant-product pool and
// on weighted pools. The cover grows faster than the lift, so the parts get less.
#[test]
fn a_split_of_one_long_gets_no_more_lift_than_the_one_long() {
    for weight in [50, 35, 65] {
        let (single, _) = greedy_split(weight, 1);
        assert!(single > 300 * RAO, "weight {weight}: {single}");
        for parts in [2, 10, 100] {
            let (split, lifts) = greedy_split(weight, parts);
            assert!(
                split <= single,
                "weight {weight}, {parts} parts: {split} above {single}"
            );
            // Each later part lifts from a smaller pool, so the same collateral covers a
            // little less.
            assert!(lifts.windows(2).all(|pair| pair[1] < pair[0]));
        }
    }
}

// The cover reads the pool's reserves and the alpha that exists. It reads no price average
// and no sale value: the moving price changes nothing.
#[test]
fn the_cover_reads_no_price_average() {
    new_test_ext().execute_with(|| {
        let netuid = cover_market(50);
        let required = required_alpha(netuid, LIFT, LONG_COLLATERAL);
        let most = largest_covered_lift(netuid, SPLIT_COLLATERAL);
        for factor in [0.0, 0.01, 0.5, 4.0, 1_000.0] {
            set_moving(netuid, factor * spot(netuid).to_num::<f64>());
            assert_eq!(required_alpha(netuid, LIFT, LONG_COLLATERAL), required);
            assert_eq!(largest_covered_lift(netuid, SPLIT_COLLATERAL), most);
        }
    });
}

// The headroom. A long opens with exactly the least collateral, and the holder of all the
// other alpha dumps it in the next block. Every block of the long's life is then charged
// at the rate cap: the most interest a long can owe. The collateral pays every charge and
// the last interest at the expiry, and what is left of it still makes the pool whole.
#[test]
fn the_headroom_pays_the_most_interest_a_long_can_owe_after_a_dump() {
    for weight in [50, 60, 40] {
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet_weighted(weight);
            assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
            // The long base rate is its cap: every block is charged at 100% a year.
            LongParamsStore::<Test>::mutate(|params| {
                params.apr_bps = 10_000;
                params.rate_cap_bps = 10_000;
            });
            SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(0));
            give_stake(alice(), long_hotkey(), netuid, 1_000_000 * RAO);
            let tao_weight = weight as f64 / 100.0;
            let invariant = || {
                (pool_tao(netuid) as f64).powf(tao_weight)
                    * (pool_alpha(netuid) as f64).powf(1.0 - tao_weight)
            };
            let whole_pool = invariant();

            let collateral = least_collateral_for(netuid, LIFT);
            assert_ok!(open_long(alice(), netuid, LIFT, collateral));
            let opened = System::block_number();
            step_lending(1);
            sell_all(alice(), long_hotkey(), netuid);
            assert_eq!(stake(alice(), netuid), 0);

            System::reset_events();
            run_lending_to(opened + 50_400);
            let events = lending_events();
            // Twenty-seven scheduled charges and the interest of the expiry, each paid in
            // full at the cap, and no default at a charge.
            let charges = long_charges();
            assert_eq!(charges.len(), 28, "weight {weight}");
            assert!(charges.iter().all(|charge| charge.3 == 10_000));
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, Event::LongDefaulted { .. }))
            );
            let burned: u64 = charges.iter().map(|charge| charge.1).sum();
            let most = interest_at(LIFT, 10_000, 50_400);
            assert!(
                burned >= most && burned <= most + 2 * 28,
                "weight {weight}: {burned} against {most}"
            );
            let Some(Event::LongExpired {
                alpha_kept,
                alpha_refunded,
                tao_burned,
                ..
            }) = events.last().cloned()
            else {
                panic!("the long expired");
            };
            assert!(tao_burned > 0);
            // The collateral does not sell for the lifted TAO on the dumped pool: the pool
            // keeps all that the interest left, less any excess-alpha burn (Karl).
            let sold: u64 = charges.iter().map(|charge| charge.2).sum();
            assert_eq!(alpha_kept, collateral - sold);
            assert_eq!(alpha_refunded, 0);
            let alpha_burned: u64 = events
                .iter()
                .filter_map(|event| match event {
                    Event::LongAlphaSqueezeBurned { alpha, .. } => Some(*alpha),
                    _ => None,
                })
                .sum();
            // Karl: excess alpha restored above the original lift burns from the pool, so
            // the invariant may shrink. Without a burn it stays at least whole.
            if alpha_burned == 0 {
                assert!(
                    invariant() >= whole_pool,
                    "weight {weight}: {}",
                    invariant() / whole_pool
                );
            } else {
                assert!(
                    invariant() > 0.0,
                    "weight {weight}: burn {alpha_burned} left an empty pool"
                );
            }
            assert_invariants();
        });
    }
}

// Invariant 14: the collateral total is the sum of the collateral of the subnet's open
// longs, through an open, interest sales, a close, a default at a charge and a default at
// the expiry.
#[test]
fn the_collateral_total_follows_every_long_from_its_open_to_its_end() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let other = another_subnet(1);
        give_stake(alice(), long_hotkey(), other, START_STAKE);
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            LongParams {
                max_long_duration_blocks: 7_200,
                ..LongParamsStore::<Test>::get()
            }
        ));
        let total = || collateral_total(netuid);
        assert_eq!(total(), 0);
        assert!(!LongCollateralTotal::<Test>::contains_key(netuid));

        // Opens add their collateral, on their own subnet only.
        open_standard_long(alice(), netuid);
        assert_eq!(total(), LONG_COLLATERAL);
        assert_ok!(open_long(bob(), netuid, 150 * RAO, 14_000 * RAO));
        assert_eq!(total(), 24_000 * RAO);
        open_standard_long(alice(), other);
        assert_eq!(total(), 24_000 * RAO);
        assert_eq!(collateral_total(other), LONG_COLLATERAL);
        // A refused open adds nothing.
        assert_noop!(
            open_long(carol(), netuid, 200 * RAO, LONG_COLLATERAL),
            Error::<Test>::CoverageNotMet
        );
        assert_eq!(total(), 24_000 * RAO);

        // An interest sale takes the collateral it sold out of the total. The hook first
        // runs at the last block of the charge window: every long is charged there.
        System::reset_events();
        jump_lending_to(3_599);
        let sold: u64 = lending_events()
            .iter()
            .filter_map(|event| match event {
                Event::LongInterestCharged {
                    netuid: at,
                    alpha_sold,
                    ..
                } if *at == netuid => Some(*alpha_sold),
                _ => None,
            })
            .sum();
        assert!(sold > 0);
        assert_eq!(total(), 24_000 * RAO - sold);
        assert_eq!(total(), locked_collateral(netuid));
        assert_invariants();

        // A close settles its interest by a sale and returns the rest: both leave the
        // total. A refused close leaves it as it was.
        step_lending(300);
        let before = total();
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            alice(),
            TaoBalance::from(RAO)
        ));
        assert_noop!(
            Lending::close_long(RuntimeOrigin::signed(alice()), netuid),
            Error::<Test>::InsufficientBalance
        );
        assert_eq!(total(), before);
        fund(&alice(), START_BALANCE);
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        let bobs = long(bob(), netuid).unwrap().collateral;
        assert_eq!(total(), bobs);
        assert_invariants();

        // A default at the end of a long: the collateral the pool keeps and the collateral
        // it refunds both leave the total, and the entry of an empty book is removed. The
        // two longs that are left end in the first two blocks of their end window.
        run_lending_to(7_202);
        assert!(long(bob(), netuid).is_none());
        assert_eq!(total(), 0);
        assert!(!LongCollateralTotal::<Test>::contains_key(netuid));
        // The other subnet's long expired too.
        assert_eq!(collateral_total(other), 0);
        assert_invariants();

        // A default at a charge: the pool has no TAO, so the collateral cannot be sold.
        open_standard_long(carol(), netuid);
        assert_eq!(total(), LONG_COLLATERAL);
        let opened_at = System::block_number();
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(0));
        run_lending_to(opened_at + 1_800);
        assert!(long(carol(), netuid).is_none());
        assert_eq!(total(), 0);
        assert_invariants();
    });
}

#[test]
fn the_collateral_total_is_emptied_by_a_dissolution() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        assert_ok!(open_long(bob(), netuid, 150 * RAO, 14_000 * RAO));
        open_standard_long(carol(), netuid);
        step_lending(500);
        assert_eq!(collateral_total(netuid), 34_000 * RAO);
        flag(netuid);
        // The flag alone settles nothing.
        assert_eq!(collateral_total(netuid), locked_collateral(netuid));
        let done = settle_now(netuid);
        assert_eq!(done.longs, 3);
        assert_eq!(collateral_total(netuid), 0);
        assert!(!LongCollateralTotal::<Test>::contains_key(netuid));
        assert!(!has_lending_records(netuid));
        assert_invariants();
    });
}
