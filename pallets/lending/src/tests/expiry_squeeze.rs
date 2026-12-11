//! The anti-squeeze cap of every short settlement (Karl / Jacob, 2026-12-10–11; extends
//! the chain-end rule of update 39).
//!
//! When a short ends — chain end, holder close, default, or deregistration — the TAO it
//! puts back into the pool must not exceed the TAO it took out at its open. A lift-funded
//! short took `L + P` out and puts `cost + L` back; a minted short took `P` and puts
//! `cost` back. The excess, `max(0, cost - P)`, is burned out of the pool's reserve and
//! the subnet account (or out of the removal pot at deregistration). The holder's cost
//! and refund do not change.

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
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    Event, ShortParamsStore, math::buy_back_with_margin, params::ShortParams, positions::Fee,
    types::ShortKind,
};

/// The block of the expiry of a short opened at block 1 under [`DURATION`].
const END: u64 = 7_201;
const DURATION: u32 = 7_200;

fn set_duration(blocks: u32) {
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        ShortParams {
            max_short_duration_blocks: blocks,
            ..ShortParamsStore::<Test>::get()
        }
    ));
}

/// Moves the spot price of `netuid` by `num / den`, by its alpha reserve.
fn scale_price(netuid: NetUid, num: u64, den: u64) {
    let alpha = pool_alpha(netuid);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha * den / num));
}

fn subnet_account(netuid: NetUid) -> U256 {
    SubtensorModule::get_subnet_account_id(netuid).unwrap()
}

/// The TAO the `ShortSqueezeBurned` events since the last reset report.
fn squeezed() -> Vec<u64> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ShortSqueezeBurned { tao, .. } => Some(tao),
            _ => None,
        })
        .collect()
}

/// `(tao_spent, refund)` of the `ShortExpired` events since the last reset.
fn expired() -> Vec<(u64, u64)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ShortExpired {
                tao_spent, refund, ..
            } => Some((tao_spent, refund)),
            _ => None,
        })
        .collect()
}

/// The interest the `InterestCharged` events since the last reset burned.
fn interest_charged() -> u64 {
    lending_events()
        .into_iter()
        .map(|event| match event {
            Event::InterestCharged { tao, .. } => tao,
            _ => 0,
        })
        .sum()
}

/// What one chain end did, for the assertions of a scenario.
struct EndClose {
    /// The short as it was opened: its `P` and its `L`.
    proceeds: u64,
    lifted: u64,
    /// The pool TAO right before the open and right after it.
    pool_before_open: u64,
    pool_after_open: u64,
    /// The pool TAO, the subnet account, the TAO issuance, custody and the holder's balance
    /// in the block before the end.
    pool_before_end: u64,
    subnet_before_end: u64,
    issuance_before_end: u64,
    custody_before_end: u64,
    holder_before_end: u64,
    /// The buy-back cost of all of `q` with no swap fee, by the pool formula and the margin,
    /// read in the block before the end: what the holder pays, rule or no rule.
    expected_cost: u64,
}

/// Opens the standard short of Alice under `kind`, moves the price by `num / den` and
/// runs the chain to the block before its end. The pool's swap fee is `fee` (`None` keeps
/// the default).
fn up_to_end(kind: ShortKind, num: u64, den: u64, fee: Option<u16>) -> (NetUid, EndClose) {
    if kind == ShortKind::Mint {
        minted_shorts();
    }
    let netuid = lending_subnet();
    if let Some(fee) = fee {
        FeeRate::<Test>::insert(netuid, fee);
    }
    set_duration(DURATION);
    let pool_before_open = pool_tao(netuid);
    open_standard(alice(), netuid);
    let pos = position(alice(), netuid).unwrap();
    assert_eq!(pos.kind, kind);
    let pool_after_open = pool_tao(netuid);
    scale_price(netuid, num, den);
    run_lending_to(END - 1);
    let expected_cost =
        buy_back_with_margin(Lending::buy_cost(netuid, Q, Fee::None).unwrap()).unwrap();
    let close = EndClose {
        proceeds: pos.proceeds,
        lifted: pos.lifted_tao,
        pool_before_open,
        pool_after_open,
        pool_before_end: pool_tao(netuid),
        subnet_before_end: balance(&subnet_account(netuid)),
        issuance_before_end: tao_issuance(),
        custody_before_end: balance(&custody(alice(), netuid)),
        holder_before_end: balance(&alice()),
        expected_cost,
    };
    System::reset_events();
    (netuid, close)
}

/// The holder's side of a chain end, which the cap never changes: the cost is the pool
/// formula's with the margin, and the refund is custody less the interest, the cost and
/// `L`. Returns `(cost, refund, interest)`.
fn assert_holder_unchanged(netuid: NetUid, close: &EndClose) -> (u64, u64, u64) {
    let ends = expired();
    assert_eq!(ends.len(), 1, "{:?}", lending_events());
    let (cost, refund) = ends[0];
    let interest = interest_charged();
    assert_eq!(cost, close.expected_cost);
    assert_eq!(
        refund,
        close.custody_before_end - interest - cost - close.lifted
    );
    assert_eq!(balance(&alice()), close.holder_before_end + refund);
    assert!(position(alice(), netuid).is_none());
    (cost, refund, interest)
}

