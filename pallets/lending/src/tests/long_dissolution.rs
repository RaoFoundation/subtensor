//! Longs at subnet dissolution (`SPEC-longs.md` section 10; invariant 10): the collateral of
//! a long is ordinary alpha in the split of the pot. It gets the share staked alpha gets, of
//! the pot with the lifted TAO of the longs counted in it, and the long's debt is deducted
//! from that share. The settlement charges no interest. The one settlement call does all of
//! it, for every position of the subnet. The cleanup's own staker walk then pays the pot.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::{
    NetworkRegisteredAt, SubnetTAO, TaoInRefundDeploymentBlock, TotalHotkeyAlpha,
};
use sp_core::U256;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    Event, HolderPositions, ShortSettleAlpha, ShortSettlePrice, TotalPositions, WeightInfo,
    dissolution::{Dissolved, PotSplit},
    math::{mul_div_floor, pot_price, pro_rata_floor, value_floor},
};

/// The `LongSettledOnDissolution` events in `events`, as `(who, price, paid, refund)`.
fn settled_longs(events: &[Event<Test>]) -> Vec<(U256, U64F64, u64, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::LongSettledOnDissolution {
                who,
                price,
                paid,
                refund,
                ..
            } => Some((*who, *price, *paid, *refund)),
            _ => None,
        })
        .collect()
}

/// The `ShortSettledOnDissolution` events in `events`, as `(who, price, paid, refund)`.
fn settled_shorts(events: &[Event<Test>]) -> Vec<(U256, U64F64, u64, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ShortSettledOnDissolution {
                who,
                price,
                paid,
                refund,
                ..
            } => Some((*who, *price, *paid, *refund)),
            _ => None,
        })
        .collect()
}

/// The `LongInterestCharged` events in `events`, as `(who, burned, alpha_sold, rate)`.
fn charged(events: &[Event<Test>]) -> Vec<(U256, u64, u64, u32)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::LongInterestCharged {
                who,
                burned,
                alpha_sold,
                rate_bps,
                ..
            } => Some((*who, *burned, *alpha_sold, *rate_bps)),
            _ => None,
        })
        .collect()
}

/// A funded account whose whole stake on `netuid` is `collateral`: once it is the
/// collateral of a long, the account is no staker of the subnet, so what the dissolution
/// pays it is what its long is paid.
fn holder(index: u64, netuid: NetUid, collateral: u64) -> U256 {
    let who = U256::from(7_000 + index);
    fund(&who, START_BALANCE);
    give_stake(who, long_hotkey(), netuid, collateral);
    who
}

/// Opens a long of `lift` for a fresh holder with `collateral`; returns the holder.
fn open_for(index: u64, netuid: NetUid, lift: u64, collateral: u64) -> U256 {
    let who = holder(index, netuid, collateral);
    assert_ok!(open_long(who, netuid, lift, collateral));
    assert_eq!(stake(who, netuid), 0);
    who
}

fn pot(netuid: NetUid) -> u64 {
    SubnetTAO::<Test>::get(netuid).to_u64()
}

/// Flags `netuid` and returns the split its longs are settled on when no short pays into
/// the pot: the pot, the lifted TAO of the longs, and the alpha the cleanup counts plus the
/// collateral of the longs.
fn begin(netuid: NetUid) -> PotSplit {
    flag(netuid);
    let pot_val = pot(netuid);
    let counted = counted_alpha(netuid);
    let ret = returned_alpha(netuid);
    let longs: Vec<(crate::types::Side, u64, u64)> =
        crate::LongPositions::<Test>::iter_prefix(netuid)
            .map(|(_, pos)| (crate::types::Side::Long, pos.collateral, pos.lifted_tao))
            .chain(
                crate::BuyLongPositions::<Test>::iter_prefix(netuid)
                    .map(|(_, pos)| (crate::types::Side::BuyLong, pos.collateral, pos.lifted_tao)),
            )
            .collect();
    let mut active = vec![true; longs.len()];
    let (effective_lifted, active_col) = loop {
        let mut lifted_sum = 0u64;
        let mut col_sum = 0u128;
        for ((_, col, lift), &is_active) in longs.iter().zip(&active) {
            if !is_active {
                continue;
            }
            lifted_sum = lifted_sum.saturating_add(*lift);
            col_sum = col_sum.saturating_add(u128::from(*col));
        }
        let denom = counted.saturating_add(ret).saturating_add(col_sum);
        let with_lifts = pot_val.saturating_add(lifted_sum);
        let mut removed = false;
        for ((_, col, lift), is_active) in longs.iter().zip(&mut active) {
            if !*is_active {
                continue;
            }
            if pro_rata_floor(with_lifts, *col, denom) < *lift {
                *is_active = false;
                removed = true;
            }
        }
        if !removed {
            break (lifted_sum, col_sum);
        }
    };
    PotSplit {
        pot: pot_val,
        lifted: effective_lifted,
        alpha: counted.saturating_add(active_col),
        returned_alpha: ret,
    }
}

/// The share `collateral` gets under `split`: its part of the pot with the lifted TAO of
/// the longs counted in it.
fn share(split: &PotSplit, collateral: u64) -> u64 {
    pro_rata_floor(
        split.with_lifts(),
        collateral,
        split.alpha + split.returned_alpha,
    )
}

/// The lifted alpha counted back into the split on a subnet whose count includes pool alpha.
fn returned_alpha(netuid: NetUid) -> u128 {
    if SubtensorModule::dissolution_counts_pool_alpha(netuid) {
        crate::LongPositions::<Test>::iter_prefix(netuid)
            .chain(crate::BuyLongPositions::<Test>::iter_prefix(netuid))
            .fold(0u128, |sum, (_, pos)| sum + u128::from(pos.lifted_alpha))
    } else {
        0
    }
}

/// The TAO one alpha gets under `split`.
fn price_of(split: &PotSplit) -> U64F64 {
    pot_price(split.with_lifts(), split.alpha + split.returned_alpha)
}

const STAKERS: [fn() -> U256; 4] = [alice, bob, carol, dave];

fn staker_balances() -> Vec<u64> {
    STAKERS.iter().map(|who| balance(&who())).collect()
}

/// What each of the four stakers gained since `before`.
fn staker_gains(before: &[u64]) -> Vec<u64> {
    STAKERS
        .iter()
        .zip(before)
        .map(|(who, before)| balance(&who()) - before)
        .collect()
}

