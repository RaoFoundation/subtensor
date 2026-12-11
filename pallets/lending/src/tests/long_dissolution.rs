//! Longs at subnet dissolution (Karl / Jacob, 2026-12-10–11): each long sells enough of its
//! locked alpha to repay its lifted TAO against the frozen snapshot; the remaining equity
//! participates in a pro-rata split of the pot alone (`PotSplit::with_lifts` returns `pot`;
//! debt is not deducted from the refund — walk-away holders already keep `L`). Post-June
//! cleanups count capped pool-bound alpha as protocol; pre-June cleanups count none. The
//! settlement charges no interest. The one settlement call does all of it. The cleanup's
//! own staker walk then pays the pot.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_ok, traits::Currency};
use pallet_subtensor::{
    NetworkRegisteredAt, SubnetTAO, TaoInRefundDeploymentBlock, TotalHotkeyAlpha,
};
use sp_core::U256;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    BuyLongPositions, Event, HolderPositions, LongInterestAlphaSold, LongPositions,
    ShortSettleAlpha, ShortSettlePrice, SyntheticOutstanding, TotalPositions, WeightInfo,
    dissolution::{Dissolved, PotSplit},
    math::{mul_div_floor, pot_price, pro_rata_floor, settle_long_alpha_for_debt, value_floor},
    types::LongPosition,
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

/// Alpha reported by `LongAlphaSqueezeBurned` events.
fn long_squeezed(events: &[Event<Test>]) -> Vec<u64> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::LongAlphaSqueezeBurned { alpha, .. } => Some(*alpha),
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

/// Frozen snapshot used for long dissolution legs.
fn settle_snapshot(netuid: NetUid) -> (U64F64, u64) {
    let price =
        ShortSettlePrice::<Test>::get(netuid).unwrap_or_else(|| Lending::spot_price(netuid));
    let alpha = ShortSettleAlpha::<Test>::get(netuid)
        .unwrap_or_else(|| pallet_subtensor::SubnetAlphaIn::<Test>::get(netuid).to_u64());
    (price, alpha)
}

/// Karl legs for one long: `(alpha_for_debt, equity, pool_bound)`.
fn karl_legs(pos: &LongPosition<U256, u64>, price: U64F64, alpha: u64) -> (u64, u64, u64) {
    let needed = settle_long_alpha_for_debt(pos.lifted_tao, price, alpha).unwrap_or(u64::MAX);
    let alpha_for_debt = needed.min(pos.collateral);
    let equity = pos.collateral.saturating_sub(alpha_for_debt);
    let pool_bound = pos.lifted_alpha.saturating_add(alpha_for_debt);
    (alpha_for_debt, equity, pool_bound)
}

/// Protocol-owned alpha after the excess cap, plus unabsorbed interest excess.
/// Returns `(kept_for_count, excess, unabsorbed)`. Pre-June kept and unabsorbed are 0;
/// excess still mirrors the squeeze event.
fn karl_protocol(
    lifted_alpha: u64,
    pool_bound: u64,
    already: u64,
    counts_pool: bool,
) -> (u64, u64, u64) {
    let total = already.saturating_add(pool_bound);
    let excess = total.saturating_sub(lifted_alpha);
    let kept = pool_bound.saturating_sub(excess.min(pool_bound));
    let unabsorbed = already.saturating_sub(lifted_alpha);
    (
        if counts_pool { kept } else { 0 },
        excess,
        if counts_pool { unabsorbed } else { 0 },
    )
}

/// Expected pot split for the subnet's open longs of both kinds.
fn expected_split(netuid: NetUid) -> PotSplit {
    let (price, alpha) = settle_snapshot(netuid);
    let counts_pool = SubtensorModule::dissolution_counts_pool_alpha(netuid);
    let mut equity_total = 0u128;
    let mut protocol_total = 0u128;
    let mut unabsorbed_total = 0u128;
    for (side, who, pos) in LongPositions::<Test>::iter_prefix(netuid)
        .map(|(who, pos)| (Side::Long, who, pos))
        .chain(
            BuyLongPositions::<Test>::iter_prefix(netuid)
                .map(|(who, pos)| (Side::BuyLong, who, pos)),
        )
    {
        let (_alpha_for_debt, equity, pool_bound) = karl_legs(&pos, price, alpha);
        let already = LongInterestAlphaSold::<Test>::get((netuid, side, who));
        let (protocol, _, unabsorbed) =
            karl_protocol(pos.lifted_alpha, pool_bound, already, counts_pool);
        equity_total += u128::from(equity);
        protocol_total += u128::from(protocol);
        unabsorbed_total += u128::from(unabsorbed);
    }
    PotSplit {
        pot: pot(netuid),
        lifted: lift_total(netuid),
        alpha: counted_alpha(netuid) + equity_total - unabsorbed_total,
        returned_alpha: protocol_total,
    }
}

/// Flags `netuid` and returns the Karl split its longs are settled on when no short pays
/// into the pot.
fn begin(netuid: NetUid) -> PotSplit {
    flag(netuid);
    expected_split(netuid)
}

