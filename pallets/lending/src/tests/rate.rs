//! The convex rate in the position paths (SPEC section 1 items 2 and 11, P2, P3, P5, I23): the
//! rate every touch accrues at, a top-up and split invariance, all on the slow price `S`.
//!
//! Expected rates and amounts are computed with the plain-integer closed forms of
//! `tests::interest` (the model's `rate_from` and `_accrue`), not with the pallet's own math.

use frame_support::{assert_ok, dispatch::DispatchResult};
use subtensor_runtime_common::NetUid;

use super::interest::{Curve, model_accrue, model_rate};
use super::mock::*;
use crate::{
    Event, LendingParamsStore, LendingPoolInterface, Positions,
    math::{
        fixed::{Price, price},
        rate::RateCurve,
    },
    params::RAO,
    types::{Accrual, Leg, Position, Side},
};

const ALICE: AccountId = 1;
const SN1: u16 = 1;
/// The curve of the tests of the rate (see `bare_curve`): exponent 2, cap 100%.
const LAUNCH: Curve = (2_000, 2, 10_000);
const INTERVAL: u64 = 360;
/// The model's `BPS * BPY`.
const DEN: u128 = 10_000 * 7_200 * 365;

fn sn1() -> NetUid {
    NetUid::from(SN1)
}

fn tao(n: u64) -> u64 {
    n * RAO
}

fn alpha(n: u64) -> u64 {
    n * RAO
}

/// Subnet 1 with a deep pool (5,000 TAO / 50,000 alpha, spot 0.1), lending and longs on, and
/// Alice funded with 200 TAO, on the launch parameters.
fn launch() -> sp_io::TestExternalities {
    let mut ext = migrated_ext();
    ext.execute_with(|| {
        set_pool(SN1, tao(5_000), alpha(50_000));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_ok!(Lending::set_longs_enabled(RuntimeOrigin::root(), true));
        set_balance(ALICE, tao(200));
    });
    ext
}

/// [`launch`] with no delay of a rate increase (see [`bare_curve`]).
fn live() -> sp_io::TestExternalities {
    let mut ext = launch();
    ext.execute_with(bare_curve);
    ext
}

fn position(who: AccountId, side: Side) -> Position<u64> {
    Positions::<Test>::get((who, sn1(), side)).expect("position is open")
}

fn healthy() {
    assert_ok!(Lending::do_try_state());
}

fn origin() -> RuntimeOrigin {
    RuntimeOrigin::signed(ALICE)
}

/// A short of 200 alpha (about 20 TAO of notional) holding 65 TAO of collateral.
fn open_short() -> DispatchResult {
    Lending::open_short(origin(), sn1(), alpha(200), tao(65), 0)
}

/// A long with 20 TAO lifted, holding 20 TAO of collateral.
fn open_long() -> DispatchResult {
    Lending::open_long(origin(), sn1(), tao(20), tao(20), 0)
}

fn open(side: Side) -> DispatchResult {
    match side {
        Side::Short => open_short(),
        Side::Long => open_long(),
    }
}

/// The interest charges of the current block: side, amount and the rate charged.
fn charges() -> Vec<(Side, u64, u32)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::InterestCharged {
                side,
                burned,
                rate_bps,
                ..
            } => Some((side, burned, rate_bps)),
            _ => None,
        })
        .collect()
}

fn slow() -> Price {
    FakePool::slow_price(sn1())
}

/// The notional interest accrues on: `N` of a short, `D` of a long.
fn notional(pos: &Position<u64>) -> u64 {
    match pos.leg {
        Leg::Short { minted, .. } => value_at(minted, slow()),
        Leg::Long { debt, .. } => debt,
    }
}

/// A position's debt over its holdings, the alpha at the slow price `S`: a short's
/// `floor(q * S) / (C + P)`, a long's `D / (floor(A * S) + C)`.
fn debt_over_holdings(pos: &Position<u64>) -> (u128, u128) {
    match pos.leg {
        Leg::Short {
            minted, proceeds, ..
        } => (
            u128::from(value_at(minted, slow())),
            u128::from(pos.collateral) + u128::from(proceeds),
        ),
        Leg::Long { locked_alpha, debt } => (
            u128::from(debt),
            u128::from(value_at(locked_alpha, slow())) + u128::from(pos.collateral),
        ),
    }
}