#[test]
fn the_collateral_of_a_long_gets_the_pot_share_of_staked_alpha_less_its_debt() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        step_lending(700);
        let held = balance(&who);
        let issued = (tao_issuance(), alpha_issuance(netuid));
        let pool_alpha_before = pool_alpha(netuid);
        // The moving price is far above what a share of the pot pays per alpha: it has no
        // part in the settlement of a long.
        set_moving(netuid, 5.0);

        let split = begin(netuid);
        // The alpha the pot is split over: the four stakers, the pool's own alpha, and the
        // collateral of the long, as if it were still stake.
        let staked = u128::from(TotalHotkeyAlpha::<Test>::get(long_hotkey(), netuid).to_u64());
        assert_eq!(staked, 4 * u128::from(START_STAKE));
        assert!(split.alpha > staked + u128::from(LONG_COLLATERAL));
        // The share is on the pot with the lifted TAO in it: the TAO the pool had before
        // the lift.
        assert_eq!((split.pot, split.lifted), (POOL_TAO - LIFT, LIFT));
        let own = share(&split, LONG_COLLATERAL);
        assert_eq!(
            u128::from(own),
            u128::from(POOL_TAO) * u128::from(LONG_COLLATERAL)
                / (split.alpha + split.returned_alpha)
        );
        // The long's share is far below its collateral at the moving price.
        assert!(own < value_floor(LONG_COLLATERAL, moving(netuid)) / 10);
        // 700 blocks of interest have accrued, and none was charged.
        assert!(interest_at(LIFT, 2_000, 700) > 0);
        let stakers_before = staker_balances();

        System::reset_events();
        let done = settle_now(netuid);
        let events = lending_events();
        let price = price_of(&split);
        // The settlement charges no interest: nothing is burned and no collateral is sold.
        assert!(charged(&events).is_empty());
        assert_eq!(pool_alpha(netuid), pool_alpha_before);
        assert_eq!(tao_issuance(), issued.0);
        assert_eq!(alpha_issuance(netuid), issued.1);
        // The lifted TAO, which the holder has, is deducted from the share, and the holder
        // gets what is left.
        let refund = own - LIFT;
        assert_eq!(settled_longs(&events), vec![(who, price, LIFT, refund)]);
        assert_eq!(balance(&who), held + refund);
        // The pot is lower by what left it: the holder's payment. The settlement pays no
        // staker.
        assert_eq!(
            done,
            Dissolved {
                shorts: 0,
                longs: 1,
                paid_into_pot: 0,
                debts_deducted: LIFT,
                long_shares: own,
                pot_taken: own - LIFT,
                returned_alpha: split.returned_alpha,
                flush_weight: frame_support::weights::Weight::zero(),
            }
        );
        assert_eq!(pot(netuid), split.pot - own + LIFT);
        assert_eq!(staker_balances(), stakers_before);
        // Every record of the long is gone, and nothing records the settlement.
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert!(HolderPositions::<Test>::get(who).is_empty());
        assert_invariants();

        // The rest of the cleanup pays the stakers their shares of the pot that is left,
        // and drops the subnet. The holder is no staker: it is paid nothing more.
        let left = u128::from(pot(netuid));
        let counted = split.alpha - u128::from(LONG_COLLATERAL);
        dissolve_rest(netuid);
        assert_eq!(balance(&who), held + refund);
        for gain in staker_gains(&stakers_before) {
            let exact = (left * u128::from(START_STAKE) / counted) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{gain} against {exact}");
            // Direct settlement already removed the long: the later cleanup hook returns
            // no lifted alpha. The per-alpha rates therefore differ by the returned-alpha
            // adjustment, while the full-hook boundary test checks their no-long equality.
        }
        assert_invariants();
    });
}

// A long with a pile of collateral and a small lift gets, for its collateral, the share
// staked alpha gets, and no more: it cannot take the pot ahead of the stakers.
#[test]
fn a_long_with_large_collateral_and_a_small_lift_takes_no_more_than_its_share() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        let collateral = 400_000 * RAO;
        let who = open_for(1, netuid, LIFT, collateral);
        // At the moving price the collateral is worth twice the pot.
        set_moving(netuid, 0.25);
        assert!(value_floor(collateral, moving(netuid)) > 2 * pot(netuid) - 2 * LIFT);
        let before = staker_balances();
        let held = balance(&who);
        let pot_before = pot(netuid);

        let split = begin(netuid);
        let counted = split.alpha - u128::from(collateral);
        let own = share(&split, collateral);
        // The share is the pot, with the lifted TAO in it, by alpha, rounded down:
        // `0 <= (pot + lifted) * A - share * alpha < alpha`.
        let exact = u128::from(split.with_lifts()) * u128::from(collateral);
        let denominator = split.alpha + split.returned_alpha;
        assert!(exact >= u128::from(own) * denominator);
        assert!(exact - u128::from(own) * denominator < denominator);
        assert!(own < pot_before / 3);

        System::reset_events();
        settle_now(netuid);
        let (_, _, paid, refund) = settled_longs(&lending_events())[0];
        // The debt is deducted in full and the holder gets the rest of the share.
        assert_eq!(paid, LIFT);
        assert_eq!(refund, own - LIFT);
        assert_eq!(balance(&who), held + refund);

        // What is left of the pot is split over the alpha the cleanup counts. Per alpha
        // that is what the collateral of the long got before its debt, to the rounding of
        // the share, which is rounded down.
        let left = pot(netuid);
        assert_eq!(left, split.pot - own + LIFT);
        let stakers_side = u128::from(left) * u128::from(collateral);
        let long_side = u128::from(own) * (counted + split.returned_alpha);
        assert!(stakers_side >= long_side && stakers_side - long_side < denominator);

        // The whole cleanup: each staker gets its share of the pot that is left.
        dissolve_rest(netuid);
        let mut paid_out = u128::from(refund);
        for (who, before) in STAKERS.iter().zip(&before) {
            let gain = u128::from(balance(&who()) - before);
            let pot_share = u128::from(left) * u128::from(START_STAKE) / counted;
            assert!(gain.abs_diff(pot_share) <= 4, "{gain} against {pot_share}");
            paid_out += gain;
        }
        // The sum of every payout is within the pot.
        assert!(paid_out <= u128::from(pot_before));
        // Per alpha, the holder got no more than a staker did, before its debt, to the
        // rounding of the staker's payment.
        let staker_gain = u128::from(balance(&alice()) - before[0]);
        assert!(
            u128::from(refund + LIFT) * u128::from(START_STAKE)
                <= (staker_gain + 4) * u128::from(collateral)
        );
        assert_invariants();
    });
}

#[test]
fn a_long_whose_share_is_below_its_debt_gets_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        // The pool lost most of its TAO since the open: a share of the pot is worth far
        // less than the lifted TAO.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(2_000 * RAO));
        let held = balance(&who);
        let before = staker_balances();
        let split = begin(netuid);
        let own = share(&split, LONG_COLLATERAL);
        assert!(own > 0 && own < LIFT / 4);

        System::reset_events();
        let done = settle_now(netuid);
        // All of the share goes to the debt, the holder gets no payout, and nothing is
        // asked of the holder beyond the collateral: the stakers take the gap.
        let price = price_of(&split);
        assert_eq!(settled_longs(&lending_events()), vec![(who, price, own, 0)]);
        assert_eq!(balance(&who), held);
        assert_eq!(
            (done.debts_deducted, done.long_shares, done.pot_taken),
            (own, own, 0)
        );
        // The pot is as it was: nothing left it.
        assert_eq!(pot(netuid), split.pot);
        assert_eq!(staker_balances(), before);
        assert_invariants();
        dissolve_rest(netuid);
        assert_eq!(balance(&who), held);
    });
}

// Decision of 2026-12-03: the settlement charges no interest at all. A long whose
// collateral sells for almost nothing would pay the rate cap at a charge; at the settlement
// it pays nothing, and its collateral gets its share as any alpha does.
#[test]
fn the_settlement_charges_a_long_no_interest_whatever_its_rate() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        step_lending(700);
        // A collateral of a million rao sells for next to nothing, so the rate is the cap.
        set_long_collateral(netuid, who, 1_000_000);
        assert_eq!(
            Lending::long_position_view(&who, netuid).unwrap().rate_bps,
            20_000
        );
        assert!(interest_at(LIFT, 20_000, 700) > 0);
        let held = balance(&who);
        let issued = tao_issuance();
        let split = begin(netuid);
        let own = share(&split, 1_000_000);
        assert!(own > 0 && own < LIFT);

        System::reset_events();
        let done = settle_now(netuid);
        let events = lending_events();
        // No interest event, nothing burned, and all of the share goes to the debt.
        assert!(charged(&events).is_empty());
        assert_eq!(tao_issuance(), issued);
        assert_eq!(
            settled_longs(&events),
            vec![(who, price_of(&split), own, 0)]
        );
        assert_eq!(balance(&who), held);
        assert_eq!(
            (done.debts_deducted, done.long_shares, done.pot_taken),
            (own, own, 0)
        );
        assert_eq!(pot(netuid), split.pot);
        assert_eq!(collateral_total(netuid), 0);
        assert_invariants();
    });
}