/// The equity share under `split`.
fn share(split: &PotSplit, equity: u64) -> u64 {
    pro_rata_floor(
        split.with_lifts(),
        equity,
        split.alpha + split.returned_alpha,
    )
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
        let pos = long(who, netuid).unwrap();
        // The moving price is far above what a share of the pot pays per alpha: it has no
        // part in the settlement of a long.
        set_moving(netuid, 5.0);

        let split = begin(netuid);
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let (alpha_for_debt, equity, _) = karl_legs(&pos, price_snap, alpha_snap);
        assert!(alpha_for_debt > 0 && equity < LONG_COLLATERAL);
        // The alpha the pot is split over: the four stakers, the pool's own alpha, and the
        // long's remaining equity.
        let staked = u128::from(TotalHotkeyAlpha::<Test>::get(long_hotkey(), netuid).to_u64());
        assert_eq!(staked, 4 * u128::from(START_STAKE));
        assert!(split.alpha > staked + u128::from(equity));
        // Shares are on the pot alone: lifted TAO is not counted in.
        assert_eq!((split.pot, split.lifted), (POOL_TAO - LIFT, LIFT));
        assert_eq!(split.with_lifts(), split.pot);
        let own = share(&split, equity);
        assert_eq!(
            u128::from(own),
            u128::from(split.pot) * u128::from(equity) / (split.alpha + split.returned_alpha)
        );
        assert!(own < value_floor(LONG_COLLATERAL, moving(netuid)) / 10);
        assert!(interest_at(LIFT, 2_000, 700) > 0);
        let stakers_before = staker_balances();

        System::reset_events();
        let done = settle_now(netuid);
        let events = lending_events();
        let price = price_of(&split);
        // The settlement charges no interest: nothing is burned as interest. The Karl
        // excess of pool-bound alpha over the lift is reported (and excluded from the
        // split) as a squeeze event.
        assert!(charged(&events).is_empty());
        assert_eq!(long_squeezed(&events), vec![alpha_for_debt]);
        assert_eq!(pool_alpha(netuid), pool_alpha_before);
        assert_eq!(tao_issuance(), issued.0);
        assert_eq!(alpha_issuance(netuid), issued.1);
        // The holder keeps the lifted TAO it already holds; the pot pays the equity share.
        assert_eq!(settled_longs(&events), vec![(who, price, LIFT, own)]);
        assert_eq!(balance(&who), held + own);
        assert_eq!(
            done,
            Dissolved {
                shorts: 0,
                longs: 1,
                paid_into_pot: 0,
                debts_deducted: LIFT,
                long_shares: own,
                pot_taken: own,
                returned_alpha: split.returned_alpha,
                unabsorbed_alpha: 0,
            }
        );
        assert_eq!(pot(netuid), split.pot - own);
        assert_eq!(staker_balances(), stakers_before);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_eq!(scheduled_charges(), 0);
        assert_eq!(scheduled_ends(), 0);
        assert!(HolderPositions::<Test>::get(who).is_empty());
        assert_invariants();

        let left = u128::from(pot(netuid));
        let counted = split.alpha - u128::from(equity);
        dissolve_rest(netuid);
        assert_eq!(balance(&who), held + own);
        for gain in staker_gains(&stakers_before) {
            let exact = (left * u128::from(START_STAKE) / counted) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{gain} against {exact}");
        }
        assert_invariants();
    });
}

// A long with a pile of collateral and a small lift gets, for its equity, the share
// staked alpha gets, and no more: it cannot take the pot ahead of the stakers.
#[test]
fn a_long_with_large_collateral_and_a_small_lift_takes_no_more_than_its_share() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        let collateral = 400_000 * RAO;
        let who = open_for(1, netuid, LIFT, collateral);
        set_moving(netuid, 0.25);
        assert!(value_floor(collateral, moving(netuid)) > 2 * pot(netuid) - 2 * LIFT);
        let before = staker_balances();
        let held = balance(&who);
        let pot_before = pot(netuid);
        let pos = long(who, netuid).unwrap();

        let split = begin(netuid);
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let (_alpha_for_debt, equity, _) = karl_legs(&pos, price_snap, alpha_snap);
        let counted = split.alpha - u128::from(equity);
        let own = share(&split, equity);
        let exact = u128::from(split.with_lifts()) * u128::from(equity);
        let denominator = split.alpha + split.returned_alpha;
        assert!(exact >= u128::from(own) * denominator);
        assert!(exact - u128::from(own) * denominator < denominator);
        assert!(own < pot_before / 3);

        System::reset_events();
        settle_now(netuid);
        let (_, _, paid, refund) = settled_longs(&lending_events())[0];
        assert_eq!(paid, LIFT);
        assert_eq!(refund, own);
        assert_eq!(balance(&who), held + refund);

        let left = pot(netuid);
        assert_eq!(left, split.pot - own);
        let stakers_side = u128::from(left) * u128::from(equity);
        let long_side = u128::from(own) * (counted + split.returned_alpha);
        assert!(stakers_side >= long_side && stakers_side - long_side < denominator);

        dissolve_rest(netuid);
        let mut paid_out = u128::from(refund);
        for (who, before) in STAKERS.iter().zip(&before) {
            let gain = u128::from(balance(&who()) - before);
            let pot_share = u128::from(left) * u128::from(START_STAKE) / counted;
            assert!(gain.abs_diff(pot_share) <= 4, "{gain} against {pot_share}");
            paid_out += gain;
        }
        assert!(paid_out <= u128::from(pot_before));
        let staker_gain = u128::from(balance(&alice()) - before[0]);
        assert!(
            u128::from(refund) * u128::from(START_STAKE) <= (staker_gain + 4) * u128::from(equity)
        );
        assert_invariants();
    });
}