/// `floor(alpha * price)`.
fn value_at(alpha: u64, price: Price) -> u64 {
    u64::try_from((u128::from(alpha) * price.to_bits()) >> 64).expect("fits")
}

/// The rate of `pos` as stored, on `curve`.
fn rate_on(curve: Curve, pos: &Position<u64>) -> u32 {
    let (num, den) = debt_over_holdings(pos);
    model_rate(curve, num, den)
}

/// The rate of `pos` as stored, on the curve `live` starts with.
fn rate_of(pos: &Position<u64>) -> u32 {
    rate_on(LAUNCH, pos)
}

// The rate is read before the touch (SPEC section 1 item 2). At the launch state every side is
// on the base APR, so these touches check the blocks and the rate of each accrual; the ordering
// with a rate that moves is `a_top_up_lowers_the_rate_only_from_its_block`.

/// One touch of an open position: its name, its side, whether it closes the position, and
/// the call.
type Touch = (&'static str, Side, bool, fn() -> DispatchResult);

fn touches() -> Vec<Touch> {
    vec![
        ("increase_short", Side::Short, false, || {
            Lending::increase_short(origin(), sn1(), alpha(20), tao(5), 0)
        }),
        ("add_collateral", Side::Short, false, || {
            Lending::add_collateral(origin(), sn1(), tao(5))
        }),
        ("close_short (partial)", Side::Short, false, || {
            Lending::close_short(origin(), sn1(), alpha(100), u64::MAX)
        }),
        ("close_short (full)", Side::Short, true, || {
            Lending::close_short(origin(), sn1(), u64::MAX, u64::MAX)
        }),
        ("increase_long", Side::Long, false, || {
            Lending::increase_long(origin(), sn1(), tao(5), 0, 0)
        }),
        ("add_long_collateral", Side::Long, false, || {
            Lending::add_long_collateral(origin(), sn1(), tao(5))
        }),
        ("close_long (partial)", Side::Long, false, || {
            Lending::close_long(origin(), sn1(), alpha(50), 0)
        }),
        ("close_long (full)", Side::Long, true, || {
            Lending::close_long(origin(), sn1(), u64::MAX, 0)
        }),
    ]
}

#[test]
fn every_touch_accrues_at_the_rate_read_before_it_mutates() {
    for (name, side, closes, touch) in touches() {
        live().execute_with(|| {
            assert_ok!(open(side));
            run_to(100);
            let before = position(ALICE, side);
            let rate = rate_of(&before);
            let (owed, remainder) = model_accrue(notional(&before), rate, 99, 0);
            assert!(rate > 0 && owed > 0, "{name}");

            assert_eq!(touch(), Ok(()), "{name}");
            // The 99 blocks since the open accrue at the rate of the position as it stood.
            assert_eq!(
                charges().first(),
                Some(&(side, owed, rate)),
                "{name}: the touch's accrual"
            );
            if closes {
                assert!(!Positions::<Test>::contains_key((ALICE, sn1(), side)));
            } else {
                // The touch leaves the accrual at block 100 with the remainder of the 99 blocks.
                let after = position(ALICE, side);
                assert_eq!(after.accrual.remainder, remainder, "{name}");
                assert_eq!(after.accrual.last_accrued, 100, "{name}");

                // The next scheduled charge accrues the 261 blocks since at the rate then.
                run_to(1 + INTERVAL);
                let (next, _) = model_accrue(notional(&after), rate_of(&after), 261, remainder);
                assert_eq!(charges(), vec![(side, next, rate_of(&after))], "{name}");
            }
            healthy();
        });
    }
}

/// Puts the short or long of Alice past `u = 1` at slow prices seeded here, without a touch:
/// a short owes 1.5 times what it holds at 0.15 (0.01 TAO of collateral), and a long holds 3
/// TAO over its alpha at 0.05. Each leaves a period's interest under the collateral.
fn stressed(side: Side) {
    let (price, collateral) = match side {
        Side::Short => (px(15, 100), tao(1) / 100),
        Side::Long => (px(5, 100), tao(3)),
    };
    set_slow_price(SN1, price);
    let pos = position(ALICE, side);
    set_balance(
        Lending::custody_of(side, &ALICE, sn1(), pos.opened_at),
        collateral + pos.leg.proceeds() + pos.deposit,
    );
    Positions::<Test>::insert((ALICE, sn1(), side), Position { collateral, ..pos });
}

#[test]
fn a_top_up_lowers_the_rate_only_from_its_block() {
    let adds: [(Side, fn(RuntimeOrigin, NetUid, u64) -> DispatchResult); 2] = [
        (Side::Short, Lending::add_collateral),
        (Side::Long, Lending::add_long_collateral),
    ];
    for (side, add) in adds {
        live().execute_with(|| {
            assert_ok!(open(side));
            stressed(side);
            run_to(200);
            let before = position(ALICE, side);
            let high = rate_of(&before);
            assert_ok!(add(origin(), sn1(), tao(40)));
            let after = position(ALICE, side);
            let low = rate_of(&after);
            assert!(low < high / 2, "{side:?}: {low} against {high}");

            // The 199 blocks before the top-up are charged at the rate before it.
            let (first, remainder) = model_accrue(notional(&before), high, 199, 0);
            assert_eq!(charges(), vec![(side, first, high)]);
            // The 161 blocks after it are charged at the lower rate.
            run_to(1 + INTERVAL);
            let (second, _) = model_accrue(notional(&after), low, 161, remainder);
            assert_eq!(charges(), vec![(side, second, low)]);
            // One charge of the whole interval at either rate would have been a different sum.
            let whole = |rate| model_accrue(notional(&before), rate, 360, 0).0;
            assert!(whole(low) < first + second && first + second < whole(high));
            healthy();
        });
    }
}

// Split invariance (SPEC I23).

/// The pool of the split tests: 2,000,000 TAO / 16,000,000 alpha, with the slow price at
/// exactly 0.125, so that a pro-rata piece's notional is exact.
fn split_ext() -> sp_io::TestExternalities {
    let mut ext = migrated_ext();
    ext.execute_with(|| {
        set_pool(SN1, tao(2_000_000), alpha(16_000_000));
        set_slow_price(SN1, price(1, 8));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        bare_curve();
    });
    ext
}

/// Opens a short of 8,000 alpha (1,000 TAO of notional) holding 20 TAO of collateral and
/// 900 TAO of proceeds as `pieces` equal positions of different holders, runs three scheduled
/// charges, and returns each charge's rate and the total charged over the pieces.
fn charges_of_a_split_short(pieces: u64) -> Vec<(u32, u64)> {
    let mut rounds = Vec::new();
    split_ext().execute_with(|| {
        for who in 100..100 + AccountId::from(pieces) {
            set_balance(who, tao(4_000) / pieces + tao(1));
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(who),
                sn1(),
                alpha(8_000) / pieces,
                tao(4_000) / pieces,
                0
            ));
            // The piece's exact pro-rata share of the collateral and the proceeds: the sale's
            // own proceeds depend on the order of the opens.
            let key = (who, sn1(), Side::Short);
            let pos = Positions::<Test>::get(key).expect("open");
            let (collateral, proceeds) = (tao(20) / pieces, tao(900) / pieces);
            let custody = Lending::custody_of(Side::Short, &who, sn1(), pos.opened_at);
            set_balance(custody, collateral + proceeds + pos.deposit);
            let leg = Leg::Short {
                minted: alpha(8_000) / pieces,
                proceeds,
                floor: Price::from_bits(0),
            };
            Positions::<Test>::insert(
                key,
                Position {
                    collateral,
                    leg,
                    ..pos
                },
            );
        }
        healthy();
        for round in 1..=3 {
            run_to(1 + round * INTERVAL);
            assert_eq!(slow(), price(1, 8));
            let charged = charges();
            assert_eq!(charged.len() as u64, pieces);
            // Every piece pays the same rate and, to the rao, the same amount.
            let (_, amount, rate) = charged[0];
            assert!(charged.iter().all(|charge| charge.2 == rate));
            assert!(charged.iter().all(|charge| charge.1.abs_diff(amount) <= 1));
            rounds.push((rate, charged.iter().map(|charge| charge.1).sum()));
        }
        healthy();
    });
    rounds
}

