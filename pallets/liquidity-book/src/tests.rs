#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing
)]

use frame_support::{BoundedVec, assert_noop, assert_ok, traits::fungible::Mutate};
use sp_core::H256;
use sp_runtime::{DispatchError, Permill};
use subtensor_runtime_common::{
    TaoBalance, TusdBalance,
    rails::{OriginChain, StableAsset},
};

use crate::{
    ActiveId, BinDeposit, BinIds, Bins, Enabled, Error, OracleGuard, Pallet, Positions,
    math::{self, P},
    mock::*,
};

const ALICE: u64 = 1;
const BOB: u64 = 2;

const BRIDGE: u32 = 8453;

fn fund(who: u64) {
    if !pallet_tusd::Bridges::<Test>::contains_key(BRIDGE) {
        assert_ok!(Tusd::set_bridge(
            RuntimeOrigin::root(),
            BRIDGE,
            pallet_tusd::BridgeRoute {
                origin: OriginChain::Evm(8453),
                domain: BRIDGE,
                portal: H256::repeat_byte(1),
                asset: StableAsset::Usdc,
            },
            TusdBalance::from(u64::MAX),
            TusdBalance::from(u64::MAX),
            1,
        ));
        assert_ok!(Tusd::set_bridge_enabled(
            RuntimeOrigin::root(),
            BRIDGE,
            true
        ));
    }
    Balances::set_balance(&who, TaoBalance::from(1_000_000 * UNIT));
    assert_ok!(Tusd::mint(
        BRIDGE,
        &who,
        TusdBalance::from(400_000_000 * UNIT)
    ));
}

fn enable() {
    assert_ok!(Pool::set_enabled(RuntimeOrigin::root(), true));
    // Swaps as large as the tests want: the caps have tests of their own.
    assert_ok!(Pool::set_swap_caps(
        RuntimeOrigin::root(),
        crate::SwapCaps {
            per_swap: Permill::one(),
            per_window: Permill::one(),
            window: 300,
        }
    ));
}

/// The bin of the oracle's price, 400 tUSD.
fn oracle_bin() -> u32 {
    math::id_of(400 * P, 20).unwrap()
}

fn deposits(list: &[(u32, u64, u64)]) -> BoundedVec<BinDeposit, MaxBinsPerCall> {
    list.iter()
        .map(|(id, tao, tusd)| BinDeposit {
            id: *id,
            tao: TaoBalance::from(*tao),
            tusd: TusdBalance::from(*tusd),
        })
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
}

/// Alice opens the pool: `per_bin` TAO into each of `bins` bins above the price and as
/// much tUSD at the price into each of as many below it.
fn open(bins: u32, per_bin: u64) -> u32 {
    fund(ALICE);
    enable();
    let active = oracle_bin();
    let mut list = Vec::new();
    for i in 1..=bins {
        list.push((active + i, per_bin, 0));
        list.push((active - i, 0, per_bin * 400));
    }
    assert_ok!(Pool::add_liquidity(
        RuntimeOrigin::signed(ALICE),
        deposits(&list),
        active,
        0
    ));
    assert_ok!(Pallet::<Test>::do_try_state());
    // The swap caps follow liquidity that stood before the block.
    System::set_block_number(System::block_number() + 1);
    active
}