#[test]
fn a_long_whose_share_is_below_its_debt_gets_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // Tiny collateral relative to the lift: the simulated sale consumes all of it,
        // equity is zero, and the holder keeps walk-away L with no pot payout.
        uncover_longs();
        let who = open_for(1, netuid, LIFT, 500 * RAO);
        let held = balance(&who);
        let before = staker_balances();
        let pos = long(who, netuid).unwrap();
        let split = begin(netuid);
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let (alpha_for_debt, equity, _) = karl_legs(&pos, price_snap, alpha_snap);
        assert_eq!(alpha_for_debt, pos.collateral);
        assert_eq!(equity, 0);
        assert_eq!(share(&split, equity), 0);

        System::reset_events();
        let done = settle_now(netuid);
        let price = price_of(&split);
        assert_eq!(
            settled_longs(&lending_events()),
            vec![(who, price, LIFT, 0)]
        );
        assert_eq!(balance(&who), held);
        assert_eq!(
            (done.debts_deducted, done.long_shares, done.pot_taken),
            (LIFT, 0, 0)
        );
        assert_eq!(pot(netuid), split.pot);
        assert_eq!(staker_balances(), before);
        assert_invariants();
        dissolve_rest(netuid);
        assert_eq!(balance(&who), held);
    });
}

// Decision of 2026-12-03: the settlement charges no interest at all. Karl sizes the debt
// sale on the frozen snapshot; with almost no collateral left, equity is zero.
#[test]
fn the_settlement_charges_a_long_no_interest_whatever_its_rate() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        step_lending(700);
        set_long_collateral(netuid, who, 1_000_000);
        assert_eq!(
            Lending::long_position_view(&who, netuid).unwrap().rate_bps,
            20_000
        );
        assert!(interest_at(LIFT, 20_000, 700) > 0);
        let held = balance(&who);
        let issued = tao_issuance();
        let pos = long(who, netuid).unwrap();
        let split = begin(netuid);
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let (_alpha_for_debt, equity, _) = karl_legs(&pos, price_snap, alpha_snap);
        assert_eq!(equity, 0);

        System::reset_events();
        let done = settle_now(netuid);
        let events = lending_events();
        assert!(charged(&events).is_empty());
        assert_eq!(tao_issuance(), issued);
        assert_eq!(
            settled_longs(&events),
            vec![(who, price_of(&split), LIFT, 0)]
        );
        assert_eq!(balance(&who), held);
        assert_eq!(
            (done.debts_deducted, done.long_shares, done.pot_taken),
            (LIFT, 0, 0)
        );
        assert_eq!(pot(netuid), split.pot);
        assert_eq!(collateral_total(netuid), 0);
        assert_invariants();
    });
}

// Shorts and longs of one subnet: the one call settles the shorts first, at the moving
// price, and puts what they pay into the pot. It then settles every long on one Karl split
// of that pot. The stakers are not paid here: the cleanup's walk pays the pot.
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
        let positions: Vec<_> = longs
            .iter()
            .map(|(who, _, _)| long(*who, netuid).unwrap())
            .collect();
        let PotSplit {
            alpha: alpha_before_shorts,
            returned_alpha,
            ..
        } = begin(netuid);

        System::reset_events();
        let done = settle_now(netuid);
        let events = lending_events();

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
        // Karl burns restoration above `L + P` from the pot; the event's `paid` is the net
        // that remains for the distribution.
        let short_burned: u64 = events
            .iter()
            .filter_map(|event| match event {
                Event::ShortSqueezeBurned { tao, .. } => Some(*tao),
                _ => None,
            })
            .sum();
        assert_eq!(from_shorts + short_burned, 3 * own_buy_back);
        let first_long = events
            .iter()
            .position(|event| matches!(event, Event::LongSettledOnDissolution { .. }))
            .unwrap();
        let last_short = events
            .iter()
            .rposition(|event| matches!(event, Event::ShortSettledOnDissolution { .. }))
            .unwrap();
        assert!(last_short < first_long);

        let equities: Vec<u64> = positions
            .iter()
            .map(|pos| karl_legs(pos, frozen, averaged_alpha).1)
            .collect();
        // `begin` flagged before the shorts paid; only the pot grows by what they paid.
        let split = PotSplit {
            pot: pot_before + from_shorts,
            lifted: longs.iter().map(|entry| entry.1).sum(),
            alpha: alpha_before_shorts,
            returned_alpha,
        };
        let seen = settled_longs(&events);
        assert_eq!(seen.len(), 4);
        let price = price_of(&split);
        let mut shares = 0u64;
        for (index, (who, lift, _)) in longs.iter().enumerate() {
            let own = share(&split, equities[index]);
            shares += own;
            let (_, at, paid, refund) = seen.iter().find(|entry| entry.0 == *who).unwrap();
            assert_eq!(*at, price);
            assert_eq!(*paid, *lift);
            assert_eq!(*refund, own);
        }
        let debts: u64 = seen.iter().map(|entry| entry.2).sum();
        assert_eq!(debts, longs.iter().map(|entry| entry.1).sum::<u64>());
        let refunds: u64 = seen.iter().map(|entry| entry.3).sum();
        let locked_equity: u64 = equities.iter().sum();
        assert!(
            u128::from(shares) * (split.alpha + split.returned_alpha)
                <= u128::from(split.with_lifts()) * u128::from(locked_equity)
        );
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
                unabsorbed_alpha: 0,
            }
        );
        assert_eq!(pot(netuid), pot_before + from_shorts - refunds);
        assert_eq!(staker_balances(), before);
        let db = <Test as frame_system::Config>::DbWeight::get();
        assert_eq!(
            Lending::dissolution_weight(&done),
            db.reads_writes(6, 9)
                .saturating_add(<() as WeightInfo>::settle_on_dissolution(3))
                .saturating_add(<() as WeightInfo>::settle_longs_on_dissolution(4))
        );

        System::reset_events();
        assert_eq!(settle_now(netuid), Dissolved::default());
        assert!(lending_events().is_empty());
        assert_eq!(pot(netuid), pot_before + from_shorts - refunds);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_invariants();

        let left = u128::from(pot(netuid));
        let counted = split.alpha - u128::from(locked_equity);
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
        let positions: Vec<_> = holders
            .iter()
            .map(|who| long(*who, netuid).unwrap())
            .collect();
        let split = begin(netuid);
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let equities: Vec<u64> = positions
            .iter()
            .map(|pos| karl_legs(pos, price_snap, alpha_snap).1)
            .collect();
        System::reset_events();
        settle_now(netuid);
        let events = lending_events();
        assert!(charged(&events).is_empty());
        assert_eq!(tao_issuance(), issued);
        let seen = settled_longs(&events);
        assert_eq!(seen.len(), 3);
        for (index, (who, held)) in holders.iter().zip(&held).enumerate() {
            let own = share(&split, equities[index]);
            let (_, _, paid, refund) = seen.iter().find(|entry| entry.0 == *who).unwrap();
            assert_eq!((*paid, *refund), (LIFT, own));
            assert_eq!(balance(who), held + own);
            assert!(long(*who, netuid).is_none());
        }
        assert_invariants();
    });
}