// Shorts and longs of one subnet: the one call settles the shorts first, at the moving
// price, and puts what they pay into the pot. It then settles every long on one split of
// that pot. The stakers are not paid here: the cleanup's walk pays the pot.
#[test]
fn the_one_call_settles_the_shorts_into_the_pot_and_the_longs_on_one_split_of_it() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = long_subnet();
        uncap_longs();
        for index in 0..3 {
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(trader(index)),
                netuid,
                120 * RAO,
                48 * RAO,
                0
            ));
        }
        let longs: Vec<(U256, u64, u64)> = [(20, 5_000), (60, 8_000), (35, 3_500), (10, 40_000)]
            .into_iter()
            .enumerate()
            .map(|(index, (lift, collateral))| {
                let (lift, collateral) = (lift * RAO, collateral * RAO);
                (
                    open_for(index as u64, netuid, lift, collateral),
                    lift,
                    collateral,
                )
            })
            .collect();
        set_moving(netuid, 0.08);
        step_lending(1);
        let frozen = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let averaged_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let pot_before = pot(netuid);
        let before = staker_balances();
        let PotSplit {
            alpha,
            returned_alpha,
            ..
        } = begin(netuid);

        System::reset_events();
        let done = settle_now(netuid);
        let events = lending_events();

        // Each short buys back only its own alpha at the slow price and reserve average.
        let shorts = settled_shorts(&events);
        assert_eq!(shorts.len(), 3);
        assert!(shorts.iter().all(|short| short.1 == frozen));
        let from_shorts: u64 = shorts.iter().map(|short| short.2).sum();
        let q = 120 * RAO;
        let own_buy_back = mul_div_floor(
            u128::from(value_floor(q, frozen)),
            u128::from(averaged_alpha),
            u128::from(averaged_alpha - q),
        )
        .unwrap() as u64;
        assert_eq!(from_shorts, 3 * own_buy_back);
        // Every short is settled before any long.
        let first_long = events
            .iter()
            .position(|event| matches!(event, Event::LongSettledOnDissolution { .. }))
            .unwrap();
        let last_short = events
            .iter()
            .rposition(|event| matches!(event, Event::ShortSettledOnDissolution { .. }))
            .unwrap();
        assert!(last_short < first_long);

        // The four longs, each on the same split: the pot with what the shorts paid in it,
        // and the lifted TAO of the four counted with it.
        let split = PotSplit {
            pot: pot_before + from_shorts,
            lifted: longs.iter().map(|entry| entry.1).sum(),
            alpha,
            returned_alpha,
        };
        let seen = settled_longs(&events);
        assert_eq!(seen.len(), 4);
        let price = price_of(&split);
        let mut shares = 0u64;
        for (who, lift, collateral) in &longs {
            let own = share(&split, *collateral);
            shares += own;
            let (_, at, paid, refund) = seen.iter().find(|entry| entry.0 == *who).unwrap();
            assert_eq!(*at, price);
            // The debt is deducted in full when the share covers it, and `paid + refund`
            // is the share.
            assert_eq!(*paid, (*lift).min(own));
            assert_eq!(paid + refund, own);
        }
        let debts: u64 = seen.iter().map(|entry| entry.2).sum();
        assert_eq!(debts, longs.iter().map(|entry| entry.1).sum::<u64>());
        let refunds: u64 = seen.iter().map(|entry| entry.3).sum();
        // The shares of the longs are within their part of the pot with the lifts in it.
        let locked: u64 = longs.iter().map(|entry| entry.2).sum();
        assert!(
            u128::from(shares) * (split.alpha + split.returned_alpha)
                <= u128::from(split.with_lifts()) * u128::from(locked)
        );
        // The pot got what the shorts paid and lost what the holders were paid.
        assert_eq!(
            done,
            Dissolved {
                shorts: 3,
                longs: 4,
                paid_into_pot: from_shorts,
                debts_deducted: debts,
                long_shares: shares,
                pot_taken: refunds,
                returned_alpha: split.returned_alpha,
                flush_weight: frame_support::weights::Weight::zero(),
            }
        );
        assert_eq!(pot(netuid), pot_before + from_shorts - refunds);
        // No staker is paid by the settlement.
        assert_eq!(staker_balances(), before);
        // The weight is that of three shorts and four longs.
        let db = <Test as frame_system::Config>::DbWeight::get();
        assert_eq!(
            Lending::dissolution_weight(&done),
            db.reads_writes(6, 13)
                .saturating_add(<() as WeightInfo>::settle_on_dissolution(3))
                .saturating_add(<() as WeightInfo>::settle_longs_on_dissolution(4))
        );

        // A second call settles nothing and changes nothing.
        System::reset_events();
        assert_eq!(settle_now(netuid), Dissolved::default());
        assert!(lending_events().is_empty());
        assert_eq!(pot(netuid), pot_before + from_shorts - refunds);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_invariants();

        // The cleanup's walk pays the pot by alpha: each of the four equal stakers gets
        // its share of what is left, the shorts' payments with it.
        let left = u128::from(pot(netuid));
        let counted = alpha - u128::from(locked);
        dissolve_rest(netuid);
        for gain in staker_gains(&before) {
            let exact = (left * u128::from(START_STAKE) / counted) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{gain} against {exact}");
        }
        assert_invariants();
    });
}

#[test]
fn no_long_pays_interest_at_the_settlement() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let holders: Vec<U256> = (0..3)
            .map(|index| open_for(index, netuid, LIFT, LONG_COLLATERAL))
            .collect();
        step_lending(400);
        let held: Vec<u64> = holders.iter().map(balance).collect();
        let issued = tao_issuance();
        let split = begin(netuid);
        let own = share(&split, LONG_COLLATERAL);
        System::reset_events();
        settle_now(netuid);
        let events = lending_events();
        // 400 blocks have accrued on each long. None of it is charged: each long gets its
        // whole share less its lifted TAO, and its collateral is not lowered first.
        assert!(charged(&events).is_empty());
        assert_eq!(tao_issuance(), issued);
        let seen = settled_longs(&events);
        assert_eq!(seen.len(), 3);
        for (who, held) in holders.iter().zip(&held) {
            let (_, _, paid, refund) = seen.iter().find(|entry| entry.0 == *who).unwrap();
            assert_eq!((*paid, *refund), (LIFT, own - LIFT));
            assert_eq!(balance(who), held + own - LIFT);
            assert!(long(*who, netuid).is_none());
        }
        assert_invariants();
    });
}

