//! The floor a mint stores (SPEC 1.8), the four mint gates (SPEC 1.9) and the yield floor of
//! the rate (SPEC section 1 item 2).

use frame_support::{assert_noop, assert_ok, dispatch::DispatchResult};
use sp_runtime::DispatchError;
use subtensor_runtime_common::NetUid;

use super::mock::*;
use crate::{
    Error, LendingParamsStore, LendingPoolInterface, Positions, ShortParamsStore,
    math::{
        curve::{ConstantProduct, Curve, PoolState},
        fixed::{BPS, Price, scale_price_floor, weighted_price_floor},
    },
    params::RAO,
    types::{Leg, Side},
};

const ALICE: AccountId = 1;
const SN1: u16 = 1;
const SN2: u16 = 2;
/// Subnet 1's pool: spot and slow price 0.1.
const POOL: (u64, u64) = (5_000 * RAO, 50_000 * RAO);
/// The alpha every mint of these tests sells and the collateral it brings.
const Q: u64 = 200 * RAO;
const COLLATERAL: u64 = 200 * RAO;

fn sn1() -> NetUid {
    NetUid::from(SN1)
}

/// Subnet 1 at [`POOL`] beside subnet 2 (0.5) and [`CHEAPEST`] (0.001), shorting on and Alice
/// funded.
fn live() -> sp_io::TestExternalities {
    let mut ext = migrated_ext();
    ext.execute_with(|| {
        set_pool(SN1, POOL.0, POOL.1);
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        set_balance(ALICE, 10_000 * RAO);
    });
    ext
}

fn open() -> DispatchResult {
    Lending::open_short(RuntimeOrigin::signed(ALICE), sn1(), Q, COLLATERAL, 0)
}

fn increase() -> DispatchResult {
    Lending::increase_short(RuntimeOrigin::signed(ALICE), sn1(), Q, COLLATERAL, 0)
}

/// Subnet 1's pool after a sale of [`Q`] into it as it stands.
fn after_sale() -> PoolState {
    let pool = PoolState::model(FakePool::pool_tao(sn1()), FakePool::subnet_alpha_in(sn1()));
    ConstantProduct::after_sell(&pool, Q)
        .expect("the sale fits")
        .0
}

/// Subnet 1's pool alpha with all of [`Q`] in it: the sale and its fee alpha.
fn minted_into_pool() -> u64 {
    FakePool::subnet_alpha_in(sn1()) + Q
}

fn spot_after_sale() -> Price {
    ConstantProduct::spot(&after_sale())
}

/// The floor of Alice's short.
fn floor() -> Price {
    match Positions::<Test>::get((ALICE, sn1(), Side::Short))
        .expect("the short is open")
        .leg
    {
        Leg::Short { floor, .. } => floor,
        Leg::Long { .. } => unreachable!("a short"),
    }
}

/// The lowest price whose `kept_bps` share reaches `target`: `floor(p * kept) == target`.
fn reaching(target: Price, kept_bps: u128) -> Price {
    let reaching = Price::from_bits((target.to_bits() * BPS).div_ceil(kept_bps));
    assert_eq!(scale_price_floor(reaching, kept_bps, BPS), Some(target));
    reaching
}

/// The least step of a price that moves its `kept_bps` share: two bits, for any share of a
/// half or more.
fn past(limit: Price) -> Price {
    Price::from_bits(limit.to_bits() + 2)
}

/// Both mint calls and both quotes refuse with `error` and change nothing. Alice holds a short
/// when `held`; without one only the open and its quote are tried.
fn assert_mint_refused(error: Error<Test>, held: bool) {
    let error = DispatchError::from(error);
    assert_noop!(
        open(),
        if held {
            Error::<Test>::PositionExists.into()
        } else {
            error
        }
    );
    if !held {
        assert_eq!(Lending::quote_open_short(sn1(), Q), Err(error));
        return;
    }
    assert_noop!(increase(), error);
    assert_eq!(Lending::quote_increase_short(&ALICE, sn1(), Q), Err(error));
}

// --- The floor ---