#[test]
fn the_first_deposit_opens_the_pool_at_the_oracles_price() {
    new_test_ext().execute_with(|| {
        fund(ALICE);
        enable();
        let active = oracle_bin();
        // A deposit that expects another price is refused.
        assert_noop!(
            Pool::add_liquidity(
                RuntimeOrigin::signed(ALICE),
                deposits(&[(active + 1, 10 * UNIT, 0)]),
                active + 100,
                5
            ),
            Error::<Test>::PriceMoved
        );
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(ALICE),
            deposits(&[(active + 1, 10 * UNIT, 0), (active - 1, 0, 4_000 * UNIT)]),
            active,
            0
        ));
        assert_eq!(ActiveId::<Test>::get(), active);
        let spot = Pool::spot_price().unwrap();
        assert!(spot <= 400 * UNIT && spot > 399 * UNIT);
        assert_eq!(Pool::reserves().tao, 10 * UNIT);
        assert_eq!(Pool::reserves().tusd, 4_000 * UNIT);
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn without_an_oracle_nobody_opens_the_pool() {
    new_test_ext().execute_with(|| {
        fund(ALICE);
        enable();
        OraclePrice::set(None);
        assert_noop!(
            Pool::add_liquidity(
                RuntimeOrigin::signed(ALICE),
                deposits(&[(oracle_bin() + 1, UNIT, 0)]),
                0,
                u32::MAX
            ),
            Error::<Test>::OracleUnavailable
        );
    });
}

#[test]
fn a_deposit_puts_tao_above_the_price_and_tusd_below_it() {
    new_test_ext().execute_with(|| {
        let active = open(5, 10 * UNIT);
        fund(BOB);
        assert_noop!(
            Pool::add_liquidity(
                RuntimeOrigin::signed(BOB),
                deposits(&[(active + 2, 0, 100 * UNIT)]),
                active,
                0
            ),
            Error::<Test>::WrongSide
        );
        assert_noop!(
            Pool::add_liquidity(
                RuntimeOrigin::signed(BOB),
                deposits(&[(active - 2, UNIT, 0)]),
                active,
                0
            ),
            Error::<Test>::WrongSide
        );
        // One-sided liquidity: tUSD in three bins below the price.
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[
                (active - 1, 0, 400 * UNIT),
                (active - 2, 0, 400 * UNIT),
                (active - 3, 0, 400 * UNIT)
            ]),
            active,
            0
        ));
        // Bob owns as much of each bin as Alice's tUSD there: the same amounts.
        for i in 1..=3 {
            assert_eq!(
                Positions::<Test>::get(BOB, active - i),
                Positions::<Test>::get(ALICE, active - i) / 10
            );
        }
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn a_swap_inside_one_bin_pays_the_bins_price_less_the_fee() {
    new_test_ext().execute_with(|| {
        let active = open(5, 10 * UNIT);
        fund(BOB);
        // The active bin is empty: a purchase starts in the bin above.
        let price = math::price_of(active + 1, 20).unwrap();
        let tusd = 400 * UNIT;
        let quoted = Pool::quote_tusd_for_tao(tusd.into()).unwrap();
        let tao = Pool::do_swap_tusd_for_tao(&BOB, tusd.into(), TaoBalance::from(0)).unwrap();
        assert_eq!(tao, quoted);
        // 0.3% base fee, then the bin's price. Moving one bin up adds a variable fee of
        // (10_000 * 20)^2 * 40_000 / 100 / 1e18: 0.0016%.
        let net = tusd - (tusd * 3).div_ceil(1_000);
        let expected =
            math::mul_div(u128::from(net), P, price, sp_arithmetic::Rounding::Down).unwrap() as u64;
        assert!(u64::from(tao) < expected);
        assert!(u64::from(tao) > expected - expected / 10_000);
        assert_eq!(ActiveId::<Test>::get(), active + 1);
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn a_large_swap_crosses_bins_and_pays_more_for_each() {
    new_test_ext().execute_with(|| {
        let active = open(10, 10 * UNIT);
        fund(BOB);
        // 30 TAO's worth: through three bins and into the fourth.
        let tao =
            Pool::do_swap_tusd_for_tao(&BOB, (12_200 * UNIT).into(), TaoBalance::from(0)).unwrap();
        assert!(u64::from(tao) > 30 * UNIT && u64::from(tao) < 31 * UNIT);
        assert_eq!(ActiveId::<Test>::get(), active + 4);
        // The bins it emptied of TAO now hold tUSD, below the price.
        for i in 1..=3 {
            let bin = Bins::<Test>::get(active + i).unwrap();
            assert_eq!(bin.tao, 0);
            assert!(bin.tusd > 4_000 * UNIT);
        }
        assert_ok!(Pallet::<Test>::do_try_state());
        // And back down.
        let tusd =
            Pool::do_swap_tao_for_tusd(&BOB, (20 * UNIT).into(), TusdBalance::from(0)).unwrap();
        assert!(u64::from(tusd) > 8_000 * UNIT);
        assert!(ActiveId::<Test>::get() < active + 4);
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn the_fee_grows_after_the_price_moves_and_decays_later() {
    new_test_ext().execute_with(|| {
        open(20, 10 * UNIT);
        fund(BOB);
        let small = TusdBalance::from(40 * UNIT);
        let calm = Pool::quote_tusd_for_tao(small).unwrap();
        // A swap that moves the price five bins.
        Pool::do_swap_tusd_for_tao(&BOB, (20_500 * UNIT).into(), TaoBalance::from(0)).unwrap();
        // Back near where it was, a small swap now pays a higher fee.
        Pool::do_swap_tao_for_tusd(&BOB, (50 * UNIT).into(), TusdBalance::from(0)).unwrap();
        let price_now = Pool::spot_price().unwrap();
        let volatile = Pool::quote_tusd_for_tao(small).unwrap();
        // Long after, the volatility is forgotten.
        System::set_block_number(1_000);
        let later = Pool::quote_tusd_for_tao(small).unwrap();
        assert!(later > volatile, "{later:?} {volatile:?} at {price_now}");
        let _ = calm;
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn a_swap_beyond_the_last_bin_fails() {
    new_test_ext().execute_with(|| {
        open(2, 10 * UNIT);
        fund(BOB);
        // More than the two bins of TAO hold: the bins run out.
        assert!(matches!(
            Pallet::<Test>::simulate(math::Side::TusdIn, 8_100 * UNIT),
            Err(Error::<Test>::NoLiquidity)
        ));
        assert_eq!(Pool::quote_tusd_for_tao((8_100 * UNIT).into()), None);
        // The caps follow the TAO that the swap takes from, which costs more than it is
        // worth at the price: the cap of one swap refuses it before the bins run out.
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (8_100 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::SwapTooLarge
        );
    });
}

#[test]
fn a_provider_redeems_its_part_of_the_bins_also_while_disabled() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        fund(BOB);
        Pool::do_swap_tusd_for_tao(&BOB, (4_000 * UNIT).into(), TaoBalance::from(0)).unwrap();
        assert_ok!(Pool::set_enabled(RuntimeOrigin::root(), false));
        let bins: Vec<(u32, u128)> = BinIds::<Test>::get()
            .iter()
            .map(|id| (*id, Positions::<Test>::get(ALICE, id)))
            .collect();
        let tusd_before = pallet_tusd::Pallet::<Test>::balance(&ALICE);
        assert_ok!(Pool::remove_liquidity(
            RuntimeOrigin::signed(ALICE),
            bins.try_into().unwrap(),
            TaoBalance::from(0),
            TusdBalance::from(0)
        ));
        // Alice was the only provider: she takes all, the fees of Bob's swap included.
        assert!(BinIds::<Test>::get().is_empty());
        assert_eq!(Pool::reserves().tao, 0);
        let gained =
            u64::from(pallet_tusd::Pallet::<Test>::balance(&ALICE)) - u64::from(tusd_before);
        assert!(gained > 3 * 4_000 * UNIT);
        assert_eq!(ActiveId::<Test>::get(), 0);
        let _ = active;
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn the_protocol_puts_its_tusd_into_the_bins_below_the_price() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        fund(BOB);
        let before = Pool::reserves().tusd;
        assert_ok!(Pallet::<Test>::add_protocol_tusd(
            &BOB,
            TusdBalance::from(1_000 * UNIT)
        ));
        assert_eq!(Pool::reserves().tusd, before + 1_000 * UNIT);
        let protocol = Pallet::<Test>::protocol_account();
        for i in 1..=crate::PROTOCOL_BINS {
            assert!(Positions::<Test>::get(protocol, active - i) > 0);
        }
        assert_eq!(Positions::<Test>::get(protocol, active), 0);
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn with_the_guard_set_swaps_stop_far_from_the_oracle() {
    new_test_ext().execute_with(|| {
        open(5, 10 * UNIT);
        fund(BOB);
        assert_ok!(Pool::set_oracle_guard(
            RuntimeOrigin::root(),
            Some(Permill::from_percent(1))
        ));
        OraclePrice::set(Some(420 * UNIT));
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (40 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::PriceOffOracle
        );
        OraclePrice::set(Some(400 * UNIT));
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &BOB,
            (40 * UNIT).into(),
            TaoBalance::from(0)
        ));
        assert!(OracleGuard::<Test>::get().is_some());
    });
}

#[test]
fn the_pool_keeps_a_time_weighted_price() {
    new_test_ext().execute_with(|| {
        open(5, 10 * UNIT);
        assert_eq!(Pool::twap_price(), None);
        for block in 2..=(3 * TWAP_PERIOD) {
            System::set_block_number(block.into());
        }
        let twap = Pool::twap_price().unwrap();
        assert_eq!(Some(twap), Pool::spot_price());
    });
}

#[test]
fn only_the_admin_sets_the_pool_and_the_guardian_may_only_pause() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Pool::set_enabled(RuntimeOrigin::signed(GUARDIAN), true),
            DispatchError::BadOrigin
        );
        assert_ok!(Pool::set_enabled(RuntimeOrigin::root(), true));
        assert_ok!(Pool::set_enabled(RuntimeOrigin::signed(GUARDIAN), false));
        assert!(!Enabled::<Test>::get());
        assert_noop!(
            Pool::set_oracle_guard(RuntimeOrigin::signed(ALICE), None),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn one_swap_takes_at_most_its_cap_of_the_reserve() {
    new_test_ext().execute_with(|| {
        open(10, 10 * UNIT);
        fund(BOB);
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::from_percent(2),
                per_window: Permill::from_percent(20),
                window: 300,
            }
        ));
        // 2% of the 100 TAO above the price, which the swap takes from: they are worth
        // 39,941.939601876 tUSD at the active bin's price of 399.41939601876.
        let cap: u64 = 798_838_792_037;
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (cap + 1).into(), TaoBalance::from(0)),
            Error::<Test>::SwapTooLarge
        );
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &BOB,
            cap.into(),
            TaoBalance::from(0)
        ));
    });
}

/// Every position is worth the least of a bin when it is made or changed: a deposit and a
/// burn of all but a share cannot keep a bin's place for dust.
#[test]
fn a_position_that_stays_is_worth_the_least_of_a_bin() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        fund(BOB);
        let far = active - 10;
        // $10 opens a bin.
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(far, 0, 11 * UNIT)]),
            active,
            0
        ));
        let held = Positions::<Test>::get(BOB, far);
        // Keeping one share is refused; taking all of it is not.
        assert_noop!(
            Pool::remove_liquidity(
                RuntimeOrigin::signed(BOB),
                vec![(far, held - 1)].try_into().unwrap(),
                TaoBalance::from(0),
                TusdBalance::from(0)
            ),
            Error::<Test>::AmountTooLow
        );
        // Nor can dust join a bin that another holds.
        assert_noop!(
            Pool::add_liquidity(
                RuntimeOrigin::signed(ALICE),
                deposits(&[(far, 0, UNIT)]),
                active,
                0
            ),
            Error::<Test>::AmountTooLow
        );
        assert_ok!(Pool::remove_liquidity(
            RuntimeOrigin::signed(BOB),
            vec![(far, held)].try_into().unwrap(),
            TaoBalance::from(0),
            TusdBalance::from(0)
        ));
        assert!(!BinIds::<Test>::get().contains(&far));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn tao_far_above_the_price_is_worth_the_markets_price() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        fund(BOB);
        // No deposit beyond the distance from the price: 2 rao a bin there would fill the
        // list of bins that all providers share.
        let limit = Pool::max_deposit_distance();
        assert_eq!(limit, 128);
        for beyond in [active + limit + 1, active - limit - 1] {
            assert_noop!(
                Pool::add_liquidity(
                    RuntimeOrigin::signed(BOB),
                    deposits(&[(beyond, 2, 0)]),
                    active,
                    0
                ),
                Error::<Test>::TooFarFromPrice
            );
        }
        let far = active + limit;
        // A few rao in a far bin would be worth more than $10 at the bin's own price.
        assert_noop!(
            Pool::add_liquidity(
                RuntimeOrigin::signed(BOB),
                deposits(&[(far, 2, 0)]),
                active,
                0
            ),
            Error::<Test>::AmountTooLow
        );
        // At the market's $400, 0.02 TAO is $8 and 0.03 TAO is $12.
        assert_noop!(
            Pool::add_liquidity(
                RuntimeOrigin::signed(BOB),
                deposits(&[(far, UNIT / 50, 0)]),
                active,
                0
            ),
            Error::<Test>::AmountTooLow
        );
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(far, 3 * UNIT / 100, 0)]),
            active,
            0
        ));
        // Exactly $10 of tUSD is enough: rounding does not refuse it.
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(active - 20, 0, 10 * UNIT)]),
            active,
            0
        ));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn the_pool_account_keeps_the_existential_deposit() {
    new_test_ext().execute_with(|| {
        fund(ALICE);
        enable();
        let active = oracle_bin();
        let before = Balances::free_balance(ALICE);
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(ALICE),
            deposits(&[(active + 1, 10 * UNIT, 0)]),
            active,
            0
        ));
        let held = Positions::<Test>::get(ALICE, active + 1);
        assert_ok!(Pool::remove_liquidity(
            RuntimeOrigin::signed(ALICE),
            vec![(active + 1, held)].try_into().unwrap(),
            TaoBalance::from(0),
            TusdBalance::from(0)
        ));
        // The last withdrawal leaves the existential deposit: the account is not reaped.
        let pool = Pallet::<Test>::account_id();
        assert_eq!(
            Balances::free_balance(pool),
            TaoBalance::from(EXISTENTIAL_DEPOSIT)
        );
        assert_eq!(
            Balances::free_balance(ALICE),
            before - TaoBalance::from(EXISTENTIAL_DEPOSIT)
        );
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn a_deposit_in_the_block_of_a_swap_does_not_raise_its_cap() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::from_percent(10),
                per_window: Permill::one(),
                window: 300,
            }
        ));
        fund(BOB);
        // 12,000 tUSD of reach: one swap takes at most 1,200. A deposit of 100 TAO would
        // raise that to 5,200 if it counted in its own block.
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(active + 1, 100 * UNIT, 0)]),
            active,
            0
        ));
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (2_000 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::SwapTooLarge
        );
        System::set_block_number(System::block_number() + 1);
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &BOB,
            (2_000 * UNIT).into(),
            TaoBalance::from(0)
        ));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