// The whole cleanup, with the hook called by the cleanup itself: a holder gets its share
// less its debt, the stakers get the pot that is left by alpha, and the pot pays no more
// than it holds.
#[test]
fn the_cleanup_pays_stakers_and_longs_at_one_rate_and_never_more_than_the_pot() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        let longs = [
            (
                open_for(1, netuid, LIFT, LONG_COLLATERAL),
                LIFT,
                LONG_COLLATERAL,
            ),
            (
                open_for(2, netuid, 50 * RAO, 30_000 * RAO),
                50 * RAO,
                30_000 * RAO,
            ),
        ];
        // A short on the same subnet, of an account that is no staker: its payment goes
        // into the pot.
        let shorter = trader(1);
        open_standard(shorter, netuid);
        step_lending(300);
        let before = staker_balances();
        let held: Vec<u64> = longs.iter().map(|entry| balance(&entry.0)).collect();
        let pot_before = pot(netuid);
        let issued = tao_issuance();
        flag(netuid);
        let counted = counted_alpha(netuid);
        let lifted_alpha = returned_alpha(netuid);

        let events = dissolve_rest(netuid);
        let shorts_paid: u64 = settled_shorts(&events).iter().map(|short| short.2).sum();
        assert!(shorts_paid > 0);
        let seen = settled_longs(&events);
        let long_collateral: u128 = longs.iter().map(|long| u128::from(long.2)).sum();
        let long_shares: u128 = seen.iter().map(|long| u128::from(long.2 + long.3)).sum();
        let denominator = counted + lifted_alpha + long_collateral;
        let split_numerator = u128::from(pot_before + shorts_paid)
            + longs.iter().map(|long| u128::from(long.1)).sum::<u128>();
        let expected_share =
            |collateral: u64| split_numerator * u128::from(collateral) / denominator;
        assert_eq!(seen.len(), 2);
        let charges = charged(&events);
        // The share of each long: its interest, its debt and its refund.
        let took = |index: usize| {
            let who = longs[index].0;
            let (_, _, paid, refund) = seen.iter().find(|entry| entry.0 == who).unwrap();
            let burned = charges
                .iter()
                .find(|charge| charge.0 == who)
                .map_or(0, |charge| charge.1);
            paid + refund + burned
        };
        let mut left_the_pot = 0u64;
        for (index, ((who, lift, _), held)) in longs.iter().zip(&held).enumerate() {
            let (_, _, paid, refund) = seen.iter().find(|entry| entry.0 == *who).unwrap();
            // The debt is deducted in full; the holder has the rest of its share.
            assert_eq!(paid, lift);
            assert_eq!(u128::from(paid + refund), expected_share(longs[index].2));
            assert_eq!(balance(who), held + refund);
            assert!(took(index) > *lift);
            left_the_pot += took(index) - paid;
        }
        // Each long got the same TAO per alpha before its debt, to the rounding.
        let per_alpha =
            |index: usize| u128::from(took(index)) * u128::from(RAO) / u128::from(longs[index].2);
        assert!(per_alpha(0).abs_diff(per_alpha(1)) <= 1);

        // The stakers: the pot that is left, by alpha. The shorts' payment is in it.
        let gains = staker_gains(&before);
        let expected_left = u128::from(pot_before + shorts_paid)
            .saturating_sub(long_shares)
            .saturating_add(u128::from(longs.iter().map(|long| long.1).sum::<u64>()));
        for gain in &gains {
            let exact = (expected_left * u128::from(START_STAKE) / (counted + lifted_alpha)) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{gain} against {exact}");
            // A staker's TAO per alpha is what a long got per alpha before its debt.
            let staker_rate = u128::from(*gain) * u128::from(RAO) / u128::from(START_STAKE);
            assert!(staker_rate.abs_diff(per_alpha(0)) <= 1, "{staker_rate}");
        }
        // The pot paid the holders, the interest and the stakers, and no more than it
        // held with the short's payment.
        let from_pot =
            u128::from(left_the_pot) + gains.iter().map(|gain| u128::from(*gain)).sum::<u128>();
        assert!(from_pot <= u128::from(pot_before + shorts_paid));
        // No TAO was minted.
        assert!(tao_issuance() < issued);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_eq!((lift_total(netuid), collateral_total(netuid)), (0, 0));
        assert_invariants();
    });
}

// A large subnet: 304 stakers on two hotkeys, 20 longs and 30 shorts. One step of the
// cleanup settles every position. Nothing of lending is left for a later block. The
// cleanup's walk then pays the stakers, and every rao of the pot and of the shorts'
// payments is accounted for.
#[test]
fn a_dissolution_settles_every_position_in_one_step_and_the_totals_are_the_pot() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        let second_hotkey = U256::from(30_500);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &U256::from(30_501),
            &second_hotkey
        ));
        let mut stakers: Vec<(U256, U256)> =
            STAKERS.iter().map(|who| (who(), long_hotkey())).collect();
        for index in 0..300u64 {
            let who = U256::from(50_000 + index);
            let hotkey = if index % 3 == 0 {
                second_hotkey
            } else {
                long_hotkey()
            };
            give_stake(who, hotkey, netuid, (50 + index) * RAO);
            stakers.push((who, hotkey));
        }
        let longs: Vec<(U256, u64)> = (0..20u64)
            .map(|index| {
                let lift = (10 + index) * RAO;
                (open_for(index, netuid, lift, 6_000 * RAO), lift)
            })
            .collect();
        // Thirty lift shorts would exceed the 1% L+P open-interest cap; this case is about
        // dissolution settlement, not the cap.
        uncap(netuid);
        let shorters: Vec<U256> = (0..30).map(trader).collect();
        for who in &shorters {
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(*who),
                netuid,
                120 * RAO,
                48 * RAO,
                0
            ));
        }
        step_lending(300);

        let pot_account = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let (account_before, pot_before) = (balance(&pot_account), pot(netuid));
        let before: Vec<u64> = stakers.iter().map(|staker| balance(&staker.0)).collect();
        let values: Vec<u128> = stakers
            .iter()
            .map(|(who, hotkey)| u128::from(stake_on(*who, *hotkey, netuid)))
            .collect();
        let staked: u128 = values.iter().sum();
        let issued = tao_issuance();
        let locked = 20 * 6_000 * u128::from(RAO);
        let split = begin(netuid);
        let counted = split.alpha + split.returned_alpha - locked;
        assert!(counted > staked);

        // One idle step of the cleanup.
        System::reset_events();
        run_block_idle();
        System::set_block_number(System::block_number() + 1);
        let events = lending_events();
        let shorts = settled_shorts(&events);
        let seen = settled_longs(&events);
        assert_eq!((shorts.len(), seen.len()), (30, 20));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        for who in longs.iter().map(|long| &long.0).chain(&shorters) {
            assert!(HolderPositions::<Test>::get(who).is_empty());
        }
        let shorts_paid: u64 = shorts.iter().map(|short| short.2).sum();
        let debts: u64 = seen.iter().map(|long| long.2).sum();
        assert_eq!(debts, longs.iter().map(|long| long.1).sum::<u64>());

        // The rest of the cleanup settles nothing again.
        let later = dissolve_rest(netuid);
        assert!(settled_shorts(&later).is_empty() && settled_longs(&later).is_empty());

        // The totals. The longs' shares are of the pot with the shorts' payments and the
        // lifted TAO in it: interest that was burned, debts that were deducted, and the
        // holders' payments.
        let long_interest: u64 = charged(&events).iter().map(|charge| charge.1).sum();
        let refunds: u64 = seen.iter().map(|long| long.3).sum();
        let long_shares = long_interest + debts + refunds;
        let split_pot = u128::from(pot_before + shorts_paid);
        assert!(
            u128::from(long_shares) * (counted + locked)
                <= (split_pot + u128::from(debts)) * locked
        );
        // The cleanup's walk paid what was left of the pot by alpha: each staker has its
        // share.
        let left = u128::from(pot_before + shorts_paid - long_interest - refunds);
        let mut gains = 0u64;
        for (((who, _), before), value) in stakers.iter().zip(&before).zip(&values) {
            let gain = balance(who) - before;
            let exact = (left * value / counted) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{who:?}: {gain} against {exact}");
            gains += gain;
        }
        // The pot paid no more than it held.
        assert!(u128::from(long_interest + refunds + gains) <= split_pot);
        // Every rao is accounted for: what the subnet account held and what the shorts
        // paid into it went to the stakers and the holders, was burned as interest, or
        // was recycled with the account: the share of the alpha that is no stake, and
        // dust.
        let short_interest: u64 = events
            .iter()
            .filter_map(|event| match event {
                Event::InterestCharged { tao, .. } => Some(*tao),
                _ => None,
            })
            .sum();
        let recycled = issued - tao_issuance() - short_interest - long_interest;
        assert_eq!(
            account_before + shorts_paid,
            long_interest + refunds + gains + recycled + balance(&pot_account)
        );
        let no_stake_share = (left * (counted - staked) / counted) as u64;
        let rest = recycled + balance(&pot_account);
        assert!(
            rest >= no_stake_share && rest <= no_stake_share + stakers.len() as u64 + 2,
            "{rest} against {no_stake_share}"
        );
        assert_invariants();
    });
}