#[test]
fn the_floor_is_the_discounted_lowest_slow_price_of_the_other_subnets() {
    live().execute_with(|| {
        let d = ShortParamsStore::<Test>::get().floor_discount_bps;
        assert_eq!(d, 500);
        let discounted = |slow| scale_price_floor(slow, 9_500, BPS).expect("fits");
        // The cheapest other subnet sets it, whatever the subnet's own price is.
        assert_eq!(
            Lending::mint_floor(sn1(), d),
            discounted(FakePool::slow_price(NetUid::from(CHEAPEST)))
        );
        // The cheapest subnet's own price is not in its floor: the next one up is subnet 1.
        assert_eq!(
            Lending::mint_floor(NetUid::from(CHEAPEST), d),
            discounted(FakePool::slow_price(sn1()))
        );
        // Subnet 1 falling below every other does not lower its own floor.
        set_slow_price(SN1, px(1, 1_000_000));
        assert_eq!(
            Lending::mint_floor(sn1(), d),
            discounted(FakePool::slow_price(NetUid::from(CHEAPEST)))
        );
        // No discount: the lowest slow price itself.
        assert_eq!(
            Lending::mint_floor(sn1(), 0),
            FakePool::slow_price(NetUid::from(CHEAPEST))
        );
    });
}

#[test]
fn the_only_live_subnet_has_no_floor() {
    new_test_ext().execute_with(|| {
        set_pool(SN1, POOL.0, POOL.1);
        assert_eq!(Lending::mint_floor(sn1(), 500), Price::from_bits(0));
    });
}

#[test]
fn an_open_stores_its_floor_and_the_quote_reports_it() {
    live().execute_with(|| {
        let expected = Lending::mint_floor(sn1(), 500);
        assert!(expected > Price::from_bits(0));
        let quote = Lending::quote_open_short(sn1(), Q).expect("quote");
        assert_eq!(quote.floor, expected);
        assert_eq!(quote.spot_after, spot_after_sale());
        assert_ok!(open());
        assert_eq!(floor(), expected);
    });
}

#[test]
fn an_increase_blends_the_floors_by_size_and_a_partial_close_keeps_the_floor() {
    live().execute_with(|| {
        assert_ok!(open());
        let first = floor();
        // The cheapest other subnet is now worth twenty times more, and the increase is half
        // the size of the open.
        set_slow_price(CHEAPEST, px(2, 100));
        let second = Lending::mint_floor(sn1(), 500);
        assert!(second > first);
        let quote = Lending::quote_increase_short(&ALICE, sn1(), Q / 2).expect("quote");
        assert_eq!(quote.floor, second);
        assert_ok!(Lending::increase_short(
            RuntimeOrigin::signed(ALICE),
            sn1(),
            Q / 2,
            COLLATERAL,
            0
        ));
        let blended = weighted_price_floor(first, Q, second, Q / 2);
        assert_eq!(floor(), blended);
        assert!(first < blended && blended < second);
        // Two thirds of the first floor and one third of the second, to the rounding.
        let exact = (2 * first.to_bits() + second.to_bits()) / 3;
        assert!(exact - blended.to_bits() <= 1);

        // A partial close and a later change of the other subnets leave it.
        set_slow_price(CHEAPEST, px(1, 1_000));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(ALICE),
            sn1(),
            Q,
            u64::MAX
        ));
        assert_eq!(floor(), blended);
    });
}

// --- Gate (a): the prune candidate ---

#[test]
fn the_subnet_deregistration_would_take_now_cannot_mint() {
    live().execute_with(|| {
        set_prune_candidate(Some(SN1));
        assert_mint_refused(Error::<Test>::SubnetIsPruneCandidate, false);
        // Another subnet being the candidate does not gate this one, nor does none.
        set_prune_candidate(Some(SN2));
        assert_ok!(open());
        set_prune_candidate(Some(SN1));
        assert_mint_refused(Error::<Test>::SubnetIsPruneCandidate, true);
        set_prune_candidate(None);
        assert_ok!(increase());
    });
}

// --- Gate (b): the spot after the sale against the floor ---

