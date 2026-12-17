//! Property tests of the whole pallet.
//!
//! The first runs random sequences of opens, closes, price moves, parameter changes
//! and blocks, of shorts and longs, on several subnets. After every step the state
//! invariants hold, and the step's events account for every change of alpha issuance, of
//! TAO issuance and of the residual book (invariants 1 to 10 of the shorts, 1 to 9 of the
//! longs).
//!
//! The others take one rule each on random pools, prices and sizes: the cover of an open, the
//! open-interest cap on the live pool, and the buy-back of a default.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{
    assert_noop, assert_ok,
    storage::{TransactionOutcome, with_transaction},
};
use pallet_subtensor::SubnetAlphaIn;
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::types::ShortKind;
use crate::{
    Error, Event, LendingParamsStore, LongParamsStore, ShortParamsStore,
    math::{short_cover, value_floor, within_share},
    params::{LendingParams, LongParams, ShortParams},
    positions::Fee,
};

/// What the model expects of one subnet.
#[derive(Clone, Copy)]
struct Expected {
    alpha_issuance: u64,
    residual: u64,
}

/// How often each end of a position was seen in a run: the run must reach them all to mean
/// anything.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    short_opens: u32,
    short_ends: u32,
    long_opens: u32,
    long_closes: u32,
    long_defaults: u32,
    long_expiries: u32,
    long_charges: u32,
}

fn run(seed: u64, steps: u32) -> Seen {
    run_with(seed, steps, ShortKind::Mint)
}