/// Liquidity on the side that a swap pays into is not what the swap takes: a deposit
/// there, made a block before, raises neither the cap of one swap nor the window's.
#[test]
fn a_deposit_on_the_paying_side_raises_no_cap() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        fund(BOB);
        // 100,000 tUSD below the price: what a swap of tUSD pays into.
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(active - 1, 0, 100_000 * UNIT)]),
            active,
            0
        ));
        System::set_block_number(System::block_number() + 1);
        // The 30 TAO above the price are worth about 12,000 tUSD: one swap takes at most
        // 1,200 of it.
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::from_percent(10),
                per_window: Permill::one(),
                window: 300,
            }
        ));
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (2_000 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::SwapTooLarge
        );
        // Nor does the window let more through.
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::one(),
                per_window: Permill::from_percent(10),
                window: 300,
            }
        ));
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (2_000 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::SwapRateLimited
        );
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

/// What a swap pays in does not raise the window's limit for the next swap: the limit
/// follows what is left to take.
#[test]
fn a_swaps_own_input_does_not_raise_the_window() {
    new_test_ext().execute_with(|| {
        open(3, 10 * UNIT);
        fund(BOB);
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::one(),
                per_window: Permill::from_percent(10),
                window: 300,
            }
        ));
        // About 1,200 tUSD a window while 30 TAO stand above the price. After 1,150 tUSD
        // in, about 27 TAO are left, worth less than 11,000: the window is used up.
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &BOB,
            (1_150 * UNIT).into(),
            TaoBalance::from(0)
        ));
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (100 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::SwapRateLimited
        );
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