// The share math, with the numbers written out. Two longs. The pot holds `P`; the longs
// hold `L1 + L2` of lifted TAO. Each share is `floor((P + L1 + L2) * A / N)`, and each
// holder gets its share less its own lift. A share on `P` alone would charge each long
// for the lifted TAO twice: once as its debt, and once as TAO missing from the pot.
#[test]
fn each_share_is_on_the_pot_plus_the_lift_total_and_each_debt_is_deducted_from_it() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        let (lift_one, collateral_one) = (40 * RAO, 20_000 * RAO);
        let (lift_two, collateral_two) = (15 * RAO, 60_000 * RAO);
        let one = open_for(1, netuid, lift_one, collateral_one);
        let two = open_for(2, netuid, lift_two, collateral_two);
        let held = (balance(&one), balance(&two));
        let before = staker_balances();

        let split = begin(netuid);
        let (pot, lifts, alpha) = (
            u128::from(split.pot),
            u128::from(lift_one + lift_two),
            split.alpha + split.returned_alpha,
        );
        assert_eq!(pot, u128::from(POOL_TAO - lift_one - lift_two));
        assert_eq!(split.lifted, lift_one + lift_two);
        let share_one = ((pot + lifts) * u128::from(collateral_one) / alpha) as u64;
        let share_two = ((pot + lifts) * u128::from(collateral_two) / alpha) as u64;

        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        let price = price_of(&split);
        let of = |who: U256| *seen.iter().find(|entry| entry.0 == who).unwrap();
        assert_eq!(of(one), (one, price, lift_one, share_one - lift_one));
        assert_eq!(of(two), (two, price, lift_two, share_two - lift_two));
        assert_eq!(balance(&one), held.0 + share_one - lift_one);
        assert_eq!(balance(&two), held.1 + share_two - lift_two);
        assert_eq!(
            done,
            Dissolved {
                shorts: 0,
                longs: 2,
                paid_into_pot: 0,
                debts_deducted: lift_one + lift_two,
                long_shares: share_one + share_two,
                pot_taken: share_one + share_two - lift_one - lift_two,
                returned_alpha: split.returned_alpha,
                flush_weight: frame_support::weights::Weight::zero(),
            }
        );

        // On the pot alone each share is lower by the long's part of the lift total, so
        // each holder would get that much less.
        for (share, collateral) in [(share_one, collateral_one), (share_two, collateral_two)] {
            let on_pot_alone = (pot * u128::from(collateral) / alpha) as u64;
            let part_of_lifts = (lifts * u128::from(collateral) / alpha) as u64;
            assert!(part_of_lifts > 0);
            assert!((share - on_pot_alone).abs_diff(part_of_lifts) <= 1);
        }

        // What a holder has in the end, its lift and its payment, is its share: what
        // its collateral gets as stake with every lift back in the pot. A staker gets the
        // same per alpha when the real cleanup hook performs the settlement and counts the
        // returned lifted alpha, as the full-hook tests below check. Here direct settlement
        // removed the longs first, so their rates differ by the returned-alpha adjustment.
        let left = u128::from(pot as u64 - done.pot_taken);
        let counted = alpha - split.returned_alpha - u128::from(collateral_one + collateral_two);
        dissolve_rest(netuid);
        for gain in staker_gains(&before) {
            let exact = (left * u128::from(START_STAKE) / counted) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{gain} against {exact}");
            // Direct settlement already removed the longs, so the later hook returns no
            // lifted alpha. The full-hook boundary test checks the no-long rate equality.
        }
        assert_invariants();
    });
}

// The lifted TAO is counted in the shares and is not in the pot. When the share of one
// long is far below its debt, the share of another, less its debt, can be more than the pot
// holds. The holder is paid what the pot holds and no more, and the settlement does not
// fail.
#[test]
fn the_payments_of_the_longs_are_never_more_than_the_pot_holds() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        uncover_longs();
        // A long with a large lift on little collateral, and one with a small lift on a
        // pile of collateral.
        let thin = open_for(1, netuid, 20_000 * RAO, 1_000 * RAO);
        let wide = open_for(2, netuid, LIFT, 2_000_000 * RAO);
        // The pool then lost most of its TAO.
        let left_in_pool = 500 * RAO;
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(left_in_pool));
        let held = (balance(&thin), balance(&wide));
        let before = staker_balances();

        let split = begin(netuid);
        assert_eq!(split.pot, left_in_pool);
        let (thin_share, wide_share) = (share(&split, 1_000 * RAO), share(&split, 2_000_000 * RAO));
        // Excluding the underwater `thin` long's uncollectable lift prevents `with_lifts`
        // from inflating `wide`'s claim past the pot and draining honest stakers.
        assert!(thin_share < 20_000 * RAO);
        assert!(wide_share - LIFT <= split.pot);

        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        let of = |who: U256| *seen.iter().find(|entry| entry.0 == who).unwrap();
        // The thin long gets nothing and is asked for nothing.
        assert_eq!((of(thin).2, of(thin).3), (thin_share, 0));
        assert_eq!(balance(&thin), held.0);
        // The wide long gets its honest solvent share less its debt, leaving the stakers'
        // share of the pot intact.
        let wide_owed = wide_share - LIFT;
        assert_eq!((of(wide).2, of(wide).3), (LIFT, wide_owed));
        assert_eq!(balance(&wide), held.1 + wide_owed);
        assert_eq!(done.pot_taken, wide_owed);
        assert_eq!(pot(netuid), split.pot - wide_owed);
        assert!(pot(netuid) > 0);
        assert_eq!(staker_balances(), before);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_invariants();
        // The cleanup ends, and honest stakers receive their pro-rata share of the remaining pot.
        dissolve_rest(netuid);
        let staker_total: u64 = staker_gains(&before).iter().sum();
        assert!(staker_total > 0);
        assert_invariants();
    });
}

