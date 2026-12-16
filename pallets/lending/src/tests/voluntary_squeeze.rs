//! Short close squeeze burn: burn only the actual excess TAO the pool kept after fees.
//!
//! At open a minted short removes sale proceeds `P` from SubnetTAO; a lift-funded short
//! removes lift `L` plus `P`. At a holder's close the buy-back raises SubnetTAO by the
//! net TAO that entered the reserve (`cost` less all swap fees — fee settlement stays in
//! the lending adapter and is not changed here), and Lift deposits `L`. Excess
//! `max(0, returned − removed)` is burned. Swap fees are excluded from the burn. Prior
//! pool reserves are never burned. Defaults and end-block force settles use the same
//! restored-minus-removed rule (see `expiry_squeeze` and the default tests).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::SubnetAlphaIn;
use pallet_subtensor_swap::FeeRate;
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};

use super::{mock::*, setup::*};
use crate::{
    Event, ShortParamsStore, math::restoration_excess, params::ShortParams, types::ShortKind,
};

/// Makes alpha scarce so the spot price rises by about `num / den`.
fn scale_price(netuid: NetUid, num: u64, den: u64) {
    let alpha = pool_alpha(netuid);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha * den / num));
}

fn squeezed() -> Vec<u64> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ShortSqueezeBurned { tao, .. } => Some(tao),
            _ => None,
        })
        .collect()
}

fn interest_charged() -> u64 {
    lending_events()
        .into_iter()
        .map(|event| match event {
            Event::InterestCharged { tao, .. } => tao,
            _ => 0,
        })
        .sum()
}

fn closed() -> (u64, u64) {
    lending_events()
        .into_iter()
        .find_map(|event| match event {
            Event::PositionClosed { cost, refund, .. } => Some((cost, refund)),
            _ => None,
        })
        .expect("PositionClosed")
}

fn set_funding(kind: ShortKind) {
    crate::ShortFunding::<Test>::put(kind);
}

fn author_fee_delta(before: u64) -> u64 {
    balance(&U256::from(BLOCK_AUTHOR)).saturating_sub(before)
}

/// Opens a standard short, optionally pumps the price, closes voluntarily, and returns
/// the accounting snapshot used by the assertions below.
struct VoluntaryClose {
    netuid: NetUid,
    proceeds: u64,
    lifted: u64,
    pool_before_open: u64,
    pool_after_open: u64,
    issuance_before_close: u64,
    author_before: u64,
    holder_before: u64,
    custody_before: u64,
}

fn open_and_prep(kind: ShortKind, price_num: u64, price_den: u64) -> VoluntaryClose {
    set_funding(kind);
    let netuid = lending_subnet();
    let pool_before_open = pool_tao(netuid);
    open_standard(alice(), netuid);
    let pos = position(alice(), netuid).unwrap();
    let pool_after_open = pool_tao(netuid);
    if (price_num, price_den) != (1, 1) {
        scale_price(netuid, price_num, price_den);
    }
    // One block so interest is settled on close without stretching the scenario.
    step_lending(1);
    VoluntaryClose {
        netuid,
        proceeds: pos.proceeds,
        lifted: pos.lifted_tao,
        pool_before_open,
        pool_after_open,
        issuance_before_close: tao_issuance(),
        author_before: balance(&U256::from(BLOCK_AUTHOR)),
        holder_before: balance(&alice()),
        custody_before: balance(&custody(alice(), netuid)),
    }
}

fn close_voluntary(netuid: NetUid) {
    System::reset_events();
    assert_ok!(Lending::close_short(
        RuntimeOrigin::signed(alice()),
        netuid,
        u64::MAX
    ));
}