/// A deposit taken out again in its own block leaves the caps as they were: the deposit
/// does not count, and neither does it count against the liquidity that stood before.
#[test]
fn a_deposit_withdrawn_in_its_block_does_not_lower_the_cap() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::from_percent(10),
                per_window: Permill::one(),
                window: 300,
            }
        ));
        fund(BOB);
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(active + 1, 100 * UNIT, 0)]),
            active,
            0
        ));
        let shares = crate::Positions::<Test>::get(BOB, active + 1);
        assert_ok!(Pool::remove_liquidity(
            RuntimeOrigin::signed(BOB),
            vec![(active + 1, shares)].try_into().unwrap(),
            TaoBalance::from(0),
            TusdBalance::from(0)
        ));
        // 12,000 tUSD of reach stood before the block: a swap of 1,000 fits its cap.
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &BOB,
            (1_000 * UNIT).into(),
            TaoBalance::from(0)
        ));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

#[test]
fn tusd_dust_neither_holds_a_withdrawal_nor_the_pool() {
    new_test_ext().execute_with(|| {
        fund(ALICE);
        let pool = Pallet::<Test>::account_id();
        assert_ok!(Tusd::mint(BRIDGE, &pool, TusdBalance::from(15_000_000)));
        // Below the minimum for an account that holds none: it stays in the pool.
        let nobody = 77;
        assert_ok!(Pallet::<Test>::pay_tusd(&nobody, 5_000_000, true));
        assert_eq!(Tusd::balance(&nobody), TusdBalance::from(0));
        // The pool may keep less than the minimum.
        assert_ok!(Pallet::<Test>::pay_tusd(&ALICE, 10_000_000, true));
        assert_eq!(Tusd::balance(&pool), TusdBalance::from(5_000_000));
    });
}