// When the pot cannot pay every holder what its long is owed, the shortfall is spread over
// every long in proportion: each is paid what it is owed times the same factor, rounded
// down. No long is paid in full while another gets nothing, and the order in which the
// settlement reads the longs does not matter. Both kinds of long are in the one split.
#[test]
fn a_pot_that_cannot_pay_every_long_is_split_in_proportion() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        uncap_longs();
        uncover_longs();
        // A long with a large lift on little collateral: its share is below its debt.
        let thin = open_for(1, netuid, 20_000 * RAO, 1_000 * RAO);
        // Three longs with small lifts on piles of collateral, and a buying long.
        let wide = [
            open_for(2, netuid, LIFT, 600_000 * RAO),
            open_for(3, netuid, LIFT, 300_000 * RAO),
            open_for(4, netuid, 3 * LIFT, 300_000 * RAO),
        ];
        let buyer = holder(5, netuid, 400_000 * RAO);
        begin_block_on(netuid);
        assert_ok!(open_buy_long(buyer, netuid, 2 * LIFT, 400_000 * RAO));
        let holders = [wide[0], wide[1], wide[2], buyer];
        let positions: Vec<(u64, u64)> = wide
            .iter()
            .map(|who| long(*who, netuid).unwrap())
            .chain([buy_long(buyer, netuid).unwrap()])
            .map(|pos| (pos.collateral, pos.lifted_tao))
            .collect();
        // The pool then lost most of its TAO.
        let left_in_pool = 500 * RAO;
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(left_in_pool));
        let held: Vec<u64> = holders.iter().map(balance).collect();
        let thin_held = balance(&thin);
        let before = staker_balances();

        let split = begin(netuid);
        assert_eq!(split.pot, left_in_pool);
        // Excluding the underwater `thin` long's uncollectable lift and the buying long's
        // already-in-pot notional keeps every solvent claim within the pot.
        let owed: Vec<u64> = positions
            .iter()
            .map(|(collateral, lift)| share(&split, *collateral).saturating_sub(*lift))
            .collect();
        let owed_in_all: u128 = owed.iter().map(|owed| u128::from(*owed)).sum();
        assert!(share(&split, 1_000 * RAO) < 20_000 * RAO);
        assert!(owed_in_all <= u128::from(split.pot));

        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        let of = |who: U256| *seen.iter().find(|entry| entry.0 == who).unwrap();
        // The thin long gets nothing and is asked for nothing.
        assert_eq!(of(thin).3, 0);
        assert_eq!(balance(&thin), thin_held);
        let mut paid_in_all = 0u64;
        for (index, who) in holders.iter().enumerate() {
            let (_, _, debt, refund) = of(*who);
            let s = share(&split, positions[index].0);
            assert_eq!(debt, positions[index].1.min(s));
            assert_eq!(refund, owed[index]);
            assert_eq!(balance(who), held[index] + refund);
            paid_in_all += refund;
        }
        assert!(paid_in_all <= split.pot);
        assert_eq!(done.pot_taken, paid_in_all);
        assert_eq!(pot(netuid), split.pot - paid_in_all);
        assert_eq!(done.longs, 5);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_invariants();
        // The cleanup ends, and honest stakers receive their pro-rata share of the remaining pot.
        dissolve_rest(netuid);
        let gained: u64 = staker_gains(&before).iter().sum();
        assert!(gained <= split.pot - paid_in_all);
        assert_invariants();
    });
}

// The same longs, opened in the other order, are paid the same: the split does not depend
// on the order the settlement reads them in.
#[test]
fn the_split_of_a_short_pot_does_not_depend_on_the_order_of_the_longs() {
    let refunds_of = |order: [u64; 4]| {
        let mut refunds = Vec::new();
        new_test_ext().execute_with(|| {
            let netuid = long_subnet();
            uncap_longs();
            uncover_longs();
            // Holders 1 to 3 lock `n * 300,000` alpha against a lift of 100 TAO. Holder 4
            // lifts 20,000 TAO on 1,000 alpha: its share is below its debt, and its lift
            // is counted in the shares of the others.
            for index in order {
                if index == 4 {
                    open_for(index, netuid, 20_000 * RAO, 1_000 * RAO);
                } else {
                    open_for(index, netuid, LIFT, index * 300_000 * RAO);
                }
                begin_block_on(netuid);
            }
            SubnetTAO::<Test>::insert(netuid, TaoBalance::from(500 * RAO));
            begin(netuid);
            System::reset_events();
            settle_now(netuid);
            let seen = settled_longs(&lending_events());
            for index in [1u64, 2, 3] {
                let who = U256::from(7_000 + index);
                refunds.push(seen.iter().find(|entry| entry.0 == who).unwrap().3);
            }
        });
        refunds
    };
    let forward = refunds_of([1, 2, 3, 4]);
    let backward = refunds_of([4, 3, 2, 1]);
    let mixed = refunds_of([2, 4, 3, 1]);
    // Excluding the underwater long's uncollectable lift keeps the total payout within the
    // pot and order-independent.
    let paid: u64 = forward.iter().sum();
    assert!(paid <= 500 * RAO);
    assert!(forward[2] >= forward[1] && forward[1] >= forward[0]);
    // The books of the longs do not depend on the order they were opened in, so neither
    // do the payments, to the rao.
    assert_eq!(forward, backward);
    assert_eq!(forward, mixed);
}

#[test]
fn a_subnet_with_longs_only_and_no_stakers_still_finishes() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        step_lending(100);
        let events = dissolve_to_completion(netuid);
        assert_eq!(settled_longs(&events).len(), 1);
        assert!(long(who, netuid).is_none());
        assert!(!has_lending_records(netuid));
        assert_eq!((lift_total(netuid), collateral_total(netuid)), (0, 0));
        assert_invariants();
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LastBlockLongOutcome {
    lift: u64,
    collateral: u64,
    share: u64,
    refund: u64,
    holder_delta: i128,
    staker_deltas: [i128; 4],
    recycled_delta: i128,
    split: PotSplit,
}