#[test]
fn a_short_and_its_pro_rata_pieces_pay_the_same_rate_and_interest() {
    let whole = charges_of_a_split_short(1);
    // u = 1,000 / 920 about 1.09, stepped twice from the base APR: 2,000 -> 2,173 -> 2,361 bps.
    assert_eq!(whole[0].0, model_rate(LAUNCH, 1_000, 920));
    assert_eq!(whole[0].0, 2_361);
    assert_eq!(whole[0].1, model_accrue(tao(1_000), 2_361, INTERVAL, 0).0);
    for pieces in [10, 100] {
        let split = charges_of_a_split_short(pieces);
        for (round, (one, many)) in whole.iter().zip(&split).enumerate() {
            assert_eq!(one.0, many.0, "rate of {pieces} pieces, charge {round}");
            // Each piece floors its own charge: at most one rao apart per piece.
            assert!(
                one.1.abs_diff(many.1) <= pieces,
                "interest of {pieces} pieces, charge {round}: {} against {}",
                many.1,
                one.1
            );
        }
    }
}

#[test]
fn a_long_and_its_pro_rata_pieces_pay_the_same_rate_and_interest() {
    let curve = RateCurve {
        apr_bps: 2_000,
        k: 2,
        cap_bps: 10_000,
    };
    let slow = price(1, 16);
    // A long of 1,000 TAO of debt holding 8,000 alpha (500 TAO at the slow price) and 300 TAO.
    let piece = |pieces: u64| Position {
        collateral: tao(300) / pieces,
        deposit: 0,
        opened_at: 1u64,
        charge_at: 361,
        accrual: Accrual {
            last_accrued: 1,
            remainder: 0,
            due: 0,
        },
        leg: Leg::Long {
            locked_alpha: alpha(8_000) / pieces,
            debt: tao(1_000) / pieces,
        },
    };
    // u = 1,000 / 800 = 1.25: 2,000 * 1.25 = 2,500, then 3,125.
    let expected = model_rate(LAUNCH, 1_000, 800);
    assert_eq!(expected, 3_125);
    let mut whole = piece(1);
    let mut split = [piece(10), piece(100)];
    for round in 1..=3 {
        let now = 1 + round * INTERVAL;
        let (next, one) = whole.settle(slow, &curve, now);
        whole = next;
        for part in &mut split {
            let pieces = tao(1_000) / part.leg.notional(slow);
            let (next, many) = part.settle(slow, &curve, now);
            *part = next;
            assert_eq!(
                many.rate_bps, one.rate_bps,
                "{pieces} pieces, charge {round}"
            );
            assert!(
                one.amount.abs_diff(many.amount * pieces) <= pieces,
                "{pieces} pieces, charge {round}"
            );
        }
        if round == 1 {
            assert_eq!(one.rate_bps, expected);
            assert_eq!(
                one.amount,
                model_accrue(tao(1_000), expected, INTERVAL, 0).0
            );
        }
    }
}