#[test]
fn root_takes_the_protocols_liquidity_out_of_its_bins() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        assert_ok!(Pallet::<Test>::add_protocol_tusd(
            &ALICE,
            TusdBalance::from(1_000 * UNIT)
        ));
        let bins: BoundedVec<u32, MaxBinsPerCall> =
            vec![active - 1, active - 10].try_into().unwrap();
        let treasury = 33;
        assert_noop!(
            Pool::remove_protocol_liquidity(RuntimeOrigin::signed(ALICE), bins.clone(), treasury),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Pool::remove_protocol_liquidity(
                RuntimeOrigin::root(),
                vec![active + 1].try_into().unwrap(),
                treasury
            ),
            Error::<Test>::NoProtocolShares
        );
        assert_ok!(Pool::remove_protocol_liquidity(
            RuntimeOrigin::root(),
            bins,
            treasury
        ));
        let protocol = Pallet::<Test>::protocol_account();
        assert_eq!(Positions::<Test>::get(protocol, active - 10), 0);
        assert!(!BinIds::<Test>::get().contains(&(active - 10)));
        // Two of the ten parts of 1,000 tUSD, less rounding.
        let got = u64::from(Tusd::balance(&treasury));
        assert!(got > 199 * UNIT && got <= 200 * UNIT);
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