// The whole cleanup, with the hook called by the cleanup itself: a holder gets its equity
// share, keeps walk-away L, the stakers get the pot that is left by alpha, and the pot
// pays no more than it holds.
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
        let shorter = trader(1);
        open_standard(shorter, netuid);
        step_lending(300);
        let before = staker_balances();
        let held: Vec<u64> = longs.iter().map(|entry| balance(&entry.0)).collect();
        let pot_before = pot(netuid);
        let issued = tao_issuance();
        let positions: Vec<_> = longs
            .iter()
            .map(|(who, _, _)| long(*who, netuid).unwrap())
            .collect();
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let equities: Vec<u64> = positions
            .iter()
            .map(|pos| karl_legs(pos, price_snap, alpha_snap).1)
            .collect();
        let protocols: Vec<u64> = positions
            .iter()
            .map(|pos| {
                let (_, _, pool_bound) = karl_legs(pos, price_snap, alpha_snap);
                karl_protocol(pos.lifted_alpha, pool_bound, 0, true).0
            })
            .collect();
        let equity_total: u128 = equities.iter().map(|e| u128::from(*e)).sum();
        let protocol_total: u128 = protocols.iter().map(|p| u128::from(*p)).sum();
        flag(netuid);
        let counted = counted_alpha(netuid);

        let events = dissolve_rest(netuid);
        let shorts_paid: u64 = settled_shorts(&events).iter().map(|short| short.2).sum();
        assert!(shorts_paid > 0);
        let seen = settled_longs(&events);
        let split_pot = u128::from(pot_before + shorts_paid);
        let denominator = counted + equity_total + protocol_total;
        let expected_share = |equity: u64| split_pot * u128::from(equity) / denominator;
        assert_eq!(seen.len(), 2);
        assert!(charged(&events).is_empty());
        let mut left_the_pot = 0u64;
        for (index, ((who, lift, _), held)) in longs.iter().zip(&held).enumerate() {
            let (_, _, paid, refund) = seen.iter().find(|entry| entry.0 == *who).unwrap();
            assert_eq!(paid, lift);
            assert_eq!(u128::from(*refund), expected_share(equities[index]));
            assert_eq!(balance(who), held + refund);
            left_the_pot += refund;
        }
        let per_alpha = |index: usize| {
            u128::from(seen[index].3) * u128::from(RAO) / u128::from(equities[index])
        };
        // Match events to holders by who, not by order.
        let refund_of = |who: U256| seen.iter().find(|entry| entry.0 == who).unwrap().3;
        let per = |index: usize| {
            u128::from(refund_of(longs[index].0)) * u128::from(RAO) / u128::from(equities[index])
        };
        assert!(per(0).abs_diff(per(1)) <= 1);
        let _ = per_alpha;

        let gains = staker_gains(&before);
        let expected_left = split_pot.saturating_sub(u128::from(left_the_pot));
        for gain in &gains {
            let exact =
                (expected_left * u128::from(START_STAKE) / (counted + protocol_total)) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{gain} against {exact}");
            let staker_rate = u128::from(*gain) * u128::from(RAO) / u128::from(START_STAKE);
            assert!(staker_rate.abs_diff(per(0)) <= 1, "{staker_rate}");
        }
        let from_pot =
            u128::from(left_the_pot) + gains.iter().map(|gain| u128::from(*gain)).sum::<u128>();
        assert!(from_pot <= split_pot);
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
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let equities: Vec<u64> = longs
            .iter()
            .map(|(who, _)| karl_legs(&long(*who, netuid).unwrap(), price_snap, alpha_snap).1)
            .collect();
        let equity_total: u128 = equities.iter().map(|e| u128::from(*e)).sum();
        let split = begin(netuid);
        let counted = split.alpha + split.returned_alpha - equity_total;
        assert!(counted > staked);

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

        let later = dissolve_rest(netuid);
        assert!(settled_shorts(&later).is_empty() && settled_longs(&later).is_empty());

        assert!(charged(&events).is_empty());
        let refunds: u64 = seen.iter().map(|long| long.3).sum();
        let long_shares = refunds;
        let split_pot = u128::from(pot_before + shorts_paid);
        assert!(u128::from(long_shares) * (counted + equity_total) <= split_pot * equity_total);
        let left = u128::from(pot_before + shorts_paid - refunds);
        let mut gains = 0u64;
        for (((who, _), before), value) in stakers.iter().zip(&before).zip(&values) {
            let gain = balance(who) - before;
            let exact = (left * value / counted) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{who:?}: {gain} against {exact}");
            gains += gain;
        }
        assert!(u128::from(refunds + gains) <= split_pot);
        let short_interest: u64 = events
            .iter()
            .filter_map(|event| match event {
                Event::InterestCharged { tao, .. } => Some(*tao),
                _ => None,
            })
            .sum();
        let short_squeezed: u64 = events
            .iter()
            .filter_map(|event| match event {
                Event::ShortSqueezeBurned { tao, .. } => Some(*tao),
                _ => None,
            })
            .sum();
        // Issuance also fell by the short squeeze burns; those rao left the account during
        // settlement and are not in the pot the cleanup split.
        let recycled = issued - tao_issuance() - short_interest - short_squeezed;
        assert_eq!(
            account_before + shorts_paid,
            refunds + gains + recycled + balance(&pot_account)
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

// The share math, with the numbers written out. Two longs. The pot holds `P`. Each share
// is `floor(P * equity / N)` on the pot alone; each holder keeps its walk-away lift and is
// paid its equity share from the pot.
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
        let pos_one = long(one, netuid).unwrap();
        let pos_two = long(two, netuid).unwrap();

        let split = begin(netuid);
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let equity_one = karl_legs(&pos_one, price_snap, alpha_snap).1;
        let equity_two = karl_legs(&pos_two, price_snap, alpha_snap).1;
        let (pot_v, alpha) = (u128::from(split.pot), split.alpha + split.returned_alpha);
        assert_eq!(pot_v, u128::from(POOL_TAO - lift_one - lift_two));
        assert_eq!(split.lifted, lift_one + lift_two);
        assert_eq!(split.with_lifts(), split.pot);
        let share_one = (pot_v * u128::from(equity_one) / alpha) as u64;
        let share_two = (pot_v * u128::from(equity_two) / alpha) as u64;

        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        let price = price_of(&split);
        let of = |who: U256| *seen.iter().find(|entry| entry.0 == who).unwrap();
        assert_eq!(of(one), (one, price, lift_one, share_one));
        assert_eq!(of(two), (two, price, lift_two, share_two));
        assert_eq!(balance(&one), held.0 + share_one);
        assert_eq!(balance(&two), held.1 + share_two);
        assert_eq!(
            done,
            Dissolved {
                shorts: 0,
                longs: 2,
                paid_into_pot: 0,
                debts_deducted: lift_one + lift_two,
                long_shares: share_one + share_two,
                pot_taken: share_one + share_two,
                returned_alpha: split.returned_alpha,
                unabsorbed_alpha: 0,
            }
        );

        // On the pot alone (Karl), a share of full collateral would be larger than the
        // equity share by the debt-alpha's part of the pot.
        for (share, equity, collateral) in [
            (share_one, equity_one, collateral_one),
            (share_two, equity_two, collateral_two),
        ] {
            let on_full = (pot_v * u128::from(collateral) / alpha) as u64;
            assert!(on_full >= share);
            let debt_alpha = collateral - equity;
            let part_of_debt = (pot_v * u128::from(debt_alpha) / alpha) as u64;
            assert!((on_full - share).abs_diff(part_of_debt) <= 1);
        }

        let left = u128::from(split.pot - done.pot_taken);
        let counted = alpha - split.returned_alpha - u128::from(equity_one + equity_two);
        dissolve_rest(netuid);
        for gain in staker_gains(&before) {
            let exact = (left * u128::from(START_STAKE) / counted) as u64;
            assert!(gain.abs_diff(exact) <= 2, "{gain} against {exact}");
        }
        assert_invariants();
    });
}

