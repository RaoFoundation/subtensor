//! The settlement of a dissolved subnet in pages (spec section 10): at most
//! `MaxDissolveSettlementsPerBlock` steps a page, every position at what was frozen when the
//! settlement started, each settled once, and nothing lost.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;

use frame_support::assert_ok;
use pallet_subtensor::{LendingInterface, SubnetTAO};
use sp_core::U256;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    BuyLongPositions, DissolveProgress, Event, LongCollateralTotal, LongLiftTotal, LongPositions,
    ShortProceedsTotal, SyntheticOutstanding, TotalPositions,
    dissolution::{DissolveStage, Dissolved},
    math::pro_rata_floor,
    types::Side,
};

const SHORTS: u64 = 12;
const LONGS: u64 = 10;
const BUYING_LONGS: u64 = 3;

fn long_holder(index: u64) -> U256 {
    U256::from(7_000 + index)
}

/// A funded holder whose whole stake on `netuid` is `collateral`.
fn holder(index: u64, netuid: NetUid, collateral: u64) -> U256 {
    let who = long_holder(index);
    fund(&who, START_BALANCE);
    give_stake(who, long_hotkey(), netuid, collateral);
    who
}

/// A subnet with `SHORTS` shorts, `LONGS` longs and `BUYING_LONGS` buying longs, each of a
/// different holder and size, flagged for dissolution.
fn crowded_subnet() -> NetUid {
    let netuid = buy_long_subnet();
    uncap_longs();
    for index in 0..LONGS {
        let collateral = (6_000 + 500 * index) * RAO;
        let who = holder(index, netuid, collateral);
        assert_ok!(open_long(who, netuid, (10 + index) * RAO, collateral));
    }
    for index in 0..BUYING_LONGS {
        let collateral = (20_000 + 700 * index) * RAO;
        let who = holder(100 + index, netuid, collateral);
        begin_block_on(netuid);
        assert_ok!(open_buy_long(who, netuid, LIFT + index * RAO, collateral));
    }
    for index in 0..SHORTS {
        assert_ok!(Lending::open_short(
            RuntimeOrigin::signed(trader(index)),
            netuid,
            (120 + 2 * index) * RAO,
            60 * RAO,
            0
        ));
    }
    step_lending(200);
    flag(netuid);
    netuid
}

/// What one settlement did, for comparing two runs: each holder's `(paid, refund)` by side,
/// the pot after it and the number of pages.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    shorts: BTreeMap<U256, (u64, u64)>,
    longs: BTreeMap<U256, (u64, u64)>,
    pot: u64,
    pages: u32,
}

/// Runs the settlement of `netuid` page by page, checking each page against the bound.
fn settle_in_pages(netuid: NetUid) -> Outcome {
    let steps = MaxDissolveSettlementsPerBlock::get();
    let bound = Lending::dissolution_page_weight();
    Lending::start_dissolution(netuid, counted_alpha(netuid));
    let mut outcome = Outcome {
        shorts: BTreeMap::new(),
        longs: BTreeMap::new(),
        pot: 0,
        pages: 0,
    };
    let mut all = Dissolved::default();
    loop {
        System::reset_events();
        let (page, finished) = Lending::dissolve_page(netuid);
        outcome.pages += 1;
        assert!(page.shorts + page.claimed + page.longs <= steps);
        assert!(Lending::dissolution_weight(&page).all_lte(bound));
        for event in lending_events() {
            match event {
                Event::ShortSettledOnDissolution {
                    who, paid, refund, ..
                } => {
                    // A short is settled once.
                    assert!(outcome.shorts.insert(who, (paid, refund)).is_none());
                }
                Event::LongSettledOnDissolution {
                    who, paid, refund, ..
                } => {
                    // A long is paid once.
                    assert!(outcome.longs.insert(who, (paid, refund)).is_none());
                }
                Event::InterestCharged { .. } | Event::LongInterestCharged { .. } => {
                    panic!("the settlement charged interest")
                }
                _ => {}
            }
        }
        // The books and the indexes hold between pages.
        assert_invariants();
        all.shorts += page.shorts;
        all.claimed += page.claimed;
        all.longs += page.longs;
        assert_eq!(Lending::dissolution_pending(netuid), !finished);
        if finished {
            break;
        }
        assert!(outcome.pages < 1_000, "the settlement stalled");
    }
    let longs = (LONGS + BUYING_LONGS) as u32;
    assert_eq!(
        (all.shorts, all.claimed, all.longs),
        (SHORTS as u32, longs, longs)
    );
    outcome.pot = SubnetTAO::<Test>::get(netuid).to_u64();
    outcome
}