/// One large provider bids next to the price, sells up to the window that its own bid
/// raised in the next block, and withdraws. The window is then full at the smaller limit
/// that is left, but it refills within one window, as after any swaps that fill it.
#[test]
fn a_window_used_under_a_larger_limit_refills_within_a_window() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::from_percent(20),
                per_window: Permill::from_percent(20),
                window: 300,
            }
        ));
        fund(BOB);
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(active - 1, 0, 4_000_000 * UNIT)]),
            active,
            0
        ));
        System::set_block_number(System::block_number() + 1);
        assert_ok!(Pool::do_swap_tao_for_tusd(
            &BOB,
            (1_500 * UNIT).into(),
            TusdBalance::from(0)
        ));
        let ids: Vec<(u32, u128)> = Positions::<Test>::iter_prefix(BOB).collect();
        assert_ok!(Pool::remove_liquidity(
            RuntimeOrigin::signed(BOB),
            ids.try_into().unwrap(),
            TaoBalance::from(0),
            TusdBalance::from(0)
        ));
        // The window is full at the limit that is left: it admits only its refill.
        System::set_block_number(System::block_number() + 1);
        assert_noop!(
            Pool::do_swap_tao_for_tusd(&ALICE, UNIT.into(), TusdBalance::from(0)),
            Error::<Test>::SwapRateLimited
        );
        // A window later it is open again, and the other direction never closed.
        System::set_block_number(System::block_number() + 300);
        assert_ok!(Pool::do_swap_tao_for_tusd(
            &ALICE,
            UNIT.into(),
            TusdBalance::from(0)
        ));
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &ALICE,
            (400 * UNIT).into(),
            TaoBalance::from(0)
        ));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

/// Without any attacker: the window was used while a large provider stood in the pool,
/// and the provider leaves. The direction opens again within a window.
#[test]
fn a_large_provider_leaving_after_a_busy_window_closes_a_direction_for_one_window_at_most() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        fund(BOB);
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(active + 1, 1_000 * UNIT, 0)]),
            active,
            0
        ));
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::from_percent(2),
                per_window: Permill::from_percent(20),
                window: 300,
            }
        ));
        System::set_block_number(System::block_number() + 1);
        // 1,030 TAO above the price: the window of tUSD paid in is about 80,000 tUSD.
        for _ in 0..10 {
            assert_ok!(Pool::do_swap_tusd_for_tao(
                &ALICE,
                (6_000 * UNIT).into(),
                TaoBalance::from(0)
            ));
        }
        let held = Positions::<Test>::get(BOB, active + 1);
        assert_ok!(Pool::remove_liquidity(
            RuntimeOrigin::signed(BOB),
            vec![(active + 1, held)].try_into().unwrap(),
            TaoBalance::from(0),
            TusdBalance::from(0)
        ));
        System::set_block_number(System::block_number() + 301);
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &ALICE,
            (100 * UNIT).into(),
            TaoBalance::from(0)
        ));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

/// A large provider withdraws for one block, a dust swap runs under the limit that is
/// left, and the provider deposits again. The window does not forget what was used under
/// the larger limit: in the next block it admits only what is left of it and its refill.
///
/// Numbers (mock: bin step 20 bp, oracle bin price ~399.42 tUSD): reachable TAO before
/// the fill, Alice 30 TAO and Bob 1,000 TAO, gives a 1% window of ~4,114 tUSD. Alice fills
/// 4,000 of it. When Bob is out the limit is ~80 tUSD; when he is back it is ~4,080 again,
/// so at most ~110 tUSD may pass, not 3,000.
#[test]
fn a_limit_that_dips_and_returns_does_not_reopen_the_window() {
    new_test_ext().execute_with(|| {
        let active = open(3, 10 * UNIT);
        fund(BOB);
        // Bob's TAO stands far enough above the price that the swaps below do not reach
        // it, but within the reach that the caps count.
        let far = active + 10;
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(far, 1_000 * UNIT, 0)]),
            active,
            0
        ));
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            crate::SwapCaps {
                per_swap: Permill::one(),
                per_window: Permill::from_percent(1),
                window: 300,
            }
        ));
        // b1: Bob's deposit counts from this block. Alice nearly fills the window.
        System::set_block_number(System::block_number() + 1);
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &ALICE,
            (4_000 * UNIT).into(),
            TaoBalance::from(0)
        ));

        // b2: Bob takes his TAO out, Alice swaps a dust amount under the dipped limit,
        // and Bob puts the same TAO back.
        System::set_block_number(System::block_number() + 1);
        let held = Positions::<Test>::get(BOB, far);
        assert_ok!(Pool::remove_liquidity(
            RuntimeOrigin::signed(BOB),
            vec![(far, held)].try_into().unwrap(),
            TaoBalance::from(0),
            TusdBalance::from(0)
        ));
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &ALICE,
            (UNIT / 5).into(),
            TaoBalance::from(0)
        ));
        let now_active = ActiveId::<Test>::get();
        assert!(far > now_active);
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(BOB),
            deposits(&[(far, 1_000 * UNIT, 0)]),
            now_active,
            0
        ));

        // b3: the reserves are as in b1, and 4,000 of a ~4,100 window were used two
        // blocks ago. The window must not admit another 3,000.
        System::set_block_number(System::block_number() + 1);
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&ALICE, (3_000 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::SwapRateLimited
        );
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