/// [`run`] with shorts of `kind`. A lift-funded short mints nothing and burns nothing: its
/// open, its end and its default leave alpha issuance where it was, and leave no residual.
fn run_with(seed: u64, steps: u32, kind: ShortKind) -> Seen {
    let minted = u64::from(kind == ShortKind::Mint);
    let mut seen = Seen::default();
    new_test_ext().execute_with(|| {
        crate::ShortFunding::<Test>::put(kind);
        // Every other sequence runs on a chain with ordinary block hashes: its charges
        // and its ends fire at blocks the sequence does not choose.
        OrdinaryHashes::set(seed % 2 == 1);
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let subnets = [lending_subnet(), another_subnet(1), another_subnet(2)];
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        let traders: Vec<U256> = (0..8).map(trader).collect();
        // Every trader has stake on every subnet, for the collateral of its longs.
        for netuid in subnets {
            for who in &traders {
                give_stake(*who, long_hotkey(), netuid, START_STAKE);
            }
        }
        let mut expected: Vec<Expected> = subnets
            .iter()
            .map(|netuid| Expected {
                alpha_issuance: alpha_issuance(*netuid),
                residual: 0,
            })
            .collect();
        let mut tao_issued = tao_issuance();

        for step in 0..steps {
            let index = rng.range(0, 2) as usize;
            let netuid = subnets[index];
            let who = traders[rng.range(0, 7) as usize];
            System::reset_events();
            match rng.range(0, 123) {
                // Open a long: a lift around the room the cap leaves and around what the
                // trader's stake covers, with most or all of that stake as collateral.
                100..=111 => {
                    // The price moves of this test can make the pool's alpha a thousand
                    // times what it was. A trader's stake keeps up with it: at least a
                    // twentieth of the pool's alpha.
                    let target = pool_alpha(netuid) / 20;
                    let short_of = target.saturating_sub(stake(who, netuid));
                    if short_of > 0 {
                        give_stake(who, long_hotkey(), netuid, short_of);
                        expected[index].alpha_issuance += short_of;
                    }
                    let room = Lending::market_view(netuid).unwrap().long_cap_room;
                    let staked = stake(who, netuid);
                    // About the lift the stake covers: the dump cover is about twice the
                    // lifted share of all the alpha there is.
                    let covered = u128::from(pool_tao(netuid)) * u128::from(staked)
                        / (2 * u128::from(alpha_issuance(netuid)).max(1));
                    let lift = (room / 100 * rng.range(1, 110))
                        .min(covered as u64 / 100 * rng.range(20, 105))
                        .max(RAO);
                    let collateral = if rng.chance(60) {
                        staked
                    } else {
                        staked / 100 * rng.range(30, 100)
                    };
                    let had = long(who, netuid).is_some();
                    let quote = Lending::quote_open_long(netuid, lift, collateral);
                    let staked = stake(who, netuid);
                    let alpha = alpha_issuance(netuid);
                    let price = spot(netuid);
                    let opened = open_long(who, netuid, lift, collateral);
                    if let Err(error) = opened {
                        if let Err(quote_error) = quote {
                            assert!(
                                error == quote_error
                                    || error == crate::Error::<Test>::PositionExists.into()
                                    || error == crate::Error::<Test>::TooManyPositions.into(),
                                "seed {seed}"
                            );
                        }
                    } else {
                        assert!(!had);
                        let quote = quote.expect("an open that worked was quotable");
                        let params = LongParamsStore::<Test>::get();
                        // Invariant 3 of the longs: the collateral and the lifted alpha
                        // reach the dump cover of the lift.
                        assert!(
                            collateral + quote.lifted_alpha >= quote.required_alpha,
                            "seed {seed}"
                        );
                        // Invariant 4 of the longs.
                        assert!(
                            within_share(
                                u128::from(lift_total(netuid)),
                                pool_tao(netuid),
                                params.max_long_share_bps
                            ),
                            "seed {seed} step {step}"
                        );
                        assert_eq!(stake(who, netuid), staked - collateral, "seed {seed}");
                        // The lift does not move the price, but for its rounding.
                        let moved = spot(netuid).to_num::<f64>() / price.to_num::<f64>() - 1.0;
                        assert!(moved.abs() < 1e-6, "seed {seed} step {step}: {moved}");
                    }
                    // Invariant 5 of the longs.
                    assert_eq!(alpha_issuance(netuid), alpha, "seed {seed}");
                }
                // Interest has eaten nearly all of the collateral of a long, as a long run
                // of charges at a high rate leaves it. The alpha of a long is on the
                // pallet's books only, so the test writes the books. The next charge of
                // such a long sells what is left and defaults it.
                117..=121 => {
                    crate::LongPositions::<Test>::mutate(netuid, who, |pos| {
                        if let Some(pos) = pos {
                            let left = pos.collateral.min(rng.range(1, 5_000));
                            crate::LongCollateralTotal::<Test>::mutate(netuid, |total| {
                                *total -= pos.collateral - left;
                            });
                            pos.collateral = left;
                        }
                    });
                }
                // Close a long. The quote is the close.
                112..=116 => {
                    let quote = Lending::quote_close_long(&who, netuid);
                    let pool = (pool_tao(netuid), pool_alpha(netuid));
                    let staked = stake(who, netuid);
                    let closed = Lending::close_long(RuntimeOrigin::signed(who), netuid);
                    assert_eq!(closed.is_ok(), quote.is_ok(), "seed {seed}");
                    if let Ok(quote) = quote {
                        // Invariant 13 of the longs: the lifted reserves are back, on
                        // top of what the sale for the interest did. That sale put its
                        // alpha into the pool and took out the TAO that was burned, and
                        // the TAO of the swap fee.
                        assert_eq!(
                            pool_alpha(netuid),
                            pool.1 + quote.lifted_alpha + quote.alpha_sold,
                            "seed {seed}"
                        );
                        let tao = pool.0 + quote.lifted_tao - quote.interest_burned;
                        assert!(
                            pool_tao(netuid) <= tao
                                && pool_tao(netuid) + quote.interest_burned / 100 + 1 >= tao,
                            "seed {seed}"
                        );
                        assert_eq!(
                            stake(who, netuid),
                            staked + quote.collateral_returned,
                            "seed {seed}"
                        );
                    }
                }
                // Root changes the long parameters.
                122..=123 => {
                    assert_ok!(Lending::set_long_params(
                        RuntimeOrigin::root(),
                        LongParams {
                            dump_cover_bps: rng.range(0, 30_000) as u32,
                            max_long_share_bps: rng.range(50, 3_000) as u32,
                            max_long_duration_blocks: rng.range(7_200, 40_000) as u32,
                            ..LongParamsStore::<Test>::get()
                        }
                    ));
                }
                // Open, with a collateral around what the cover needs.
                0..=29 => {
                    let q = rng.range(60, 2_500) * RAO;
                    let quote = Lending::quote_open_short(netuid, q);
                    let collateral = match &quote {
                        Ok(quote) => {
                            quote.min_collateral * rng.range(90, 160) / 100 + rng.range(0, 3)
                        }
                        Err(_) => rng.range(0, 500) * RAO,
                    };
                    let had = position(who, netuid).is_some();
                    // The open is the first trade of its block: the pool the quote read
                    // is the pool the block began with.
                    begin_block_on(netuid);
                    let pool_before = pool_tao(netuid);
                    let spot_before = spot(netuid);
                    let opened =
                        Lending::open_short(RuntimeOrigin::signed(who), netuid, q, collateral, 0);
                    if let Err(error) = opened {
                        if let Err(quote_error) = quote {
                            // The quote's error is the open's, unless an earlier check of
                            // the caller came first.
                            assert!(
                                error == quote_error
                                    || error == crate::Error::<Test>::PositionExists.into()
                                    || error == crate::Error::<Test>::TooManyPositions.into(),
                                "seed {seed}"
                            );
                        }
                    } else {
                        assert!(!had);
                        let short = ShortParamsStore::<Test>::get();
                        let pos = position(who, netuid).unwrap();
                        // Invariant 4, at the price before the short's sale.
                        let cover =
                            short_cover(pos.q, pos.proceeds, spot_before, short.cover_bps).unwrap();
                        assert!(pos.collateral + pos.proceeds >= cover, "seed {seed}");
                        // Invariant 5: counted L + P on the pool TAO of the start of the
                        // block, less the proceeds of this sale, including closes earlier
                        // in this block.
                        let counted = u128::from(books(netuid).2)
                            .saturating_add(u128::from(crate::ShortLiftTotal::<Test>::get(netuid)))
                            .saturating_add(u128::from(
                                crate::ShortClosedCountedThisBlock::<Test>::get(netuid),
                            ));
                        assert!(
                            within_share(
                                counted,
                                pool_before - pos.proceeds,
                                short.max_short_share_bps
                            ),
                            "seed {seed} step {step}"
                        );
                    }
                }
                // A few blocks pass.
                30..=39 => step_lending(rng.range(1, 5)),
                40..=52 => {
                    let quote = Lending::quote_close_short(&who, netuid);
                    let closed = Lending::close_short(RuntimeOrigin::signed(who), netuid, u64::MAX);
                    assert_eq!(closed.is_ok(), quote.is_ok(), "seed {seed}");
                }
                // The pool's price moves: alpha leaves or enters the reserve.
                53..=62 => {
                    let alpha = pool_alpha(netuid);
                    let moved = alpha / 100 * rng.range(60, 160);
                    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(moved));
                    expected[index].alpha_issuance = expected[index].alpha_issuance - alpha + moved;
                }
                // A large move of the price: a pump or a crash.
                63..=70 => {
                    let alpha = pool_alpha(netuid);
                    // Within a thousandth and a thousand times the standard pool's alpha.
                    let moved = (u128::from(alpha) * u128::from(rng.range(25, 400)) / 100).clamp(
                        u128::from(POOL_ALPHA / 1_000),
                        u128::from(POOL_ALPHA) * 1_000,
                    ) as u64;
                    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(moved));
                    expected[index].alpha_issuance = expected[index].alpha_issuance - alpha + moved;
                }
                // Root changes a parameter.
                71..=75 => {
                    assert_ok!(Lending::set_short_params(
                        RuntimeOrigin::root(),
                        ShortParams {
                            cover_bps: rng.range(10_000, 60_000) as u32,
                            max_short_share_bps: rng.range(50, 3_000) as u32,
                            max_short_duration_blocks: rng.range(7_200, 40_000) as u32,
                        }
                    ));
                    let mut lending = LendingParamsStore::<Test>::get();
                    lending.charge_interval_blocks = rng.range(1, 3_000) as u32;
                    lending.apr_bps = rng.range(100, 9_000) as u32;
                    lending.rate_cap_bps = lending.rate_cap_bps.max(lending.apr_bps);
                    assert_ok!(Lending::set_lending_params(
                        RuntimeOrigin::root(),
                        lending.clone()
                    ));
                    // Short base tracks measured yield, not apr_bps. Keep the EMA in lockstep
                    // with the random APR so InterestCharged stays in the invariant band.
                    for netuid in subnets {
                        set_measured_yield(netuid, lending.apr_bps);
                    }
                }
                // Blocks pass: a few with every hook run, or a jump.
                76..=89 => step_lending(rng.range(1, 30)),
                _ => jump_lending_to(System::block_number() + rng.range(100, 9_000)),
            }

            // The step's events account for every change of issuance and of the books.
            for event in lending_events() {
                let at = |netuid: NetUid| subnets.iter().position(|n| *n == netuid).unwrap();
                match event {
                    Event::PositionOpened { netuid, q, .. } => {
                        expected[at(netuid)].alpha_issuance += minted * q;
                        seen.short_opens += 1;
                    }
                    Event::PositionClosed { netuid, alpha, .. } => {
                        expected[at(netuid)].alpha_issuance -= minted * alpha;
                        seen.short_ends += 1;
                    }
                    Event::LongOpened { .. } => seen.long_opens += 1,
                    Event::LongClosed { .. } => seen.long_closes += 1,
                    Event::ShortDefaulted {
                        netuid,
                        alpha_bought,
                        residual_alpha,
                        residual_burned,
                        ..
                    } => {
                        expected[at(netuid)].alpha_issuance -=
                            minted * (alpha_bought + residual_burned);
                        expected[at(netuid)].residual += residual_alpha;
                        assert!(
                            minted == 1 || (residual_alpha == 0 && residual_burned == 0),
                            "seed {seed}"
                        );
                        seen.short_ends += 1;
                    }
                    // An expiry buys all of `q` back and writes nothing off.
                    Event::ShortExpired {
                        netuid,
                        alpha_bought,
                        ..
                    } => {
                        expected[at(netuid)].alpha_issuance -= minted * alpha_bought;
                        seen.short_ends += 1;
                    }
                    // The chain's end of a short burns its buy-back's TAO above its
                    // proceeds, out of the pool (the anti-squeeze cap).
                    Event::ShortSqueezeBurned { tao, .. } => {
                        tao_issued -= tao;
                    }
                    // The interest of a short is burned as TAO, and burns no alpha.
                    Event::InterestCharged { tao, rate_bps, .. } => {
                        tao_issued -= tao;
                        assert!((100..=10_000_000).contains(&rate_bps));
                    }
                    Event::LongInterestCharged {
                        burned, rate_bps, ..
                    } => {
                        seen.long_charges += 1;
                        tao_issued -= burned;
                        // Invariant 9 of the shorts and 8 of the longs. A rate change that
                        // is waiting may be live by now.
                        assert!((100..=1_000_000).contains(&rate_bps));
                    }
                    // A default of a long keeps or refunds all of its collateral, and
                    // burns nothing but the interest its charge reported.
                    Event::LongDefaulted {
                        alpha_kept,
                        alpha_refunded,
                        ..
                    } => {
                        assert!(alpha_kept.checked_add(alpha_refunded).is_some());
                        seen.long_defaults += 1;
                    }
                    Event::LongExpired {
                        alpha_kept,
                        alpha_refunded,
                        ..
                    } => {
                        assert!(alpha_kept.checked_add(alpha_refunded).is_some());
                        seen.long_expiries += 1;
                    }
                    _ => {}
                }
            }
            for (index, netuid) in subnets.iter().enumerate() {
                // Invariant 6.
                assert_eq!(
                    alpha_issuance(*netuid),
                    expected[index].alpha_issuance,
                    "seed {seed} step {step}"
                );
                assert_eq!(books(*netuid).1, expected[index].residual, "seed {seed}");
            }
            // Invariant 7.
            assert_eq!(tao_issuance(), tao_issued, "seed {seed} step {step}");
            // Invariants 1, 2, 3, 8, 9, 10 and 13 of the shorts; 1, 2, 7, 8, 9 and 11 of the
            // longs.
            assert_invariants();
        }
    });
    seen
}