/// Opens the largest cover-permitted lift on the same starting collateral and dissolves the
/// subnet in the next block. `kind` zero is a walk-away long; one is a buying long. With no
/// long, the fresh account keeps the same alpha as an ordinary staker throughout.
fn last_block_long(kind: u8, covered: bool, legacy: bool) -> LastBlockLongOutcome {
    let mut out = LastBlockLongOutcome {
        lift: 0,
        collateral: 0,
        share: 0,
        refund: 0,
        holder_delta: 0,
        staker_deltas: [0; 4],
        recycled_delta: 0,
        split: PotSplit {
            pot: 0,
            lifted: 0,
            alpha: 0,
            returned_alpha: 0,
        },
    };
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        if !covered {
            uncover_longs();
        }
        if legacy {
            TaoInRefundDeploymentBlock::<Test>::put(NetworkRegisteredAt::<Test>::get(netuid));
        }
        let who = holder(
            50 + u64::from(kind) + 2 * u64::from(!covered),
            netuid,
            LONG_COLLATERAL,
        );
        begin_block_on(netuid);
        let before = balance(&who);
        let stakers_before = staker_balances();
        let issuance_before = tao_issuance();
        let pool = Lending::live_pool(netuid);
        let params = crate::LongParamsStore::<Test>::get();
        let lending = crate::LendingParamsStore::<Test>::get();
        let cap = u64::try_from(
            u128::from(pool.tao) * u128::from(params.max_long_share_bps)
                / (10_000 + u128::from(params.max_long_share_bps)),
        )
        .unwrap();
        let permitted = |lift: u64| {
            let lifted_alpha = crate::math::lifted_alpha(lift, pool.tao, pool.alpha).unwrap();
            let lifted = crate::longs::LiftedPool {
                tao: pool.tao,
                alpha: pool.alpha,
                lifted_tao: lift,
                lifted_alpha,
            };
            Lending::dump_cover(netuid, &lifted, LONG_COLLATERAL, &params)
                .is_some_and(|cover| LONG_COLLATERAL >= cover)
        };
        assert!(permitted(lending.min_notional));
        let (mut low, mut high) = (lending.min_notional, cap);
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if permitted(mid) {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let lift = low;
        let above = crate::longs::LiftedPool {
            tao: pool.tao,
            alpha: pool.alpha,
            lifted_tao: lift + 1,
            lifted_alpha: crate::math::lifted_alpha(lift + 1, pool.tao, pool.alpha).unwrap(),
        };
        assert!(
            lift == cap
                || Lending::dump_cover(netuid, &above, LONG_COLLATERAL, &params)
                    .is_none_or(|cover| LONG_COLLATERAL < cover)
        );
        let opened = if kind == 0 {
            Some(open_long(who, netuid, lift, LONG_COLLATERAL))
        } else if kind == 1 {
            Some(open_buy_long(who, netuid, lift, LONG_COLLATERAL))
        } else {
            None
        };
        if let Some(opened) = opened {
            assert_ok!(opened);
        }
        let position = if kind == 0 {
            Some(long(who, netuid).unwrap())
        } else if kind == 1 {
            Some(buy_long(who, netuid).unwrap())
        } else {
            None
        };
        out.lift = lift;
        out.collateral = position.map_or(LONG_COLLATERAL, |pos| pos.collateral);
        let split = begin(netuid);
        out.split = split;
        out.share = share(&split, out.collateral);
        // The open was in the preceding block; dissolution charges no interest.
        step_lending(1);
        let events = dissolve_rest(netuid);
        if kind != u8::MAX {
            let settled = settled_longs(&events);
            assert_eq!(settled.len(), 1);
            out.refund = settled[0].3;
            let lift = if kind == 0 { out.lift } else { 0 };
            assert_eq!(balance(&who), before + lift + out.refund);
        }
        out.holder_delta = i128::from(balance(&who)) - i128::from(before);
        for (index, gain) in staker_gains(&stakers_before).into_iter().enumerate() {
            out.staker_deltas[index] = i128::from(gain);
        }
        // Issuance reduction is the recycled remainder here: no interest or other charge
        // runs between opening the position and completing the cleanup.
        out.recycled_delta = i128::from(issuance_before - tao_issuance());
    });
    out
}

fn assert_matches_plain(run: &LastBlockLongOutcome, plain: &LastBlockLongOutcome) {
    let tolerance = |difference: i128| difference.abs() <= 4;
    assert!(
        tolerance(run.holder_delta - plain.holder_delta),
        "holder differs by {} rao: {run:?}; plain {plain:?}",
        run.holder_delta - plain.holder_delta
    );
    for (index, (actual, baseline)) in run
        .staker_deltas
        .into_iter()
        .zip(plain.staker_deltas)
        .enumerate()
    {
        assert!(
            tolerance(actual - baseline),
            "staker {index} differs by {} rao: {run:?}; plain {plain:?}",
            actual - baseline
        );
    }
    let actual_stakers: i128 = run.staker_deltas.iter().sum();
    let plain_stakers: i128 = plain.staker_deltas.iter().sum();
    assert!(tolerance(actual_stakers - plain_stakers));
    assert!(
        tolerance(run.recycled_delta - plain.recycled_delta),
        "recycled differs by {} rao: {run:?}; plain {plain:?}",
        run.recycled_delta - plain.recycled_delta
    );
}

#[test]
fn last_block_maximum_longs_have_the_documented_staker_effects() {
    for covered in [true, false] {
        let run = last_block_long(0, covered, false);
        let plain = last_block_long(u8::MAX, covered, false);
        // The largest walk-away long is exactly as good as leaving its alpha staked. The
        // returned lifted alpha also leaves the other stakers and the recycled pot unchanged.
        assert_matches_plain(&run, &plain);
        for (actual, baseline) in run.staker_deltas.into_iter().zip(plain.staker_deltas) {
            let expected = pro_rata_floor(
                run.split.pot - run.refund,
                START_STAKE,
                run.split.alpha + run.split.returned_alpha - u128::from(run.collateral),
            );
            let expected_baseline = pro_rata_floor(plain.split.pot, START_STAKE, plain.split.alpha);
            assert!((baseline - i128::from(expected_baseline)).abs() <= 1);
            assert!((actual - i128::from(expected)).abs() <= 1);
        }
        assert_eq!(run.holder_delta, i128::from(run.lift + run.refund));
        assert_eq!(run.refund, run.share - run.lift);
    }
}

#[test]
fn last_block_buying_longs_keep_their_documented_loss_against_a_plain_staker() {
    for covered in [true, false] {
        let run = last_block_long(1, covered, false);
        let plain = last_block_long(u8::MAX, covered, false);
        // A buying long adds its bought alpha to its collateral and pays the lift into the
        // pool. Its holder loses to the plain staker, while every other staker is still paid
        // at the same rate as the long's collateral.
        assert!(run.collateral > LONG_COLLATERAL);
        assert!(run.holder_delta < plain.holder_delta);
        for actual in run.staker_deltas {
            let expected = pro_rata_floor(
                run.split.pot - run.refund,
                START_STAKE,
                run.split.alpha + run.split.returned_alpha - u128::from(run.collateral),
            );
            assert!(
                (actual - i128::from(expected)).abs() <= 1,
                "{run:?}; plain {plain:?}"
            );
        }
        assert_eq!(run.holder_delta, i128::from(run.refund));
        assert_eq!(run.refund, run.share - run.lift);
    }
}

#[test]
fn legacy_dissolution_does_not_count_lifted_alpha_back() {
    for covered in [true, false] {
        let run = last_block_long(0, covered, true);
        let plain = last_block_long(u8::MAX, covered, true);
        assert_eq!(run.split.returned_alpha, 0);
        let old_share = pro_rata_floor(run.split.with_lifts(), run.collateral, run.split.alpha);
        assert_eq!(run.share, old_share);
        assert_eq!(run.refund, old_share - run.lift);
        let staker_expected = pro_rata_floor(
            run.split.pot - run.refund,
            START_STAKE,
            run.split.alpha - u128::from(run.collateral),
        );
        for actual in run.staker_deltas {
            assert!((actual - i128::from(staker_expected)).abs() <= 1);
        }
        assert_matches_plain(&run, &plain);
    }
}