/// A small deterministic generator for the property test below.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// Over random limits that dip, return, rise and fall, with swaps of every size, a window
/// of the pool never admits within `period` blocks more than the highest limit seen then,
/// plus that limit's refill over those blocks. A swap that does not fit changes nothing.
#[test]
fn a_window_admits_no_more_than_its_highest_limit_and_refill_whatever_the_limits_do() {
    use subtensor_runtime_common::rails::RateWindow;
    for seed in 1..=200u64 {
        let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let period = [1u32, 2, 7, 30, 300][rng.below(5) as usize];
        let blocks = period.saturating_mul(8).clamp(64, 2_400);
        let high = 1_000 + rng.below(1_000_000_000);
        let mut window = RateWindow::default();
        // Per block: the highest limit seen and what was admitted.
        let mut seen = vec![0u64; blocks as usize];
        let mut admitted = vec![0u64; blocks as usize];
        for now in 0..blocks {
            for _ in 0..rng.below(4) {
                let limit = match rng.below(6) {
                    0 => high,
                    1 => high / (2 + rng.below(1_000)),
                    2 => rng.below(high),
                    3 => high.saturating_add(rng.below(high)),
                    4 => 0,
                    _ => high - rng.below(high / 10 + 1),
                };
                let amount = match rng.below(5) {
                    0 => limit,
                    1 => 1,
                    2 => rng.below(limit.saturating_add(1)),
                    3 => limit / 2,
                    _ => rng.below(high),
                };
                let before = window;
                let index = now as usize;
                seen[index] = seen[index].max(limit);
                if crate::consume_window(&mut window, now, limit, period, amount) {
                    admitted[index] += amount;
                } else {
                    assert_eq!(
                        window, before,
                        "seed {seed}: a refused swap changed the window"
                    );
                }
            }
        }
        let span = period as usize;
        for start in 0..blocks as usize {
            let end = (start + span).min(blocks as usize);
            let total: u128 = admitted[start..end].iter().map(|a| u128::from(*a)).sum();
            let highest = u128::from(*seen[start..end].iter().max().unwrap());
            let bound = highest + highest * (span as u128 - 1) / span as u128;
            assert!(
                total <= bound,
                "seed {seed}, period {period}: {total} admitted in blocks {start}..{end}, bound {bound}"
            );
        }
    }
}