// Many positions and a bound of three steps a page. The settlement takes many pages, does at
// most three steps in each, settles every position exactly once, charges no interest, and
// leaves both books at zero. Every rao of custody goes to the pot or back to its holder, and
// the pot is the old pot plus what the shorts paid less what the longs were paid. The
// outcome is the one a single page gives, to the rao.
#[test]
fn a_settlement_in_pages_settles_each_position_once_and_loses_nothing() {
    let run = |steps: u32| {
        let mut outcome = None;
        new_test_ext().execute_with(|| {
            MaxDissolveSettlementsPerBlock::set(steps);
            let netuid = crowded_subnet();
            let custody_before: u64 = (0..SHORTS)
                .map(|index| balance(&custody(trader(index), netuid)))
                .sum();
            let holders: Vec<U256> = (0..LONGS)
                .chain(100..100 + BUYING_LONGS)
                .map(long_holder)
                .collect();
            let held: Vec<u64> = holders.iter().map(balance).collect();
            let pot_account = SubtensorModule::get_subnet_account_id(netuid).unwrap();
            let (account_before, pot_before) = (
                balance(&pot_account),
                SubnetTAO::<Test>::get(netuid).to_u64(),
            );

            let result = settle_in_pages(netuid);

            let paid: u64 = result.shorts.values().map(|entry| entry.0).sum();
            let refunded: u64 = result.shorts.values().map(|entry| entry.1).sum();
            assert_eq!(paid + refunded, custody_before);
            let to_longs: u64 = result.longs.values().map(|entry| entry.1).sum();
            for (who, before) in holders.iter().zip(&held) {
                assert_eq!(balance(who), before + result.longs[who].1);
            }
            assert_eq!(result.pot, pot_before + paid - to_longs);
            assert_eq!(balance(&pot_account), account_before + paid - to_longs);
            // Both books are at zero and nothing of the settlement is left.
            assert_eq!(SyntheticOutstanding::<Test>::get(netuid), 0);
            assert_eq!(ShortProceedsTotal::<Test>::get(netuid), 0);
            assert_eq!(LongLiftTotal::<Test>::get(netuid), 0);
            assert_eq!(LongCollateralTotal::<Test>::get(netuid), 0);
            assert_eq!(TotalPositions::<Test>::get(), 0);
            assert!(!DissolveProgress::<Test>::contains_key(netuid));
            assert!(!has_lending_records(netuid));
            assert_invariants();
            outcome = Some(result);
        });
        outcome.unwrap()
    };
    let paged = run(3);
    let whole = run(64);
    // 12 shorts, 13 claims and 13 payments: 38 steps, three a page.
    assert_eq!(paged.pages, 13);
    assert_eq!(whole.pages, 1);
    assert_eq!(paged.shorts, whole.shorts);
    assert_eq!(paged.longs, whole.longs);
    assert_eq!(paged.pot, whole.pot);
}