// Equity shares of the pot never pay more than the pot holds. A thin long whose collateral
// is all consumed by the debt sale gets nothing from the pot; a wide long is paid its
// equity share, capped by what the pot can pay.
#[test]
fn the_payments_of_the_longs_are_never_more_than_the_pot_holds() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        uncover_longs();
        let thin = open_for(1, netuid, 20_000 * RAO, 1_000 * RAO);
        let wide = open_for(2, netuid, LIFT, 2_000_000 * RAO);
        let left_in_pool = 500 * RAO;
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(left_in_pool));
        let held = (balance(&thin), balance(&wide));
        let before = staker_balances();
        let thin_pos = long(thin, netuid).unwrap();
        let wide_pos = long(wide, netuid).unwrap();

        let split = begin(netuid);
        assert_eq!(split.pot, left_in_pool);
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        let thin_equity = karl_legs(&thin_pos, price_snap, alpha_snap).1;
        let wide_equity = karl_legs(&wide_pos, price_snap, alpha_snap).1;
        assert_eq!(thin_equity, 0);
        let wide_share = share(&split, wide_equity);
        assert!(wide_share > 0);
        assert!(wide_share <= split.pot);

        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        let of = |who: U256| *seen.iter().find(|entry| entry.0 == who).unwrap();
        assert_eq!((of(thin).2, of(thin).3), (20_000 * RAO, 0));
        assert_eq!(balance(&thin), held.0);
        assert_eq!((of(wide).2, of(wide).3), (LIFT, wide_share));
        assert_eq!(balance(&wide), held.1 + wide_share);
        assert_eq!(done.pot_taken, wide_share);
        assert_eq!(pot(netuid), split.pot - wide_share);
        assert_eq!(staker_balances(), before);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_invariants();
        dissolve_rest(netuid);
        assert_invariants();
    });
}