#[test]
fn property_random_sequences_keep_every_invariant() {
    for seed in 1..=16 {
        run(seed, 250);
    }
}

#[test]
fn property_random_sequences_with_lift_funded_shorts_keep_every_invariant() {
    for seed in 1..=16 {
        run_with(seed, 250, ShortKind::Lift);
    }
}

#[test]
fn property_a_long_sequence_with_lift_funded_shorts_keeps_every_invariant() {
    let seen = run_with(0xC0FFEE, 2_500, ShortKind::Lift);
    assert!(seen.short_opens > 20 && seen.short_ends > 20, "{seen:?}");
}

#[test]
fn property_a_long_sequence_keeps_every_invariant() {
    let seen = run(0xC0FFEE, 2_500);
    // The run reached every way a position of either side ends.
    assert!(seen.short_opens > 20 && seen.short_ends > 20, "{seen:?}");
    assert!(seen.long_opens > 100 && seen.long_charges > 50, "{seen:?}");
    assert!(
        seen.long_closes > 5 && seen.long_defaults > 2 && seen.long_expiries > 20,
        "{seen:?}"
    );
}

/// The seed of one scenario of a property test.
fn scenario(seed: u64) -> Rng {
    Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
}

/// A lending subnet on a pool of a random weight, with the smallest minimum size, the
/// open-interest cap at `share_bps` and the cover multiple at `cover_bps`.
fn random_market(rng: &mut Rng, cover_bps: u32, share_bps: u32) -> NetUid {
    let weights = [20, 35, 50, 65, 80];
    let netuid = lending_subnet_weighted(weights[rng.range(0, 4) as usize]);
    assert_ok!(Lending::set_short_params(
        RuntimeOrigin::root(),
        ShortParams {
            cover_bps,
            max_short_share_bps: share_bps,
            ..ShortParams::default()
        }
    ));
    assert_ok!(Lending::set_lending_params(
        RuntimeOrigin::root(),
        LendingParams {
            min_notional: RAO / 10,
            ..LendingParams::default()
        }
    ));
    netuid
}