// The cleanup runs the pages one a block, and pays no staker before the last.
#[test]
fn the_cleanup_runs_one_page_a_block_and_pays_the_stakers_after_the_last() {
    new_test_ext().execute_with(|| {
        MaxDissolveSettlementsPerBlock::set(3);
        let netuid = crowded_subnet();
        let stakers = [alice(), bob(), carol(), dave()];
        let before: Vec<u64> = stakers.iter().map(balance).collect();
        let mut blocks_with_a_page = 0;
        let mut lending_done = false;
        for _ in 0..512 {
            if !cleanup_pending(netuid) {
                break;
            }
            let open = TotalPositions::<Test>::get();
            System::reset_events();
            run_block_idle();
            System::set_block_number(System::block_number() + 1);
            let settled = lending_events()
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        Event::ShortSettledOnDissolution { .. }
                            | Event::LongSettledOnDissolution { .. }
                    )
                })
                .count() as u32;
            // At most three positions leave in a block.
            assert!(open - TotalPositions::<Test>::get() <= 3);
            assert_eq!(settled, open - TotalPositions::<Test>::get());
            if Lending::dissolution_pending(netuid) {
                blocks_with_a_page += 1;
                let now: Vec<u64> = stakers.iter().map(balance).collect();
                assert_eq!(now, before, "a staker was paid during the settlement");
            } else if !lending_done && TotalPositions::<Test>::get() == 0 {
                lending_done = true;
            }
        }
        assert!(!cleanup_pending(netuid));
        assert!(lending_done);
        assert!(blocks_with_a_page >= 12);
        assert!(!has_lending_records(netuid));
        // The stakers were paid at the end.
        let now: Vec<u64> = stakers.iter().map(balance).collect();
        assert!(now.iter().zip(&before).any(|(now, before)| now > before));
    });
}

// A coldkey swap in the middle of the claim walk moves a long to a new key, and so to a new
// place in the walk. The sum of the claims stays exact: each long is counted once, so a pot
// that cannot pay every holder is split by the same factor as with no swap. Several sets of
// new keys move summed longs ahead of the cursor and unsummed longs behind it.
#[test]
fn a_coldkey_swap_during_the_claim_walk_keeps_every_payment_exact() {
    let run = |base: Option<u64>| {
        let mut out = (BTreeMap::new(), 0u128, (0u32, 0u32));
        new_test_ext().execute_with(|| {
            MaxDissolveSettlementsPerBlock::set(2);
            let netuid = buy_long_subnet();
            uncap_longs();
            uncover_longs();
            // A long with a large lift on little collateral: its share is below its debt,
            // and its lift is counted in the shares of the others.
            let thin = holder(200, netuid, 1_000 * RAO);
            assert_ok!(open_long(thin, netuid, 20_000 * RAO, 1_000 * RAO));
            for index in 0..8u64 {
                let collateral = (300_000 + 50_000 * index) * RAO;
                let who = holder(index, netuid, collateral);
                assert_ok!(open_long(who, netuid, LIFT, collateral));
            }
            for index in 0..3u64 {
                let collateral = (400_000 + 50_000 * index) * RAO;
                let who = holder(100 + index, netuid, collateral);
                begin_block_on(netuid);
                assert_ok!(open_buy_long(who, netuid, LIFT, collateral));
            }
            // The pool lost most of its TAO: the pot cannot pay every holder.
            SubnetTAO::<Test>::insert(netuid, TaoBalance::from(500 * RAO));
            flag(netuid);
            Lending::start_dissolution(netuid, counted_alpha(netuid));
            // Into the claim walk: the first page has no short, so it sums two walk-away
            // longs.
            Lending::dissolve_page(netuid);
            let mut new_key = BTreeMap::new();
            let mut moves = (0u32, 0u32);
            if let Some(base) = base {
                // Every holder with a claim swaps to a fresh key.
                let walk = DissolveProgress::<Test>::get(netuid).unwrap().stage;
                let DissolveStage::LongClaims { side, last, .. } = walk else {
                    panic!("not in the claim walk");
                };
                let at = u8::from(side == Side::BuyLong);
                for index in (0..8u64).chain(100..103) {
                    let old = long_holder(index);
                    let new = U256::from(base + index);
                    let in_long_map = LongPositions::<Test>::contains_key(netuid, old);
                    let key = |who: &U256| {
                        if in_long_map {
                            LongPositions::<Test>::hashed_key_for(netuid, who)
                        } else {
                            BuyLongPositions::<Test>::hashed_key_for(netuid, who)
                        }
                    };
                    let rank = u8::from(!in_long_map);
                    let summed = |who: U256| {
                        rank < at
                            || (rank == at
                                && last.as_ref().is_some_and(|last| key(&who) <= key(last)))
                    };
                    match (summed(old), summed(new)) {
                        (true, false) => moves.0 += 1,
                        (false, true) => moves.1 += 1,
                        _ => {}
                    }
                    assert_ok!(<Lending as LendingInterface<U256>>::on_coldkey_swap(
                        &old, &new
                    ));
                    new_key.insert(index, new);
                }
            }
            let mut owed_in_all = 0;
            loop {
                if let Some(state) = DissolveProgress::<Test>::get(netuid)
                    && let DissolveStage::LongPay {
                        owed_in_all: owed, ..
                    } = state.stage
                {
                    owed_in_all = owed;
                }
                System::reset_events();
                let (_, finished) = Lending::dissolve_page(netuid);
                for event in lending_events() {
                    if let Event::LongSettledOnDissolution { who, refund, .. } = event {
                        let index = (0..8u64)
                            .chain(100..103)
                            .chain([200])
                            .find(|index| {
                                new_key.get(index).copied().unwrap_or(long_holder(*index)) == who
                            })
                            .unwrap();
                        assert!(out.0.insert(index, refund).is_none());
                    }
                }
                if finished {
                    break;
                }
            }
            // The pot cannot pay what the holders are owed: the factor applies.
            assert!(owed_in_all > u128::from(500 * RAO));
            assert_eq!(out.0.len(), 12);
            assert!(out.0.values().sum::<u64>() <= 500 * RAO);
            assert!(!has_lending_records(netuid));
            out.1 = owed_in_all;
            out.2 = moves;
        });
        out
    };
    let (plain, plain_owed, _) = run(None);
    let mut crossed = (0, 0);
    for base in [90_000, 91_000, 92_000, 93_000, 94_000] {
        let (swapped, swapped_owed, moves) = run(Some(base));
        assert_eq!(swapped_owed, plain_owed, "keys from {base}");
        assert_eq!(swapped, plain, "keys from {base}");
        crossed.0 += moves.0;
        crossed.1 += moves.1;
    }
    // The swaps moved longs both ways across the cursor.
    assert!(crossed.0 > 0 && crossed.1 > 0, "{crossed:?}");
}