/// The pool's books after a chain end that burned `burned`: the reserve took the cost and
/// `L` less the burn, the subnet account moved by as much, and issuance fell by the
/// interest and the burn.
fn assert_pool_books(netuid: NetUid, close: &EndClose, cost: u64, interest: u64, burned: u64) {
    let into_pool = cost + close.lifted - burned;
    assert_eq!(pool_tao(netuid), close.pool_before_end + into_pool);
    assert_eq!(
        balance(&subnet_account(netuid)),
        close.subnet_before_end + into_pool
    );
    assert_eq!(
        tao_issuance(),
        close.issuance_before_end - interest - burned
    );
}

// Test 1: a lift-funded short whose price doubled. The chain's end burns `cost - P`; the
// pool's TAO from the short's own flows is back at its level after the open plus `L + P`,
// that is its level before the open less the open's fee to the block author; issuance
// falls by the burn; the event reports it.
#[test]
fn a_lift_funded_end_with_the_price_up_burns_the_pool_gain() {
    new_test_ext().execute_with(|| {
        let (netuid, close) = up_to_end(ShortKind::Lift, 2, 1, None);
        run_lending_to(END);

        let (cost, _, interest) = assert_holder_unchanged(netuid, &close);
        assert!(cost > close.proceeds + close.proceeds / 2);
        let burned = cost - close.proceeds;
        assert_eq!(squeezed(), vec![burned]);
        assert_pool_books(netuid, &close, cost, interest, burned);
        // The short's own flows leave the pool where the open found it: `L + P` back.
        assert_eq!(
            pool_tao(netuid),
            close.pool_after_open + close.lifted + close.proceeds
        );
        assert!(pool_tao(netuid) <= close.pool_before_open);
        assert!(close.pool_before_open - pool_tao(netuid) < close.proceeds / 100);
        assert!(lending_events().contains(&Event::ShortSqueezeBurned {
            who: alice(),
            netuid,
            tao: burned,
        }));
        assert_invariants();
    });
}

// Test 2 (down): a price that halved. The buy-back costs less than the proceeds: nothing
// is burned, and the pool takes the cost and `L` as it did before the cap.
#[test]
fn a_lift_funded_end_with_the_price_down_burns_nothing() {
    new_test_ext().execute_with(|| {
        let (netuid, close) = up_to_end(ShortKind::Lift, 1, 2, None);
        run_lending_to(END);

        let (cost, _, interest) = assert_holder_unchanged(netuid, &close);
        assert!(cost < close.proceeds);
        assert!(squeezed().is_empty());
        assert_pool_books(netuid, &close, cost, interest, 0);
        assert_invariants();
    });
}

// Test 2 (flat): an unmoved price. The round trip of a constant-product pool costs the
// short exactly its proceeds, but for the open's swap fee and the buy-back's margin and
// rounding: with no swap fee, the burn is only the margin and rounding.
#[test]
fn a_lift_funded_end_at_a_flat_price_burns_only_the_margin_and_rounding() {
    new_test_ext().execute_with(|| {
        let (netuid, close) = up_to_end(ShortKind::Lift, 1, 1, Some(0));
        run_lending_to(END);

        let (cost, _, interest) = assert_holder_unchanged(netuid, &close);
        let burned = cost.saturating_sub(close.proceeds);
        // The margin is one millionth of the cost, rounded up, plus rounding.
        assert!(burned <= cost / 1_000_000 + 2, "{burned} of {cost}");
        assert_eq!(squeezed(), if burned > 0 { vec![burned] } else { vec![] });
        assert_pool_books(netuid, &close, cost, interest, burned);
        assert_eq!(
            pool_tao(netuid),
            close.pool_after_open + close.lifted + close.proceeds.min(cost)
        );
        assert_invariants();
    });
}

// Test 3: the holder pays and gets back exactly what the end would give without the cap,
// up and down: the same cost, by the pool formula and the margin read before the end, and
// the refund of custody less the interest, the cost and `L`. The cap only moves the gain
// from the pool to a burn.
#[test]
fn the_cap_leaves_the_holders_cost_and_refund_unchanged() {
    for (num, den) in [(3, 2), (2, 1), (1, 1), (2, 3), (1, 2)] {
        new_test_ext().execute_with(|| {
            let (netuid, close) = up_to_end(ShortKind::Lift, num, den, None);
            // Without the cap the pool would get `cost + L`; the holder's side is read
            // before the end, from the pool formula and custody alone.
            run_lending_to(END);
            let (cost, refund, interest) = assert_holder_unchanged(netuid, &close);
            let burned = cost.saturating_sub(close.proceeds);
            assert_eq!(
                refund + cost + close.lifted + interest,
                close.custody_before_end
            );
            assert_pool_books(netuid, &close, cost, interest, burned);
            assert_invariants();
        });
    }
}