/// Multiplies the spot price of `netuid` by `percent`%, by the pool's alpha reserve.
fn move_price(netuid: NetUid, percent: u64) {
    let alpha = u128::from(pool_alpha(netuid)) * 100 / u128::from(percent);
    SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha as u64));
    begin_block_on(netuid);
}

fn open(who: U256, netuid: NetUid, q: u64, collateral: u64) -> Result<(), DispatchError> {
    Lending::open_short(RuntimeOrigin::signed(who), netuid, q, collateral, 0)
}

// Invariant 4, as a property. For any pool weight, any pool price, any cover multiple and any
// size: the cover is the formula on the price before the short's sale and on the sale's own
// proceeds, an open one rao under it is refused, and an open at it succeeds.
#[test]
fn property_an_open_needs_exactly_its_cover_for_any_price_size_and_multiple() {
    for seed in 1..=60 {
        new_test_ext().execute_with(|| {
            let mut rng = scenario(seed);
            let cover_bps = rng.range(10_000, 100_000) as u32;
            let netuid = random_market(&mut rng, cover_bps, 10_000);
            // A price between a fifth of the standard pool's and five times it.
            move_price(netuid, rng.range(20, 500));
            let spot_before = spot(netuid);
            let q = rng.range(200, 3_000) * RAO;
            let who = trader(seed);

            let quote = Lending::quote_open_short(netuid, q).expect("the open is quotable");
            let notional = value_floor(q, spot_before);
            // The sale pays less than the debt at the price before it.
            assert!(quote.proceeds < notional, "seed {seed}");
            // `M * max(P, floor(q * spot))`, rounded up.
            let cover = (u128::from(cover_bps) * u128::from(quote.proceeds.max(notional)))
                .div_ceil(10_000) as u64;
            assert_eq!(quote.notional, notional, "seed {seed}");
            assert_eq!(quote.cover, cover, "seed {seed}");
            assert_eq!(
                short_cover(q, quote.proceeds, spot_before, cover_bps),
                Some(cover)
            );
            assert_eq!(quote.min_collateral, cover - quote.proceeds);

            if quote.min_collateral > 0 {
                assert_noop!(
                    open(who, netuid, q, quote.min_collateral - 1),
                    Error::<Test>::CoverageNotMet
                );
            }
            assert_ok!(open(who, netuid, q, quote.min_collateral));
            let pos = position(who, netuid).unwrap();
            assert_eq!(pos.proceeds, quote.proceeds, "seed {seed}");
            assert_eq!(pos.collateral + pos.proceeds, cover, "seed {seed}");
            assert_invariants();
        });
    }
}