// The claims are summed on the split frozen when the last short is settled, so a claim
// never depends on the page it is summed in.
#[test]
fn every_claim_is_on_the_one_frozen_split() {
    new_test_ext().execute_with(|| {
        MaxDissolveSettlementsPerBlock::set(2);
        let netuid = crowded_subnet();
        Lending::start_dissolution(netuid, counted_alpha(netuid));
        let mut frozen = None;
        let mut summed = 0u128;
        loop {
            let before = DissolveProgress::<Test>::get(netuid).map(|state| state.stage);
            let claims_before: u128 = match &before {
                Some(DissolveStage::LongClaims { owed_in_all, .. }) => *owed_in_all,
                _ => 0,
            };
            let (_, finished) = Lending::dissolve_page(netuid);
            if let Some(state) = DissolveProgress::<Test>::get(netuid) {
                match state.stage {
                    DissolveStage::LongClaims {
                        split, owed_in_all, ..
                    } => {
                        assert_eq!(*frozen.get_or_insert(split), split);
                        assert!(owed_in_all >= claims_before);
                        summed = owed_in_all;
                    }
                    DissolveStage::LongPay {
                        split,
                        owed_in_all,
                        payable,
                        pot_taken,
                    } => {
                        assert_eq!(*frozen.get_or_insert(split), split);
                        assert!(owed_in_all >= summed);
                        summed = owed_in_all;
                        assert!(pot_taken <= payable);
                    }
                    DissolveStage::Shorts => assert!(frozen.is_none()),
                }
            }
            if finished {
                break;
            }
        }
        let split = frozen.unwrap();
        assert!(split.lifted > 0 && split.alpha > 0);
        assert!(summed > 0);
        assert!(pro_rata_floor(split.with_lifts(), RAO, split.alpha) > 0);
        assert!(!has_lending_records(netuid));
    });
}