// When the subnet account cannot pay every equity share in full (keep-alive headroom), the
// shortfall is spread over every long in proportion. Both kinds of long are in the one
// split. A thin long with no equity gets nothing.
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
        let thin = open_for(1, netuid, 20_000 * RAO, 1_000 * RAO);
        // Same small lift on each wide long so the frozen pool can still raise L for every
        // one; collateral sizes alone drive the equity weights.
        let wide = [
            open_for(2, netuid, LIFT, 600_000 * RAO),
            open_for(3, netuid, LIFT, 300_000 * RAO),
            open_for(4, netuid, LIFT, 150_000 * RAO),
        ];
        let buyer = holder(5, netuid, 400_000 * RAO);
        begin_block_on(netuid);
        assert_ok!(open_buy_long(buyer, netuid, LIFT, 400_000 * RAO));
        let holders = [wide[0], wide[1], wide[2], buyer];
        let positions: Vec<_> = wide
            .iter()
            .map(|who| long(*who, netuid).unwrap())
            .chain([buy_long(buyer, netuid).unwrap()])
            .collect();
        // Shrink the subnet account so keep-alive leaves less than the equity shares.
        let left_in_pool = 500 * RAO;
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(left_in_pool));
        let pot_account = SubtensorModule::get_subnet_account_id(netuid).unwrap();
        // Leave only a thin payable slice above existential deposit so equity shares must
        // scale. SubnetTAO stays at `left_in_pool`; the account holds less than the shares.
        let payable_target = 50 * RAO;
        let fund_to = EXISTENTIAL_DEPOSIT + payable_target;
        let current = balance(&pot_account);
        assert!(current > fund_to);
        <Balances as Currency<U256>>::make_free_balance_be(&pot_account, fund_to.into());
        let held: Vec<u64> = holders.iter().map(balance).collect();
        let thin_held = balance(&thin);

        let split = begin(netuid);
        assert_eq!(split.pot, left_in_pool);
        let (price_snap, alpha_snap) = settle_snapshot(netuid);
        assert_eq!(
            karl_legs(&long(thin, netuid).unwrap(), price_snap, alpha_snap).1,
            0
        );
        let equities: Vec<u64> = positions
            .iter()
            .map(|pos| karl_legs(pos, price_snap, alpha_snap).1)
            .collect();
        let owed: Vec<u64> = equities
            .iter()
            .map(|equity| share(&split, *equity))
            .collect();
        let owed_in_all: u128 = owed.iter().map(|owed| u128::from(*owed)).sum();
        let payable = pallet_subtensor::Pallet::<Test>::get_keep_alive_balance(&pot_account)
            .to_u64()
            .min(split.pot);
        assert_eq!(payable, payable_target);
        assert!(
            owed_in_all > u128::from(payable),
            "{owed_in_all} vs {payable}"
        );
        assert!(
            owed.iter().all(|owed| *owed > 0),
            "equities={equities:?} owed={owed:?}"
        );

        System::reset_events();
        let done = settle_now(netuid);
        let seen = settled_longs(&lending_events());
        let of = |who: U256| *seen.iter().find(|entry| entry.0 == who).unwrap();
        assert_eq!(of(thin).3, 0);
        assert_eq!(balance(&thin), thin_held);
        let mut paid_in_all = 0u64;
        for (index, who) in holders.iter().enumerate() {
            let (_, _, debt, refund) = of(*who);
            assert_eq!(debt, positions[index].lifted_tao);
            let exact = u128::from(owed[index]) * u128::from(payable);
            assert_eq!(u128::from(refund), exact / owed_in_all);
            assert!(refund > 0 && refund < owed[index]);
            assert_eq!(balance(who), held[index] + refund);
            paid_in_all += refund;
        }
        let refunds: Vec<u64> = holders.iter().map(|who| of(*who).3).collect();
        assert!(refunds[0] > refunds[1] && refunds[1] > refunds[2]);
        let ratio = refunds[0] as f64 / refunds[1] as f64;
        assert!((ratio - owed[0] as f64 / owed[1] as f64).abs() < 1e-9);
        assert!(paid_in_all <= payable && payable - paid_in_all < holders.len() as u64);
        assert_eq!(done.pot_taken, paid_in_all);
        assert_eq!(done.longs, 5);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(!has_lending_records(netuid));
        assert_invariants();
        dissolve_rest(netuid);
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
    assert!(forward.iter().all(|refund| *refund > 0));
    let paid: u64 = forward.iter().sum();
    assert!(paid <= 500 * RAO);
    assert!(forward[2] > forward[1] && forward[1] > forward[0]);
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
    equity: u64,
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
        equity: 0,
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
        out.collateral = position
            .as_ref()
            .map_or(LONG_COLLATERAL, |pos| pos.collateral);
        if let Some(pos) = position.as_ref() {
            let (price_snap, alpha_snap) = settle_snapshot(netuid);
            out.equity = karl_legs(pos, price_snap, alpha_snap).1;
        } else {
            out.equity = LONG_COLLATERAL;
        }
        let split = begin(netuid);
        out.split = split;
        out.share = share(&split, out.equity);
        step_lending(1);
        let events = dissolve_rest(netuid);
        if kind != u8::MAX {
            let settled = settled_longs(&events);
            assert_eq!(settled.len(), 1);
            out.refund = settled[0].3;
            assert_eq!(settled[0].2, out.lift);
            let lift_kept = if kind == 0 { out.lift } else { 0 };
            assert_eq!(balance(&who), before + lift_kept + out.refund);
        }
        out.holder_delta = i128::from(balance(&who)) - i128::from(before);
        for (index, gain) in staker_gains(&stakers_before).into_iter().enumerate() {
            out.staker_deltas[index] = i128::from(gain);
        }
        out.recycled_delta = i128::from(issuance_before - tao_issuance());
    });
    out
}