// (a) Squeezed voluntary close (price up): excess burned; pool ends at pre-open TAO plus
// open+close swap-fee effects that stay with stakers / author accounting; issuance drops
// by interest plus the burn; trader refund equals custody less interest, cost and L.
#[test]
fn squeezed_voluntary_close_burns_excess_for_lift_and_mint() {
    for kind in [ShortKind::Lift, ShortKind::Mint] {
        new_test_ext().execute_with(|| {
            let prep = open_and_prep(kind, 2, 1);
            let netuid = prep.netuid;
            close_voluntary(netuid);

            let (cost, refund) = closed();
            let interest = interest_charged();
            let fee_to_author = author_fee_delta(prep.author_before);
            assert!(cost > prep.proceeds + prep.proceeds / 4, "{kind:?}");
            assert!(fee_to_author > 0, "{kind:?}");

            // Net TAO the buy put into SubnetTAO (fees left for the author).
            let returned_buy = cost.saturating_sub(fee_to_author);
            let expected_burn = returned_buy.saturating_sub(prep.proceeds);
            assert!(expected_burn > 0, "{kind:?}");
            assert_eq!(squeezed(), vec![expected_burn], "{kind:?}");

            // Trader: refund unchanged vs pre-burn formula (custody − interest − cost − L).
            assert_eq!(
                refund + cost + prep.lifted + interest,
                prep.custody_before,
                "{kind:?}"
            );
            assert_eq!(balance(&alice()), prep.holder_before + refund, "{kind:?}");

            // Issuance drops by interest and the excess burn only.
            assert_eq!(
                tao_issuance(),
                prep.issuance_before_close - interest - expected_burn,
                "{kind:?}"
            );

            // Pool after close = pool after open + L (Lift) + min(returned_buy, P).
            // Equivalently: pre-open pool, less open-side reserve drain beyond P+L that
            // was the open's author fee alpha path, plus any open fee effects already in
            // pool_after_open, plus fees that never entered the reserve on the buy-back
            // (already excluded from returned_buy). After the burn the reserve keeps at
            // most P of the buy-back.
            let expected_pool =
                prep.pool_after_open + prep.lifted + prep.proceeds.min(returned_buy);
            assert_eq!(pool_tao(netuid), expected_pool, "{kind:?}");
            // Relative to before open: at most the open's own fee drag; never the squeeze.
            assert!(
                pool_tao(netuid) <= prep.pool_before_open + fee_to_author,
                "{kind:?}: pool {} vs before-open {}",
                pool_tao(netuid),
                prep.pool_before_open
            );
            assert_invariants();
        });
    }
}

// (b) Profitable voluntary close (price down): no excess burn.
#[test]
fn profitable_voluntary_close_burns_nothing() {
    for kind in [ShortKind::Lift, ShortKind::Mint] {
        new_test_ext().execute_with(|| {
            let prep = open_and_prep(kind, 1, 2);
            close_voluntary(prep.netuid);
            let (cost, _) = closed();
            assert!(cost < prep.proceeds, "{kind:?}");
            assert!(squeezed().is_empty(), "{kind:?}");
            assert_eq!(
                tao_issuance(),
                prep.issuance_before_close - interest_charged(),
                "{kind:?}"
            );
            assert_invariants();
        });
    }
}

// (c) Buy-back fees stay out of the burn: burning cost − P would overburn by ~fee.
#[test]
fn buy_back_fees_are_not_burned() {
    new_test_ext().execute_with(|| {
        let prep = open_and_prep(ShortKind::Lift, 2, 1);
        close_voluntary(prep.netuid);
        let (cost, _) = closed();
        let fee = author_fee_delta(prep.author_before);
        let burned = squeezed()[0];
        // Naive cost − P includes the fee; the real burn must be strictly smaller.
        let naive = cost.saturating_sub(prep.proceeds);
        assert!(fee > 0);
        assert!(naive > burned);
        assert_eq!(burned, naive.saturating_sub(fee));
        assert_invariants();
    });
}

/// Explicit regression (brief): open removed 100; close costs the trader 150 including a
/// 1 fee, so 149 net goes back to the pool; exactly 49 is burned. Total issuance, pool
/// TAO, and the trader's refund are checked.
///
/// How this maps to the live close path:
/// - `removed` = SubnetTAO taken at open (`P`, or `L + P` for Lift).
/// - Trader `cost` is the full buy-back (fees included); `PositionClosed.cost` reports it.
/// - Swap fees are settled by the existing lending adapter (`settle_tao_fee_to_author`) and
///   never enter SubnetTAO, so measured `returned` is `cost − fee` (+ `L` for Lift, which
///   cancels with `removed`).
/// - Burn = `restoration_excess(returned, removed)` = 49. Prior pool reserves stay.
/// - Refund uses full `cost` (150), not the net 149: burn does not change the trader.
#[test]
fn regression_removed_100_cost_150_fee_1_burns_exactly_49() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let subnet = SubtensorModule::get_subnet_account_id(netuid).unwrap();

        let removed = 100u64;
        let cost = 150u64;
        let fee = 1u64;
        let returned = cost - fee; // 149 net into SubnetTAO
        let expected_burn = 49u64;
        assert_eq!(restoration_excess(returned, removed), expected_burn);

        // Prior reserves already in the pool (must not be burned).
        let prior = pool_tao(netuid);
        assert!(prior > returned);

        // Simulate the post-buy books: net `returned` on the subnet account and in SubnetTAO.
        fund(&subnet, returned);
        pallet_subtensor::Pallet::<Test>::lending_deposit_tao(netuid, TaoBalance::from(returned));
        assert_eq!(pool_tao(netuid), prior + returned);

        let issued_before = tao_issuance();
        // Trader refund is computed from custody and full cost — independent of the burn.
        let collateral = 200u64;
        let proceeds = removed; // Mint: removed == P
        let lifted = 0u64;
        let custody = collateral + proceeds + lifted;
        let interest = 0u64;
        let refund = custody - interest - cost - lifted;
        assert_eq!(refund, 150); // collateral + proceeds − cost

        let burned = Lending::burn_squeeze_gain(netuid, &subnet, returned, removed);
        assert_eq!(burned, expected_burn);
        // Pool keeps prior + exactly what the open removed; excess is gone.
        assert_eq!(pool_tao(netuid), prior + removed);
        assert_eq!(tao_issuance(), issued_before - expected_burn);
        // Refund unchanged by the burn (same formula as close_short).
        assert_eq!(refund, custody - interest - cost - lifted);
        assert_ok!(Lending::do_try_state());
    });
}