/// The most that `window` admits at `now` under `limit`, found by trying.
fn most_admitted(
    window: &subtensor_runtime_common::rails::RateWindow,
    now: u32,
    limit: u64,
    period: u32,
) -> u64 {
    let (mut low, mut high) = (0u64, limit);
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if crate::consume_window(&mut { *window }, now, limit, period, mid) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

/// A window full under a limit that falls for good: swaps still pass at the refill of
/// the new limit, and one window after the last swap the new limit is open in full.
#[test]
fn a_window_full_under_a_limit_that_falls_for_good_is_open_within_a_window() {
    use subtensor_runtime_common::rails::RateWindow;
    let mut window = RateWindow::default();
    assert!(crate::consume_window(&mut window, 10, 30_000, 300, 30_000));
    // The limit falls to 300: the next block admits its refill, one per block.
    assert_eq!(most_admitted(&window, 11, 300, 300), 1);
    // Without more swaps, one window after the fill all of the new limit is free.
    assert_eq!(most_admitted(&window, 310, 300, 300), 300);
    // With a swap in each block until 199, one window after the last.
    for now in 11..200 {
        assert!(crate::consume_window(&mut window, now, 300, 300, 1));
    }
    assert_eq!(most_admitted(&window, 499, 300, 300), 300);
    assert!(crate::consume_window(&mut window, 499, 300, 300, 300));
    // And the usage is not dropped: when the limit returns, what is left still counts.
    let mut back = window;
    assert!(crate::consume_window(&mut back, 500, 30_000, 300, 29_000));
    assert!(!crate::consume_window(&mut back, 500, 30_000, 300, 1_000));
}

/// A limit that rises (a deposit) does not refill what was used before it.
#[test]
fn a_limit_that_rises_does_not_refill_what_was_used() {
    use subtensor_runtime_common::rails::RateWindow;
    let mut window = RateWindow::default();
    assert!(crate::consume_window(&mut window, 10, 3_000, 300, 3_000));
    // 10 refilled at the old rate, and the 27,000 that the rise adds.
    assert_eq!(most_admitted(&window, 11, 30_000, 300), 27_010);
}

/// A provider who withdraws every other block for a dust swap, and deposits again, gets
/// no more through the window than a window and its refill.
#[test]
fn repeated_dips_do_not_reopen_the_window() {
    use subtensor_runtime_common::rails::RateWindow;
    let (limit, dipped, period) = (30_000u64, 600u64, 300u32);
    let mut window = RateWindow::default();
    let mut total = 0u64;
    for now in 1..=period {
        if now % 2 == 0 {
            let _ = crate::consume_window(&mut window, now, dipped, period, 1);
        } else {
            let most = most_admitted(&window, now, limit, period);
            assert!(crate::consume_window(&mut window, now, limit, period, most));
            total += most;
        }
    }
    assert!(total <= 2 * limit, "{total}");
}

/// With the guard set, a swap that takes a pool off the oracle back to within the guard
/// passes. Only swaps move the active bin: refusing it would leave the pool halted until
/// the oracle moved back or root cleared the guard.
#[test]
fn with_the_guard_set_a_swap_that_brings_the_price_back_passes() {
    new_test_ext().execute_with(|| {
        // Active bin ~399.42 tUSD, 10 TAO in each of the 5 bins above.
        open(5, 10 * UNIT);
        fund(BOB);
        open_caps();
        assert_ok!(Pool::set_oracle_guard(
            RuntimeOrigin::root(),
            Some(Permill::from_percent(1))
        ));
        // The oracle moves to 404: the pool (399.42) is 1.13% off, beyond the 1% guard.
        OraclePrice::set(Some(404 * UNIT));
        // 6,000 tUSD empties bin +1 and ends in bin +2 at ~401.02, 0.74% from 404.
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &BOB,
            (6_000 * UNIT).into(),
            TaoBalance::from(0)
        ));
        let spot = Pool::spot_price().unwrap();
        assert!(spot.abs_diff(404 * UNIT) <= Permill::from_percent(1).mul_floor(404 * UNIT));
        OraclePrice::set(Some(400 * UNIT));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

fn open_caps() {
    assert_ok!(Pool::set_swap_caps(
        RuntimeOrigin::root(),
        crate::SwapCaps {
            per_swap: Permill::one(),
            per_window: Permill::one(),
            window: 300,
        }
    ));
}

/// Off the oracle, a swap passes only if it ends within the guard: one that moves the price
/// closer but leaves it outside, or one away from the oracle, is refused, and so is every
/// swap while the oracle is unavailable.
#[test]
fn off_the_oracle_only_swaps_that_end_within_the_guard_pass() {
    new_test_ext().execute_with(|| {
        open(5, 10 * UNIT);
        fund(BOB);
        open_caps();
        // 0.2% of 404 is ~0.81: the pool (399.42) and bin +2 (~401.02) are both outside.
        assert_ok!(Pool::set_oracle_guard(
            RuntimeOrigin::root(),
            Some(Permill::from_parts(2_000))
        ));
        OraclePrice::set(Some(404 * UNIT));
        // Selling TAO takes the price further down, away from the oracle.
        assert_noop!(
            Pool::do_swap_tao_for_tusd(&BOB, (20 * UNIT).into(), TusdBalance::from(0)),
            Error::<Test>::PriceOffOracle
        );
        // Closer, but still outside the guard.
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (6_000 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::PriceOffOracle
        );
        // 18,000 tUSD empties bins +1 to +4 and ends in bin +5 (~403.4), within the guard.
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &BOB,
            (18_000 * UNIT).into(),
            TaoBalance::from(0)
        ));
        let spot = Pool::spot_price().unwrap();
        assert!(spot.abs_diff(404 * UNIT) <= Permill::from_parts(2_000).mul_floor(404 * UNIT));
        // Without an oracle the guard refuses every swap.
        OraclePrice::set(None);
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (40 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::OracleUnavailable
        );
        OraclePrice::set(Some(400 * UNIT));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}

/// Off the oracle, a swap that crosses it and ends beyond the guard on the other side is
/// refused, even if it ends closer than it started.
#[test]
fn off_the_oracle_a_swap_may_not_cross_it_beyond_the_guard() {
    new_test_ext().execute_with(|| {
        open(5, 10 * UNIT);
        fund(BOB);
        open_caps();
        let start = Pool::spot_price().unwrap();
        // The oracle sits just below bin +2 (~401.02): the pool starts ~1.2 below it, and
        // a swap ending in bin +2 would end ~0.4 above it, beyond a guard of ~0.16.
        let oracle = 400_600_000_000;
        OraclePrice::set(Some(oracle));
        assert_ok!(Pool::set_oracle_guard(
            RuntimeOrigin::root(),
            Some(Permill::from_parts(400))
        ));
        let width = Permill::from_parts(400).mul_floor(oracle);
        assert!(oracle - start > width);
        assert_noop!(
            Pool::do_swap_tusd_for_tao(&BOB, (6_000 * UNIT).into(), TaoBalance::from(0)),
            Error::<Test>::PriceOffOracle
        );
        // The same swap passes with a guard wide enough for where it ends.
        assert_ok!(Pool::set_oracle_guard(
            RuntimeOrigin::root(),
            Some(Permill::from_parts(1_100))
        ));
        assert_ok!(Pool::do_swap_tusd_for_tao(
            &BOB,
            (6_000 * UNIT).into(),
            TaoBalance::from(0)
        ));
        let end = Pool::spot_price().unwrap();
        assert!(end > oracle && end - oracle < oracle - start);
        assert!(end - oracle > width);
        OraclePrice::set(Some(400 * UNIT));
        assert_ok!(Pallet::<Test>::do_try_state());
    });
}