/// What the open of `q` by `who` would do with the open-interest cap lifted: its counted
/// amount (`B + L`) and the pool TAO the cap reads (`min(start unchanged, live after)`).
/// Nothing is kept.
fn uncapped_sale(who: U256, netuid: NetUid, q: u64) -> (u64, u64) {
    with_transaction(|| {
        uncap(netuid);
        let start = Lending::block_start_pool(netuid)
            .map(|pool| pool.tao)
            .unwrap_or_else(|| pool_tao(netuid));
        let quote = Lending::quote_open_short(netuid, q).expect("the open is quotable");
        assert_ok!(open(who, netuid, q, quote.min_collateral));
        let pos = position(who, netuid).unwrap();
        let counted = pos.opening_tao().saturating_add(pos.lifted_tao);
        let sale = (counted, start.min(pool_tao(netuid)));
        TransactionOutcome::Rollback(Ok::<_, DispatchError>(sale))
    })
    .unwrap()
}

// Invariant 5, as a property. For any pool weight and any share: after every open the
// counted B+L total is within the share of min(start unchanged, live after the op),
// a refused open is one whose own B+L would have taken the total past it, and a refused
// open changes nothing. Each open is the first trade of its block.
#[test]
fn property_the_open_interest_cap_is_measured_on_the_block_start_pool_less_each_sale() {
    let mut refused = 0u32;
    let mut opened = 0u32;
    for seed in 1..=30 {
        new_test_ext().execute_with(|| {
            let mut rng = scenario(seed);
            let share_bps = rng.range(1, 2_000) as u32;
            let netuid = random_market(&mut rng, 10_000, share_bps);
            let mut total = 0u64;
            let mut proceeds_total = 0u64;
            let mut lifted_total = 0u64;
            for index in 0..24 {
                // The pool moves between opens.
                move_price(netuid, rng.range(80, 125));
                let q = rng.range(20, 2_000) * RAO;
                let who = trader(1_000 * seed + index);
                let before = (
                    books(netuid),
                    crate::ShortLiftTotal::<Test>::get(netuid),
                    pool_tao(netuid),
                    pool_alpha(netuid),
                );
                match Lending::quote_open_short(netuid, q) {
                    Ok(quote) => {
                        assert_ok!(open(who, netuid, q, quote.min_collateral));
                        let pos = position(who, netuid).unwrap();
                        proceeds_total += pos.proceeds;
                        // The cap counts the protected principal plus L (update 48).
                        total =
                            total.saturating_add(pos.opening_tao().saturating_add(pos.lifted_tao));
                        lifted_total += pos.lifted_tao;
                        assert_eq!(books(netuid).2, proceeds_total);
                        assert_eq!(crate::ShortLiftTotal::<Test>::get(netuid), lifted_total);
                        assert_eq!(Lending::short_cap_counted(netuid), u128::from(total));
                        // Denominator: min(start-of-block unchanged, live after) (update 49).
                        let start = Lending::block_start_pool(netuid)
                            .map(|pool| pool.tao)
                            .unwrap_or(before.2);
                        let pool = start.min(pool_tao(netuid));
                        assert!(
                            u128::from(total) * 10_000 <= u128::from(share_bps) * u128::from(pool),
                            "seed {seed} open {index}"
                        );
                        assert!(within_share(u128::from(total), pool, share_bps));
                        opened += 1;
                    }
                    Err(error) => {
                        assert_eq!(error, Error::<Test>::ShortInterestCapExceeded.into());
                        assert_noop!(
                            open(who, netuid, q, START_BALANCE / 2),
                            Error::<Test>::ShortInterestCapExceeded
                        );
                        let (counted, pool_after) = uncapped_sale(who, netuid, q);
                        assert!(
                            u128::from(total.saturating_add(counted)) * 10_000
                                > u128::from(share_bps) * u128::from(pool_after),
                            "seed {seed} open {index}"
                        );
                        assert_eq!(
                            (
                                books(netuid),
                                crate::ShortLiftTotal::<Test>::get(netuid),
                                pool_tao(netuid),
                                pool_alpha(netuid),
                            ),
                            before
                        );
                        refused += 1;
                    }
                }
            }
            assert_invariants();
        });
    }
    // Both sides of the cap were reached.
    assert!(
        opened > 100 && refused > 100,
        "{opened} opened, {refused} refused"
    );
}