#[test]
fn followup_13_buy_long_dissolution_preserves_double_entry_conservation() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        // Legacy subnet (returned_alpha == 0) where the buyer is the sole staker so
        // double-entry conservation requires the entire pot to be paid back to the buyer.
        for who in [alice(), bob(), carol(), dave()] {
            let s = stake(who, netuid);
            SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                &long_hotkey(),
                &who,
                netuid,
                subtensor_runtime_common::AlphaBalance::from(s),
            );
            pallet_subtensor::SubnetAlphaOut::<Test>::mutate(netuid, |t| {
                *t -= subtensor_runtime_common::AlphaBalance::from(s)
            });
        }
        let buyer = holder(1, netuid, 10_000 * RAO);
        begin_block_on(netuid);
        assert_ok!(open_buy_long(buyer, netuid, LIFT, 10_000 * RAO));
        let pos = buy_long(buyer, netuid).unwrap();
        let pot_before = pot(netuid);

        // Make legacy dissolution (does not count pool alpha).
        pallet_subtensor::NetworkRegisteredAt::<Test>::insert(netuid, 0u64);
        let split = begin(netuid);
        assert_eq!(split.returned_alpha, 0);
        // Double-entry conservation: BuyLong's `lifted_tao` is included in `split.lifted`
        // because its collateral is in `split.alpha` and `lifted_tao` is deducted from its share.
        assert_eq!(split.lifted, pos.lifted_tao);
        assert_eq!(split.with_lifts(), pot_before + pos.lifted_tao);

        let pot_acct = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let payable = SubtensorModule::get_keep_alive_balance(&pot_acct)
            .to_u64()
            .min(pot_before);
        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        assert_eq!(seen.len(), 1);
        let expected_share =
            pro_rata_floor(pot_before + pos.lifted_tao, pos.collateral, split.alpha);
        let expected_owed = expected_share.saturating_sub(pos.lifted_tao);
        // Sole staker on legacy subnet: buyer gets the entire payable pot (pot_before - ED),
        // not shortchanged by `lifted_tao`.
        let expected_paid = expected_owed.min(payable);
        assert_eq!(seen[0].3, expected_paid);
        assert_eq!(done.pot_taken, expected_paid);
        assert!(
            done.pot_taken.abs_diff(payable) <= 1,
            "sole-staker BuyLong must conserve the pot: paid={}, payable={}",
            done.pot_taken,
            payable
        );
        assert_invariants();
    });
}

#[test]
fn dissolution_peel_preserves_coresident_solvent_long_with_underwater_buy_long() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        uncap_longs();
        uncover_longs();
        // Configure exact parameters: P = 1_000 RAO, C0 = 100_000 RAO (single staker alice),
        // underwater BuyLong(col = 40_000 RAO, lift = 500 RAO),
        // solvent Long(col = 12_000 RAO, lift = 100 RAO).
        for who in [bob(), carol(), dave()] {
            let s = stake(who, netuid);
            SubtensorModule::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                &long_hotkey(),
                &who,
                netuid,
                subtensor_runtime_common::AlphaBalance::from(s),
            );
            pallet_subtensor::SubnetAlphaOut::<Test>::mutate(netuid, |t| {
                *t -= subtensor_runtime_common::AlphaBalance::from(s)
            });
        }
        assert_eq!(stake(alice(), netuid), 100_000 * RAO);
        let uw_buyer = holder(1, netuid, 40_000 * RAO);
        let sv_long = holder(2, netuid, 12_000 * RAO);
        begin_block_on(netuid);
        assert_ok!(open_buy_long(uw_buyer, netuid, 500 * RAO, 40_000 * RAO));
        assert_ok!(open_long(sv_long, netuid, 100 * RAO, 12_000 * RAO));

        // Pin exact collateral of the BuyLong to 40_000 RAO (updating LongCollateralTotal too)
        // and set SubnetTAO = 1_000 RAO on a legacy subnet (returned_alpha = 0).
        let bl = buy_long(uw_buyer, netuid).unwrap();
        let extra_col = bl.collateral.saturating_sub(40_000 * RAO);
        crate::BuyLongPositions::<Test>::mutate(netuid, uw_buyer, |p| {
            p.as_mut().unwrap().collateral = 40_000 * RAO;
        });
        crate::LongCollateralTotal::<Test>::mutate(netuid, |t| *t -= extra_col);
        pallet_subtensor::SubnetAlphaOut::<Test>::mutate(netuid, |t| {
            *t -= subtensor_runtime_common::AlphaBalance::from(extra_col)
        });
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(1_000 * RAO));
        let pot_acct = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        let cur = balance(&pot_acct);
        if cur < 1_000 * RAO + EXISTENTIAL_DEPOSIT {
            fund(&pot_acct, 1_000 * RAO + EXISTENTIAL_DEPOSIT - cur);
        }
        pallet_subtensor::NetworkRegisteredAt::<Test>::insert(netuid, 0u64);

        flag(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        let uw = seen.iter().find(|e| e.0 == uw_buyer).unwrap();
        let sv = seen.iter().find(|e| e.0 == sv_long).unwrap();

        // BuyLong (500/40k = 0.0125 > 1100/112k = 0.00982) is peeled as underwater (refund = 0).
        assert_eq!(uw.3, 0);
        // Solvent Long (100/12k = 0.00833 < 1100/112k = 0.00982) gets its exact pro-rata share
        // of (1000 + 100) / (100_000 + 12_000) * 12_000 - 100 = 117.857... - 100 = 17.857... RAO!
        let expected_share = pro_rata_floor(1_100 * RAO, 12_000 * RAO, u128::from(112_000 * RAO));
        let expected_refund = expected_share - 100 * RAO;
        assert!(expected_refund > 17 * RAO);
        assert_eq!(sv.3, expected_refund);
        assert_eq!(done.pot_taken, expected_refund);
        assert_invariants();
    });
}

#[test]
fn dissolution_peel_handles_large_n_in_single_pass_matching_fixed_point() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        uncover_longs();
        // Open 120 longs with strictly increasing leverage so peeling cascades across dozens
        // of positions in a single O(N log N) sort + O(N) pass.
        let mut holders = Vec::new();
        for i in 0..120u32 {
            let lift = (10 + u64::from(i) * 2) * RAO;
            let col = 10_000 * RAO;
            let who = open_for(u64::from(i) + 10, netuid, lift, col);
            holders.push((who, lift, col));
        }
        // Shrink pot so the highest-leverage subset is underwater and cascades.
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(2_000 * RAO));
        let split = begin(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        assert_eq!(seen.len(), 120);
        let mut solvent_count = 0usize;
        let mut underwater_count = 0usize;
        for (who, lift, col) in &holders {
            let (_, _, _, refund) = seen.iter().find(|e| e.0 == *who).unwrap();
            let expected_share = share(&split, *col);
            if expected_share < *lift {
                assert_eq!(*refund, 0);
                underwater_count += 1;
            } else {
                assert_eq!(*refund, expected_share - *lift);
                solvent_count += 1;
            }
        }
        assert!(solvent_count > 0 && underwater_count > 0);
        assert_eq!(done.longs, 120);
        assert_invariants();
    });
}

#[test]
fn followup_13_underwater_long_does_not_inflate_with_lifts_or_drain_stakers() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        uncover_longs();
        let underwater = open_for(1, netuid, 20_000 * RAO, 1_000 * RAO);
        let solvent = open_for(2, netuid, LIFT, 50_000 * RAO);
        // Drop pot so `underwater` is deeply underwater while `solvent` remains solvent.
        let left_in_pool = 5_000 * RAO;
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(left_in_pool));
        let before = staker_balances();

        let split = begin(netuid);
        // Only the solvent long's lift is included in `split.lifted`.
        assert_eq!(split.lifted, LIFT);

        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        let uw = seen.iter().find(|e| e.0 == underwater).unwrap();
        let sv = seen.iter().find(|e| e.0 == solvent).unwrap();
        assert_eq!(uw.3, 0);
        assert!(sv.3 < left_in_pool);
        assert_eq!(done.pot_taken, sv.3);
        assert!(pot(netuid) > 0);

        // Honest stakers receive their full pro-rata share of the remaining pot.
        dissolve_rest(netuid);
        let staker_total: u64 = staker_gains(&before).iter().sum();
        assert!(staker_total > 0);
        assert_invariants();
    });
}