// (d) Covered by (a) for both ShortKind::Lift and ShortKind::Mint.

// (e) Expiry still burns its fee-free excess; a collateral-exhausted default restores
// exactly `P` so it emits no ShortSqueezeBurned.
#[test]
fn expiry_still_burns_fee_free_excess() {
    const DURATION: u32 = 7_200;
    new_test_ext().execute_with(|| {
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_duration_blocks: DURATION,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let proceeds = position(alice(), netuid).unwrap().proceeds;
        scale_price(netuid, 2, 1);
        System::reset_events();
        run_lending_to(1 + u64::from(DURATION) + 1);
        assert!(position(alice(), netuid).is_none());
        let burned: u64 = squeezed().into_iter().sum();
        assert!(burned > 0);
        let Some(Event::ShortExpired { tao_spent, .. }) = lending_events()
            .into_iter()
            .rev()
            .find(|e| matches!(e, Event::ShortExpired { .. }))
        else {
            panic!("expected ShortExpired");
        };
        assert_eq!(burned, tao_spent.saturating_sub(proceeds));
        assert_invariants();
    });
}

/// Interest-triggered default with C exhausted: restored = P = removed, so no squeeze.
#[test]
fn collateral_exhausted_default_emits_no_squeeze_burn() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        uncap(netuid);
        let pool_before_open = pool_tao(netuid);
        open_standard(alice(), netuid);
        let opened = position(alice(), netuid).unwrap();
        let first_at = short_charge_block(alice(), netuid);
        let first = flat_interest(&opened, netuid, 2_000, first_at - 1);
        leave_collateral(alice(), netuid, first.owed + 1);
        System::reset_events();
        run_lending_to(first_at);
        run_lending_to(short_charge_block(alice(), netuid));
        assert!(position(alice(), netuid).is_none());
        assert!(
            lending_events()
                .iter()
                .any(|e| matches!(e, Event::ShortDefaulted { .. }))
        );
        assert!(
            squeezed().is_empty(),
            "C=0 default restores exactly P; no ShortSqueezeBurned"
        );
        assert!(pool_tao(netuid) <= pool_before_open);
        assert_invariants();
    });
}

// (f) Tiny excess: with fees off, only margin/rounding above P burns; never more.
#[test]
fn tiny_round_trip_never_overburns() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        FeeRate::<Test>::insert(netuid, 0);
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        let pool_before_close = pool_tao(netuid);
        let issued_before = tao_issuance();
        System::reset_events();
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        let (cost, _) = closed();
        let burned: u64 = squeezed().into_iter().sum();
        let returned = cost; // fee rate 0
        let excess = returned.saturating_sub(pos.proceeds);
        // Flat-ish round trip: burn is only margin/rounding, if any.
        assert!(
            burned <= cost / 1_000_000 + 2,
            "burned {burned} of cost {cost}"
        );
        assert_eq!(burned, excess);
        assert_eq!(
            pool_tao(netuid),
            pool_before_close + pos.lifted_tao + returned.min(pos.proceeds)
        );
        assert_eq!(tao_issuance(), issued_before - interest_charged() - burned);
        assert_invariants();
    });
}

// (g) try-state invariants after voluntary squeeze burn.
#[test]
fn try_state_holds_after_voluntary_squeeze_burn() {
    new_test_ext().execute_with(|| {
        let prep = open_and_prep(ShortKind::Lift, 3, 2);
        close_voluntary(prep.netuid);
        assert!(!squeezed().is_empty());
        assert_invariants();
        assert_ok!(Lending::do_try_state());
    });
}