// Try-state (SPEC I23).

#[test]
fn i23_holds_on_every_curve_and_fails_for_a_remainder_of_a_rao_or_more() {
    live().execute_with(|| {
        assert_ok!(open_short());
        healthy();
        // No holdings left: the rate is the cap, on the widest and the narrowest curve.
        let pos = position(ALICE, Side::Short);
        let custody = Lending::custody_of(Side::Short, &ALICE, sn1(), pos.opened_at);
        set_balance(custody, pos.deposit);
        let leg = Leg::Short {
            minted: alpha(200),
            proceeds: 0,
            floor: Price::from_bits(0),
        };
        let drained = Position {
            collateral: 0,
            leg,
            ..pos
        };
        Positions::<Test>::insert((ALICE, sn1(), Side::Short), drained);
        for (apr_bps, rate_k, rate_cap_bps) in
            [(2_000, 2, 10_000), (10_000, 8, 1_000_000), (1, 1, 1)]
        {
            LendingParamsStore::<Test>::mutate(|p| {
                (p.apr_bps, p.rate_k, p.rate_cap_bps) = (apr_bps, rate_k, rate_cap_bps);
            });
            let curve = LendingParamsStore::<Test>::get().rate_curve(0);
            assert_eq!(drained.rate_bps(slow(), &curve), rate_cap_bps);
            healthy();
        }

        let mut broken = drained;
        broken.accrual.remainder = DEN;
        Positions::<Test>::insert((ALICE, sn1(), Side::Short), broken);
        assert_eq!(
            Lending::do_try_state(),
            Err(sp_runtime::TryRuntimeError::Other(
                "I23: accrual remainder is a rao or more"
            ))
        );
        broken.accrual.remainder = DEN - 1;
        Positions::<Test>::insert((ALICE, sn1(), Side::Short), broken);
        healthy();
    });
}