// Test 4: a short the chain could not close at its end (the price rose six times) is
// overdue; the price falls back to twice its open and a scheduled retry closes it. The
// retry is the chain's end too: its gain over the proceeds is burned the same way.
#[test]
fn an_overdue_retry_with_the_price_above_the_open_burns_the_gain() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        set_duration(DURATION);
        let pool_before_open = pool_tao(netuid);
        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        let pool_after_open = pool_tao(netuid);
        let reserve = pool_alpha(netuid);
        scale_price(netuid, 6, 1);
        run_lending_to(END);
        assert!(position(alice(), netuid).is_some_and(|pos| pos.overdue));
        assert!(squeezed().is_empty());
        run_lending_to(END + 1);
        assert!(position(alice(), netuid).is_some_and(|pos| pos.overdue));
        // Twice the price of the open: the close can be paid now.
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(reserve / 2));
        run_lending_to(9_000);
        let close = EndClose {
            proceeds: pos.proceeds,
            lifted: pos.lifted_tao,
            pool_before_open,
            pool_after_open,
            pool_before_end: pool_tao(netuid),
            subnet_before_end: balance(&subnet_account(netuid)),
            issuance_before_end: tao_issuance(),
            custody_before_end: balance(&custody(alice(), netuid)),
            holder_before_end: balance(&alice()),
            expected_cost: buy_back_with_margin(Lending::buy_cost(netuid, Q, Fee::None).unwrap())
                .unwrap(),
        };
        System::reset_events();

        run_lending_to(9_001);

        let (cost, _, interest) = assert_holder_unchanged(netuid, &close);
        assert!(cost > close.proceeds + close.proceeds / 2);
        let burned = cost - close.proceeds;
        assert_eq!(squeezed(), vec![burned]);
        assert_pool_books(netuid, &close, cost, interest, burned);
        assert_eq!(
            pool_tao(netuid),
            close.pool_after_open + close.lifted + close.proceeds
        );
        assert!(pool_tao(netuid) <= close.pool_before_open);
        assert_invariants();
    });
}

// Test 5: a minted short takes `P` out of the pool at its open and puts `cost` back at
// its end: the same gain, burned the same way when the price rose, and nothing burned
// when it fell.
#[test]
fn a_minted_end_burns_the_gain_up_and_nothing_down() {
    new_test_ext().execute_with(|| {
        let (netuid, close) = up_to_end(ShortKind::Mint, 2, 1, None);
        assert_eq!(close.lifted, 0);
        let issued = alpha_issuance(netuid);
        run_lending_to(END);

        let (cost, _, interest) = assert_holder_unchanged(netuid, &close);
        let burned = cost - close.proceeds;
        assert!(burned > close.proceeds / 2);
        assert_eq!(squeezed(), vec![burned]);
        assert_pool_books(netuid, &close, cost, interest, burned);
        assert_eq!(pool_tao(netuid), close.pool_after_open + close.proceeds);
        assert!(pool_tao(netuid) <= close.pool_before_open);
        // The minted alpha is still bought back and burned in full.
        assert_eq!(alpha_issuance(netuid), issued - Q);
        assert_invariants();
    });
    new_test_ext().execute_with(|| {
        let (netuid, close) = up_to_end(ShortKind::Mint, 1, 2, None);
        run_lending_to(END);

        let (cost, _, interest) = assert_holder_unchanged(netuid, &close);
        assert!(cost < close.proceeds);
        assert!(squeezed().is_empty());
        assert_pool_books(netuid, &close, cost, interest, 0);
        assert_invariants();
    });
}

// Test 6: the holder's own close is capped the same way as the chain's end (Karl /
// Jacob, 2026-12-10–11). With the price up, restoration (`cost + L`) exceeds what the
// open removed (`P + L`); the excess is burned. The holder's cost and refund are
// unchanged; only where the pool's gain goes changes.
#[test]
fn a_holders_close_with_the_price_up_burns_the_excess() {
    for kind in [ShortKind::Lift, ShortKind::Mint] {
        new_test_ext().execute_with(|| {
            let (netuid, close) = up_to_end(kind, 2, 1, None);
            assert_ok!(Lending::close_short(
                RuntimeOrigin::signed(alice()),
                netuid,
                u64::MAX
            ));
            let events = lending_events();
            let Some(Event::PositionClosed { cost, .. }) = events.last().cloned() else {
                panic!("{events:?}");
            };
            assert!(cost > close.proceeds + close.proceeds / 2);
            let burned = cost.saturating_sub(close.proceeds);
            assert_eq!(squeezed(), vec![burned]);
            // Interest plus the squeeze burn left issuance. The holder's buy-back pays
            // its swap fee to the block author; the pool keeps at most `L + P` over the
            // post-open reserve (and less by that fee), never above the pre-open level.
            assert_eq!(
                tao_issuance(),
                close.issuance_before_end - interest_charged() - burned
            );
            assert!(
                pool_tao(netuid) <= close.pool_after_open + close.lifted + close.proceeds
            );
            assert!(pool_tao(netuid) <= close.pool_before_open);
            assert_invariants();
        });
    }
}