#[test]
fn a_mint_may_leave_the_spot_at_its_floor_and_not_below() {
    live().execute_with(|| {
        // The lowest other slow price whose discounted value is the spot the sale leaves.
        let at_limit = reaching(spot_after_sale(), 9_500);
        set_slow_price(CHEAPEST, past(at_limit));
        assert!(Lending::mint_floor(sn1(), 500) > spot_after_sale());
        assert_mint_refused(Error::<Test>::SpotBelowFloor, false);

        set_slow_price(CHEAPEST, at_limit);
        assert_eq!(Lending::mint_floor(sn1(), 500), spot_after_sale());
        assert_ok!(Lending::quote_open_short(sn1(), Q));
        assert_ok!(open());
        assert_eq!(floor(), spot_price(sn1()));

        // The same limit binds an increase, at the spot its own sale leaves.
        let at_limit = reaching(spot_after_sale(), 9_500);
        set_slow_price(CHEAPEST, past(at_limit));
        assert_mint_refused(Error::<Test>::SpotBelowFloor, true);
        set_slow_price(CHEAPEST, at_limit);
        assert_ok!(increase());
    });
}

// --- Gate (c): the spot after the sale against the subnet's own slow price ---

#[test]
fn a_mint_may_leave_the_spot_the_gap_below_the_slow_price_and_not_further() {
    live().execute_with(|| {
        assert_eq!(ShortParamsStore::<Test>::get().spot_gap_bps, 1_500);
        // The lowest slow price of subnet 1 that the spot after the sale is exactly 15% below.
        let at_limit = reaching(spot_after_sale(), 8_500);
        set_slow_price(SN1, past(at_limit));
        assert_mint_refused(Error::<Test>::SpotBelowSlowPrice, false);

        set_slow_price(SN1, at_limit);
        assert_ok!(Lending::quote_open_short(sn1(), Q));
        assert_ok!(open());

        let at_limit = reaching(spot_after_sale(), 8_500);
        set_slow_price(SN1, past(at_limit));
        assert_mint_refused(Error::<Test>::SpotBelowSlowPrice, true);
        set_slow_price(SN1, at_limit);
        assert_ok!(increase());
    });
}

#[test]
fn the_gap_follows_its_parameter() {
    live().execute_with(|| {
        // The pool trades 10% under its slow price.
        set_slow_price(
            SN1,
            scale_price_floor(spot_price(sn1()), 10, 9).expect("fits"),
        );
        assert_ok!(Lending::quote_open_short(sn1(), Q));
        ShortParamsStore::<Test>::mutate(|p| p.spot_gap_bps = 1_000);
        assert_mint_refused(Error::<Test>::SpotBelowSlowPrice, false);
        // The widest gap gates nothing.
        ShortParamsStore::<Test>::mutate(|p| p.spot_gap_bps = BPS as u32);
        set_slow_price(SN1, px(1_000, 1));
        assert_eq!(
            Lending::quote_open_short(sn1(), Q).map(|quote| quote.spot_after),
            Ok(spot_after_sale())
        );
    });
}

// --- Gate (d): pool alpha against outside alpha on a legacy subnet ---

#[test]
fn a_legacy_subnet_mints_up_to_as_much_alpha_in_its_pool_as_outside_it() {
    live().execute_with(|| {
        set_legacy_alpha_out(SN1, Some(minted_into_pool() - 1));
        assert_mint_refused(Error::<Test>::PoolAlphaExceedsOutside, false);

        set_legacy_alpha_out(SN1, Some(minted_into_pool()));
        assert_ok!(Lending::quote_open_short(sn1(), Q));
        assert_ok!(open());

        set_legacy_alpha_out(SN1, Some(minted_into_pool() - 1));
        assert_mint_refused(Error::<Test>::PoolAlphaExceedsOutside, true);
        set_legacy_alpha_out(SN1, Some(minted_into_pool()));
        assert_ok!(increase());
    });
}

#[test]
fn a_subnet_off_the_legacy_rule_mints_with_any_alpha_outside_its_pool() {
    live().execute_with(|| {
        // Another subnet on the legacy rule with nothing outside its pool gates only itself.
        set_pool(SN2, 5_000 * RAO, 10_000 * RAO);
        set_legacy_alpha_out(SN2, Some(0));
        assert_eq!(FakePool::legacy_alpha_out(sn1()), None);
        assert_ok!(open());
        assert_ok!(increase());
        assert_eq!(
            Lending::quote_open_short(NetUid::from(SN2), 50 * RAO),
            Err(Error::<Test>::PoolAlphaExceedsOutside.into())
        );
    });
}