// The default (spec section 8), as a property. For any pool weight, any size and any price
// move from a quarter to four times: the proceeds buy back all of `q` when they can, and the
// TAO that is left goes into the pool; otherwise they buy what they can and the rest of `q`
// is residual. The holder gets nothing in either case: all of what custody held ends in the
// pool. The alpha bought is burned, the residual is not, and no TAO leaves issuance.
#[test]
fn property_a_default_buys_back_what_the_proceeds_can_and_refunds_nothing() {
    let mut in_the_green = 0u32;
    let mut underwater = 0u32;
    for seed in 1..=60 {
        new_test_ext().execute_with(|| {
            minted_shorts();
            let mut rng = scenario(seed);
            let netuid = random_market(&mut rng, 10_000, 10_000);
            let q = rng.range(100, 3_000) * RAO;
            // Less collateral than the first charge takes: the short defaults at that charge.
            let collateral = rng.range(1, 50_000);
            let who = trader(seed);
            open_min(who, netuid, q);
            leave_collateral(who, netuid, collateral);
            let pos = position(who, netuid).unwrap();
            let custody_account = custody(who, netuid);

            move_price(netuid, rng.range(25, 400));
            let cost = crate::math::buy_back_with_margin(
                Lending::buy_cost(netuid, q, Fee::None).expect("the pool holds more than q"),
            )
            .expect("the margined cost fits");
            let buys = SubtensorModule::lending_sim_buy(netuid, pos.proceeds.into(), true)
                .expect("the pool takes the proceeds")
                .to_u64();
            let issued = alpha_issuance(netuid);
            let tao_issued = tao_issuance();
            let holder = balance(&who);
            let pool = pool_tao(netuid);
            System::reset_events();
            run_lending_to(1 + 1_800);

            let events = lending_events();
            assert_eq!(events.len(), 2, "seed {seed}: {events:?}");
            // All the collateral is taken as interest, and burned.
            let Event::InterestCharged { tao: interest, .. } = events[0] else {
                panic!("seed {seed}: {events:?}");
            };
            assert_eq!(interest, collateral, "seed {seed}");
            let Event::ShortDefaulted {
                alpha_bought,
                tao_spent,
                tao_to_pool,
                residual_alpha,
                residual_burned,
                ..
            } = events[1]
            else {
                panic!("seed {seed}: {events:?}");
            };
            assert_eq!(
                residual_alpha + residual_burned,
                q - alpha_bought,
                "seed {seed}"
            );
            // The interest of the same charge did not move the pool: the buy-back is the
            // one priced before it, to the rao.
            if alpha_bought == q {
                // The proceeds buy exactly `q`; what they did not spend goes into the pool.
                assert_eq!(tao_spent, cost, "seed {seed}");
                assert!(tao_spent <= pos.proceeds, "seed {seed}");
                assert_eq!(tao_to_pool, pos.proceeds - tao_spent, "seed {seed}");
                assert_eq!((residual_alpha, residual_burned), (0, 0), "seed {seed}");
                in_the_green += 1;
            } else {
                // All the proceeds are spent; unbought alpha is burned from the reserve
                // when the floor allows, else left on ResidualAlpha.
                assert_eq!(tao_spent, pos.proceeds, "seed {seed}");
                assert_eq!(tao_to_pool, 0, "seed {seed}");
                assert_eq!(alpha_bought, buys, "seed {seed}");
                underwater += 1;
            }
            // A default refunds nothing: all the proceeds are in the pool, and the
            // interest is burned.
            assert_eq!(balance(&who), holder, "seed {seed}");
            assert_eq!(pool_tao(netuid), pool + pos.proceeds, "seed {seed}");
            assert!(position(who, netuid).is_none());
            assert_eq!(balance(&custody_account), 0);
            assert_eq!(books(netuid), (0, residual_alpha, 0));
            // Issuance falls by the alpha bought and any residual burned from the reserve.
            assert_eq!(
                alpha_issuance(netuid),
                issued - alpha_bought - residual_burned,
                "seed {seed}"
            );
            // Invariant 7: the interest is burned, and no other TAO.
            assert_eq!(tao_issuance(), tao_issued - interest, "seed {seed}");
            assert_invariants();
        });
    }
    assert!(
        in_the_green > 10 && underwater > 10,
        "{in_the_green} / {underwater}"
    );
}