#[test]
fn last_block_maximum_longs_have_the_documented_staker_effects() {
    for covered in [true, false] {
        let run = last_block_long(0, covered, false);
        let plain = last_block_long(u8::MAX, covered, false);
        // Karl: the walk-away holder keeps L and is paid the equity share of the pot. That
        // is not the same as leaving the full collateral staked, but stakers are still paid
        // at the equity/protocol split rate.
        assert_eq!(run.holder_delta, i128::from(run.lift + run.refund));
        assert_eq!(run.refund, run.share);
        for actual in run.staker_deltas {
            let expected = pro_rata_floor(
                run.split.pot - run.refund,
                START_STAKE,
                run.split.alpha + run.split.returned_alpha - u128::from(run.equity),
            );
            assert!(
                (actual - i128::from(expected)).abs() <= 1,
                "{run:?}; plain {plain:?}"
            );
        }
        // Plain staker gets a share of the unchanged pot over the unchanged alpha book.
        for (actual, baseline) in plain.staker_deltas.into_iter().zip([
            plain.staker_deltas[0],
            plain.staker_deltas[1],
            plain.staker_deltas[2],
            plain.staker_deltas[3],
        ]) {
            let _ = (actual, baseline);
        }
        let expected_baseline = pro_rata_floor(plain.split.pot, START_STAKE, plain.split.alpha);
        for baseline in plain.staker_deltas {
            assert!((baseline - i128::from(expected_baseline)).abs() <= 1);
        }
    }
}

#[test]
fn last_block_buying_longs_keep_their_documented_loss_against_a_plain_staker() {
    for covered in [true, false] {
        let run = last_block_long(1, covered, false);
        let plain = last_block_long(u8::MAX, covered, false);
        // A buying long never held the lifted TAO. Its holder is paid only the equity
        // share of the pot. Continuity against closing just before dereg is covered in
        // `karl_settlement`; here the holder gets the Karl refund alone.
        assert!(run.collateral > LONG_COLLATERAL);
        assert_eq!(run.holder_delta, i128::from(run.refund));
        assert_eq!(run.refund, run.share);
        assert!(run.equity < run.collateral);
        assert!(run.share > 0);
        for actual in run.staker_deltas {
            let expected = pro_rata_floor(
                run.split.pot - run.refund,
                START_STAKE,
                run.split.alpha + run.split.returned_alpha - u128::from(run.equity),
            );
            assert!(
                (actual - i128::from(expected)).abs() <= 1,
                "{run:?}; plain {plain:?}"
            );
        }
        // A plain staker of the starting collateral is still paid on the unadjusted pot.
        let expected_baseline = pro_rata_floor(plain.split.pot, START_STAKE, plain.split.alpha);
        for baseline in plain.staker_deltas {
            assert!((baseline - i128::from(expected_baseline)).abs() <= 1);
        }
    }
}

#[test]
fn legacy_dissolution_does_not_count_lifted_alpha_back() {
    for covered in [true, false] {
        let run = last_block_long(0, covered, true);
        assert_eq!(run.split.returned_alpha, 0);
        let equity_share = pro_rata_floor(run.split.with_lifts(), run.equity, run.split.alpha);
        assert_eq!(run.share, equity_share);
        assert_eq!(run.refund, equity_share);
        let staker_expected = pro_rata_floor(
            run.split.pot - run.refund,
            START_STAKE,
            run.split.alpha - u128::from(run.equity),
        );
        for actual in run.staker_deltas {
            assert!((actual - i128::from(staker_expected)).abs() <= 1);
        }
        assert_eq!(run.holder_delta, i128::from(run.lift + run.refund));
    }
}