#[test]
fn the_gates_are_checked_in_their_order_and_only_mints_run_them() {
    live().execute_with(|| {
        assert_ok!(open());
        // Every gate closed: the first one answers.
        set_prune_candidate(Some(SN1));
        set_slow_price(CHEAPEST, px(1, 1));
        set_slow_price(SN1, px(1, 1));
        set_legacy_alpha_out(SN1, Some(0));
        assert_mint_refused(Error::<Test>::SubnetIsPruneCandidate, true);
        set_prune_candidate(None);
        assert_mint_refused(Error::<Test>::SpotBelowFloor, true);
        set_slow_price(CHEAPEST, px(1, 1_000));
        assert_mint_refused(Error::<Test>::SpotBelowSlowPrice, true);
        set_slow_price(SN1, px(1, 10));
        assert_mint_refused(Error::<Test>::PoolAlphaExceedsOutside, true);

        // Closing and adding collateral pass every gate.
        set_prune_candidate(Some(SN1));
        set_slow_price(CHEAPEST, px(1, 1));
        assert_ok!(Lending::add_collateral(
            RuntimeOrigin::signed(ALICE),
            sn1(),
            RAO
        ));
        assert_ok!(Lending::quote_close_short(&ALICE, sn1(), Q));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(ALICE),
            sn1(),
            Q,
            u64::MAX
        ));
    });
}

// --- The yield floor of the rate ---

fn rate_floor() -> u32 {
    Lending::market_view(sn1()).expect("live").rate_floor_bps
}

#[test]
fn the_rate_floor_is_the_base_rate_or_the_staker_yield_plus_the_margin() {
    live().execute_with(|| {
        let p = LendingParamsStore::<Test>::get();
        assert_eq!((p.apr_bps, p.yield_margin_bps), (2_000, 500));
        // An empty subnet yields nothing: the base rate.
        assert_eq!(rate_floor(), 2_000);
        // Up to a yield of `apr - m` the base rate holds; one bp more and the yield sets it.
        set_staker_yield(SN1, 1_500);
        assert_eq!(rate_floor(), 2_000);
        set_staker_yield(SN1, 1_501);
        assert_eq!(rate_floor(), 2_001);
        set_staker_yield(SN1, 4_000);
        assert_eq!(rate_floor(), 4_500);
        // The yield is the subnet's own.
        assert_eq!(
            Lending::market_view(NetUid::from(SN2))
                .expect("live")
                .rate_floor_bps,
            2_000
        );
        // The margin is a parameter.
        set_live_lending(|p| p.yield_margin_bps = 0);
        assert_eq!(rate_floor(), 4_000);
    });
}

#[test]
fn the_rate_floor_never_exceeds_the_rate_cap() {
    live().execute_with(|| {
        let cap = LendingParamsStore::<Test>::get().rate_cap_bps;
        set_staker_yield(SN1, cap - 500);
        assert_eq!(rate_floor(), cap);
        for y in [cap - 499, cap, 10 * cap, u32::MAX] {
            set_staker_yield(SN1, y);
            assert_eq!(rate_floor(), cap);
            let curve = Lending::rate_curve(sn1(), &LendingParamsStore::<Test>::get());
            assert_eq!((curve.apr_bps, curve.cap_bps), (cap, cap));
        }
    });
}

/// The collateral a fresh short has left after `blocks` blocks on a subnet yielding `y`.
fn collateral_after(y: u32, blocks: u64) -> u64 {
    live().execute_with(|| {
        set_staker_yield(SN1, y);
        assert_ok!(open());
        run_to(blocks);
        // A touch settles the interest accrued so far.
        assert_ok!(Lending::add_collateral(
            RuntimeOrigin::signed(ALICE),
            sn1(),
            1
        ));
        Positions::<Test>::get((ALICE, sn1(), Side::Short))
            .expect("the short is open")
            .collateral
    })
}

#[test]
fn a_short_pays_the_yield_floor_and_not_the_base_rate_on_a_yielding_subnet() {
    let paid = |y| COLLATERAL + 1 - collateral_after(y, 7_200);
    let (base, at_base, doubled) = (paid(0), paid(1_500), paid(3_500));
    assert!(base > 0);
    assert_eq!(at_base, base);
    // A 40% floor against a 20% one: twice the interest, to the rounding of each charge.
    assert!(doubled.abs_diff(2 * base) <= 2, "{doubled} vs {base}");
}