// PROTECTED_REGRESSION: longs-only books must seed, step, and freeze ShortSettlePrice /
// ShortSettleAlpha so dissolution prices equity on the frozen snapshot, not a live spot
// after the basket moves.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn longs_only_settle_snapshot_seeds_steps_freezes_and_prices_dissolution() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert!(!ShortSettlePrice::<Test>::contains_key(netuid));
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        assert!(SyntheticOutstanding::<Test>::get(netuid) == 0);
        assert!(lift_total(netuid) > 0);

        let seed_spot = spot(netuid);
        let seed_alpha = pool_alpha(netuid);
        step_lending(1);
        assert_eq!(ShortSettlePrice::<Test>::get(netuid), Some(seed_spot));
        assert_eq!(ShortSettleAlpha::<Test>::get(netuid), Some(seed_alpha));

        pallet_subtensor::SubnetMovingAlpha::<Test>::set(substrate_fixed::types::I96F32::from_num(
            0.5,
        ));
        pallet_subtensor::EMAPriceHalvingBlocks::<Test>::insert(netuid, 10);
        let old = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let old_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let current = spot(netuid);
        let current_alpha = pool_alpha(netuid);
        let step = SubtensorModule::moving_price_step(netuid).unwrap();
        step_lending(1);
        let next = ShortSettlePrice::<Test>::get(netuid).unwrap();
        let next_alpha = ShortSettleAlpha::<Test>::get(netuid).unwrap();
        let expected = step * current + (U64F64::from_num(1) - step) * old;
        let expected_alpha = step * U64F64::from_num(current_alpha)
            + (U64F64::from_num(1) - step) * U64F64::from_num(old_alpha);
        let tolerance = U64F64::from_num(1) / U64F64::from_num(1u64 << 32);
        assert!(
            next.saturating_sub(expected) <= tolerance
                || expected.saturating_sub(next) <= tolerance
        );
        assert_eq!(next_alpha, expected_alpha.to_num::<u64>());

        // Flag freezes the average; a later basket move must not change it.
        flag(netuid);
        set_spot(netuid, 0.05);
        let live_after = spot(netuid);
        assert!(live_after < next);
        step_lending(10);
        assert_eq!(ShortSettlePrice::<Test>::get(netuid), Some(next));
        assert_eq!(ShortSettleAlpha::<Test>::get(netuid), Some(next_alpha));

        let pos = long(who, netuid).unwrap();
        let (_, equity_frozen, _) = karl_legs(&pos, next, next_alpha);
        let (_, equity_live, _) = karl_legs(&pos, live_after, pool_alpha(netuid));
        assert_ne!(
            equity_frozen, equity_live,
            "live basket must diverge from the frozen snapshot"
        );
        let split = expected_split(netuid);
        assert_eq!(settle_snapshot(netuid), (next, next_alpha));
        let expected_share = share(&split, equity_frozen);

        System::reset_events();
        let done = settle_now(netuid);
        assert_eq!(done.longs, 1);
        assert_eq!(done.pot_taken, expected_share);
        assert_eq!(done.unabsorbed_alpha, 0);
        let settled = settled_longs(&lending_events());
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].2, LIFT);
        assert_eq!(settled[0].3, expected_share);
        assert!(!has_lending_records(netuid));
        assert_invariants();
    });
}

// PROTECTED_REGRESSION: when LongInterestAlphaSold already exceeds lifted_alpha, post-June
// pot alpha and cleanup counted alpha debit unabsorbed = already − lifted_alpha; the
// squeeze event still reports the full excess. Pre-June leaves the pot/count undebited.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn post_june_debits_unabsorbed_interest_excess_from_pot_alpha() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert!(SubtensorModule::dissolution_counts_pool_alpha(netuid));
        let who = open_for(1, netuid, LIFT, LONG_COLLATERAL);
        let pos = long(who, netuid).unwrap();
        let already = pos.lifted_alpha.saturating_add(5_000 * RAO);
        LongInterestAlphaSold::<Test>::insert((netuid, Side::Long, who), already);
        let (price, alpha) = settle_snapshot(netuid);
        let (_alpha_for_debt, equity, pool_bound) = karl_legs(&pos, price, alpha);
        let (protocol, excess, unabsorbed) =
            karl_protocol(pos.lifted_alpha, pool_bound, already, true);
        assert_eq!(protocol, 0);
        assert_eq!(unabsorbed, already - pos.lifted_alpha);
        assert_eq!(excess, already + pool_bound - pos.lifted_alpha);

        let counted = counted_alpha(netuid);
        let pot_before = pot(netuid);
        let denom = counted + u128::from(equity) - u128::from(unabsorbed);
        let expected_share = pro_rata_floor(pot_before, equity, denom);

        flag(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        assert_eq!(long_squeezed(&lending_events()), vec![excess]);
        assert_eq!(done.returned_alpha, 0);
        assert_eq!(done.unabsorbed_alpha, u128::from(unabsorbed));
        assert_eq!(done.pot_taken, expected_share);
        assert_invariants();
    });

    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        TaoInRefundDeploymentBlock::<Test>::put(NetworkRegisteredAt::<Test>::get(netuid));
        assert!(!SubtensorModule::dissolution_counts_pool_alpha(netuid));
        let who = open_for(2, netuid, LIFT, LONG_COLLATERAL);
        let pos = long(who, netuid).unwrap();
        let already = pos.lifted_alpha.saturating_add(5_000 * RAO);
        LongInterestAlphaSold::<Test>::insert((netuid, Side::Long, who), already);
        let (price, alpha) = settle_snapshot(netuid);
        let (_alpha_for_debt, equity, pool_bound) = karl_legs(&pos, price, alpha);
        let (protocol, excess, unabsorbed) =
            karl_protocol(pos.lifted_alpha, pool_bound, already, false);
        assert_eq!((protocol, unabsorbed), (0, 0));
        assert_eq!(excess, already + pool_bound - pos.lifted_alpha);

        let counted = counted_alpha(netuid);
        let pot_before = pot(netuid);
        // Legacy: no unabsorbed debit and no protocol count-back.
        let denom = counted + u128::from(equity);
        let expected_share = pro_rata_floor(pot_before, equity, denom);

        flag(netuid);
        System::reset_events();
        let done = settle_now(netuid);
        assert_eq!(long_squeezed(&lending_events()), vec![excess]);
        assert_eq!(done.returned_alpha, 0);
        assert_eq!(done.unabsorbed_alpha, 0);
        assert_eq!(done.pot_taken, expected_share);
        assert_invariants();
    });
}
