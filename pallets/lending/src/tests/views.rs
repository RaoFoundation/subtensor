//! The runtime API views and quotes (spec section 13): a quote is what the call does.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use codec::{Decode, Encode};
use frame_support::assert_ok;
use sp_io::storage::root as storage_root;
use sp_runtime::StateVersion;
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::{
    Error, Event, LendingParamsStore, LongParamsStore, ShortFunding, ShortParamsStore,
    ShortSlowPrice,
    longs::LiftedPool,
    math::{BPS, short_cover, value_floor, within_share},
    params::{LendingParams, LongParams},
    types::ShortKind,
    views::MarketViewV1,
};

#[test]
fn params_shows_the_switch_and_every_group_in_force() {
    new_test_ext().execute_with(|| {
        let view = Lending::params_view();
        assert!(!view.is_shorting_enabled);
        assert_eq!(view.short, ShortParamsStore::<Test>::get());
        assert_eq!(view.lending, LendingParamsStore::<Test>::get());

        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        let raise = LendingParams {
            apr_bps: 5_000,
            ..view.lending.clone()
        };
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            raise.clone()
        ));
        // A raise is in force at once: nothing is pending.
        let view = Lending::params_view();
        assert!(view.is_shorting_enabled);
        assert_eq!(view.lending, raise);
    });
}

#[test]
fn market_shows_the_pool_the_spot_price_the_books_and_the_cap_room() {
    new_test_ext().execute_with(|| {
        assert_eq!(Lending::market_view(NetUid::from(9)), None);
        let netuid = lending_subnet();
        let empty = Lending::market_view(netuid).unwrap();
        assert_eq!((empty.pool_tao, empty.pool_alpha), (POOL_TAO, POOL_ALPHA));
        assert_eq!(empty.spot_price, spot(netuid));
        assert_eq!(
            (
                empty.synthetic_outstanding,
                empty.residual_alpha,
                empty.short_proceeds_total
            ),
            (0, 0, 0)
        );
        // Shorts: measured yield (seeded 2,000) drives staker_yield and the short base
        // with no APR floor. Longs: root-proportion yield is 0 on an empty long book.
        assert_eq!(
            (
                empty.staker_yield_bps,
                empty.long_staker_yield_bps,
                empty.base_rate_bps
            ),
            (2_000, 0, 2_000)
        );
        assert!(empty.in_emission_set && !empty.is_dissolving);
        // The room under a 1% cap on the pool as a sale leaves it, for a lift-funded short
        // that counts its lift with its principal: `T / 202` (update 49: denom removes 2p).
        assert_eq!(empty.cap_room, POOL_TAO / 202);

        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        // The cap counts the protected principal plus the lift (update 48).
        let counted = pos.opening_tao().saturating_add(pos.lifted_tao);
        let view = Lending::market_view(netuid).unwrap();
        assert_eq!(view.synthetic_outstanding, Q);
        assert_eq!(view.short_proceeds_total, pos.proceeds);
        assert_eq!(
            (view.pool_tao, view.pool_alpha),
            (pool_tao(netuid), pool_alpha(netuid))
        );
        // Room falls with the open. The live-after estimate uses the live pool and the
        // counted book; `B >= P` means it need not fall by a full `counted / 2` of the
        // empty-book room (update 48 + 49).
        assert_eq!(
            view.cap_room,
            Lending::short_cap_room(
                view.pool_tao,
                counted,
                ShortParamsStore::<Test>::get().max_short_share_bps,
                ShortFunding::<Test>::get(),
            )
        );
        assert!(view.cap_room < empty.cap_room);
        // Principal of the room's size and a lift as large fit the cap; one rao more of each
        // does not. The lift is a little larger than the principal, so the true limit is a
        // little lower. Denominator removes `2 * room` once (update 49).
        let room = view.cap_room;
        assert!(within_share(
            u128::from(counted + 2 * room),
            view.pool_tao - 2 * room,
            100
        ));
        assert!(!within_share(
            u128::from(counted + 2 * (room + 1)),
            view.pool_tao - 2 * (room + 1),
            100
        ));

        // A dissolving subnet is still shown, with its flag.
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let view = Lending::market_view(netuid).unwrap();
        assert!(view.is_dissolving && !view.in_emission_set);
        assert_eq!(view.synthetic_outstanding, Q);
    });
}

// The open-interest cap of an open counts its proceeds `P` and its lift `L`. A minted short
// lifts nothing; a lift-funded short lifts `L >= P`. The room the market shows is the room
// of the kind the next short opens with, and the largest short the quote admits uses it.
#[test]
fn market_cap_room_is_the_room_of_the_funding_the_next_short_opens_with() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        step_lending(1);
        let share = u128::from(ShortParamsStore::<Test>::get().max_short_share_bps);
        // `P` with `legs * P <= share * (T - legs * P)` on the empty book (update 49).
        let formula = |legs: u128| (share * u128::from(POOL_TAO) / (legs * (BPS + share))) as u64;
        // The proceeds of the largest short the cap admits, by the quote.
        let largest_proceeds = || {
            let (mut low, mut high) = (Q, 8_000 * RAO);
            while high - low > 1 {
                let mid = low + (high - low) / 2;
                if Lending::quote_open_short(netuid, mid).is_ok() {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            Lending::quote_open_short(netuid, low).unwrap().proceeds
        };

        assert_eq!(ShortFunding::<Test>::get(), ShortKind::Lift);
        let lift_room = Lending::market_view(netuid).unwrap().cap_room;
        assert_eq!(lift_room, formula(2));
        let lift_largest = largest_proceeds();
        assert!(lift_largest <= lift_room, "{lift_largest} > {lift_room}");
        assert!(lift_largest > lift_room - lift_room / 50, "{lift_largest}");

        minted_shorts();
        let mint_room = Lending::market_view(netuid).unwrap().cap_room;
        assert_eq!(mint_room, formula(1));
        let mint_largest = largest_proceeds();
        assert!(mint_largest <= mint_room, "{mint_largest} > {mint_room}");
        assert!(mint_largest > mint_room - mint_room / 50, "{mint_largest}");

        // The minted room is about twice what a lift-funded short can take: shown for a
        // lift-funded short, it would promise room the open refuses.
        assert!(mint_room > lift_largest * 19 / 10);
    });
}

// Version 1 of the runtime API returns `MarketViewV1`: the market as it was encoded before
// `long_staker_yield_bps`, so a client built against version 1 still decodes it.
#[test]
fn market_v1_is_the_market_without_the_long_staker_yield() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        let view = Lending::market_view(netuid).unwrap();
        let v1 = MarketViewV1::from(view.clone());
        let bytes = (
            (
                view.pool_tao,
                view.pool_alpha,
                view.spot_price,
                view.synthetic_outstanding,
                view.residual_alpha,
                view.short_proceeds_total,
                view.cap_room,
            ),
            (
                view.staker_yield_bps,
                view.base_rate_bps,
                view.long_lift_total,
                view.long_cap_room,
                view.long_base_rate_bps,
                view.in_emission_set,
                view.is_dissolving,
            ),
        )
            .encode();
        assert_eq!(v1.encode(), bytes);
        assert_eq!(MarketViewV1::decode(&mut &bytes[..]), Ok(v1));
        assert_eq!(view.encode().len(), bytes.len() + 4);
    });
}

#[test]
fn position_and_positions_of_show_each_short_as_its_next_charge_will_read_it() {
    new_test_ext().execute_with(|| {
        let first = lending_subnet();
        let second = another_subnet(1);
        assert_eq!(Lending::position_view(&alice(), first), None);
        assert!(Lending::positions_of(&alice()).is_empty());
        open_standard(alice(), first);
        System::set_block_number(12);
        open_standard(alice(), second);
        // Seed slow prices, then pump only the live mid-block spot on `second`.
        step_lending(1);
        let slow = ShortSlowPrice::<Test>::get(second).expect("slow price seeded");
        set_spot(second, 1.0);

        let view = Lending::position_view(&alice(), second).unwrap();
        let pos = position(alice(), second).unwrap();
        assert_eq!(view.netuid, second);
        assert_eq!(view.position, pos);
        assert_eq!(view.custody, custody(alice(), second));
        assert_eq!(view.notional, value_floor(Q, spot(second)));
        assert!(view.notional.abs_diff(1_000 * RAO) < RAO / 1_000);
        // Interest rate stretches with ShortSlowPrice, not the live mid-block spot.
        assert_eq!(ShortSlowPrice::<Test>::get(second), Some(slow));
        let short = ShortParamsStore::<Test>::get();
        let lending = LendingParamsStore::<Test>::get();
        let util_second = Lending::short_rate_bps(second, &lending, &short);
        assert_eq!(view.rate_bps, pos.rate_bps(util_second, 20_000, slow));
        assert_eq!(view.ends_from, 12 + 50_400);

        let all = Lending::positions_of(&alice());
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], Lending::position_view(&alice(), first).unwrap());
        assert_eq!(all[1], view);
        let util_first = Lending::short_rate_bps(first, &lending, &short);
        assert_eq!(
            all[0].rate_bps,
            position(alice(), first).unwrap().rate_bps(
                util_first,
                20_000,
                Lending::short_interest_price(first)
            )
        );
        assert_eq!(all[0].ends_from, 1 + 50_400);
        assert!(Lending::positions_of(&bob()).is_empty());
    });
}

#[test]
fn quote_open_short_is_the_open_and_changes_nothing() {
    new_test_ext().execute_with(|| {
        // Minted so a large q's proceeds alone stay under the 1% L+P cap. Advance a block
        // after each close so the same-block closed hold does not stack into the next open.
        minted_shorts();
        let netuid = lending_subnet();
        for q in [Q, 150 * RAO, 4_321 * RAO + 17] {
            step_lending(1);
            let root = storage_root(StateVersion::V1);
            let before = spot(netuid);
            let quote = Lending::quote_open_short(netuid, q).unwrap();
            assert_eq!(storage_root(StateVersion::V1), root);
            // Notional uses start-of-block spot; cover uses max(spot, slow).
            assert_eq!(quote.notional, value_floor(q, before));
            let cover_bps = ShortParamsStore::<Test>::get().cover_bps;
            assert_eq!(
                quote.cover,
                short_cover(
                    q,
                    quote.proceeds,
                    Lending::cover_spot(netuid, before),
                    cover_bps
                )
                .unwrap()
            );
            assert_eq!(quote.min_collateral, quote.cover - quote.proceeds);

            let who = trader(q % 97);
            System::reset_events();
            assert_ok!(Lending::open_short(
                RuntimeOrigin::signed(who),
                netuid,
                q,
                quote.min_collateral,
                quote.proceeds
            ));
            assert_eq!(
                last_event(),
                Event::PositionOpened {
                    who,
                    netuid,
                    q,
                    proceeds: quote.proceeds,
                    collateral: quote.min_collateral,
                }
            );
            assert_ok!(Lending::close_short(
                RuntimeOrigin::signed(who),
                netuid,
                u64::MAX
            ));
        }
    });
}

#[test]
fn quote_open_short_fails_as_the_open_would_before_it_reads_the_caller() {
    new_test_ext().execute_with(|| {
        minted_shorts();
        let netuid = lending_subnet();
        let quote = |netuid, q| Lending::quote_open_short(netuid, q);
        assert_eq!(quote(netuid, 0), Err(Error::<Test>::InvalidAmount.into()));
        assert_eq!(
            quote(netuid, u64::MAX),
            Err(Error::<Test>::AlphaSupplyCap.into())
        );
        assert_eq!(
            quote(netuid, 50 * RAO),
            Err(Error::<Test>::BelowMinNotional.into())
        );
        assert_eq!(
            quote(netuid, 6_000 * RAO),
            Err(Error::<Test>::ShortInterestCapExceeded.into())
        );
        assert_eq!(
            quote(NetUid::from(9), Q),
            Err(Error::<Test>::StableSubnetNotAllowed.into())
        );
        // A caller's own short does not change the quote of the next one.
        open_standard(alice(), netuid);
        assert_ok!(quote(netuid, Q));
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_eq!(
            quote(netuid, Q),
            Err(Error::<Test>::ShortingDisabled.into())
        );
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_eq!(
            quote(netuid, Q),
            Err(Error::<Test>::DissolutionInProgress.into())
        );
    });
}

#[test]
fn quote_close_short_is_the_close_and_changes_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_eq!(
            Lending::quote_close_short(&alice(), netuid),
            Err(Error::<Test>::NoPosition.into())
        );
        open_standard(alice(), netuid);
        step_lending(777);
        let root = storage_root(StateVersion::V1);
        let quote = Lending::quote_close_short(&alice(), netuid).unwrap();
        assert_eq!(storage_root(StateVersion::V1), root);
        assert!(quote.interest > 0);
        let before = balance(&alice());
        System::reset_events();
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            quote.cost
        ));
        assert_eq!(
            last_event(),
            Event::PositionClosed {
                who: alice(),
                netuid,
                alpha: Q,
                cost: quote.cost,
                refund: quote.refund,
            }
        );
        assert_eq!(balance(&alice()), before + quote.refund);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_eq!(
            Lending::quote_close_short(&alice(), netuid),
            Err(Error::<Test>::DissolutionInProgress.into())
        );
    });
}

#[test]
fn long_params_shows_the_switch_and_the_long_parameters() {
    new_test_ext().execute_with(|| {
        let view = Lending::long_params_view();
        assert!(!view.is_longing_enabled);
        assert_eq!(view.long, LongParams::default());
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        let new = LongParams {
            dump_cover_bps: 25_000,
            max_long_share_bps: 300,
            max_long_duration_blocks: 10_000,
            ..LongParamsStore::<Test>::get()
        };
        assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), new.clone()));
        let view = Lending::long_params_view();
        assert!(view.is_longing_enabled);
        assert_eq!(view.long, new);
        // The shorting switch is not in this view, and did not move.
        assert!(!Lending::params_view().is_shorting_enabled);
    });
}

#[test]
fn market_shows_the_lift_total_the_room_under_the_lift_cap_and_the_long_base_rate() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let empty = Lending::market_view(netuid).unwrap();
        assert_eq!(empty.long_lift_total, 0);
        // The largest lift the 1% cap allows on a pool with no long.
        assert_eq!(empty.long_cap_room, POOL_TAO / 101);
        // Short base tracks measured yield (seeded 2,000); no APR floor.
        assert_eq!(empty.base_rate_bps, 2_000);
        assert_eq!(empty.staker_yield_bps, 2_000);
        // Long yield still uses root proportion; long base keeps its APR floor.
        assert_eq!(empty.long_base_rate_bps, 2_000);

        open_standard_long(alice(), netuid);
        let view = Lending::market_view(netuid).unwrap();
        assert_eq!(view.long_lift_total, LIFT);
        assert_eq!(view.pool_tao, POOL_TAO - LIFT);
        // The lift did not move the price, and it is not in the shorts' books.
        assert_eq!(view.spot_price, empty.spot_price);
        assert_eq!(
            (view.synthetic_outstanding, view.short_proceeds_total),
            (0, 0)
        );
        // The room is exact: a lift of the room opens, and one rao more does not.
        let room = view.long_cap_room;
        assert!(within_share(
            u128::from(LIFT + room),
            view.pool_tao - room,
            100
        ));
        assert!(!within_share(
            u128::from(LIFT + room + 1),
            view.pool_tao - room - 1,
            100
        ));
        assert_eq!(
            open_long(bob(), netuid, room + 1, 60_000 * RAO),
            Err(Error::<Test>::LongInterestCapExceeded.into())
        );
        assert_ok!(open_long(bob(), netuid, room, 60_000 * RAO));
        assert_eq!(Lending::market_view(netuid).unwrap().long_cap_room, 0);
    });
}

#[test]
fn long_position_and_longs_of_show_each_long_as_its_next_charge_will_read_it() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_eq!(Lending::long_position_view(&alice(), netuid), None);
        assert!(Lending::longs_of(&alice()).is_empty());
        let other = another_subnet(1);
        give_stake(alice(), long_hotkey(), other, START_STAKE);
        open_standard_long(alice(), netuid);
        open_standard_long(alice(), other);
        // A short of the same coldkey is not a long.
        open_standard(alice(), netuid);
        let view = Lending::long_position_view(&alice(), netuid).unwrap();
        assert_eq!(view.netuid, netuid);
        assert_eq!(view.position, long(alice(), netuid).unwrap());
        assert_eq!(view.sale_value, sale(netuid, LONG_COLLATERAL));
        assert_eq!(view.rate_bps, 2_000);
        assert_eq!(view.ends_from, 1 + 50_400);
        let all = Lending::longs_of(&alice());
        assert_eq!(
            all.iter().map(|view| view.netuid).collect::<Vec<_>>(),
            vec![netuid, other]
        );
        assert_eq!(Lending::positions_of(&alice()).len(), 1);
        // The rate follows the sale value of the collateral.
        set_spot(netuid, 0.001);
        let view = Lending::long_position_view(&alice(), netuid).unwrap();
        assert!(view.sale_value < LIFT);
        assert!(view.rate_bps > 2_000);
        assert_eq!(view.sale_value, sale(netuid, LONG_COLLATERAL));
    });
}

#[test]
fn quote_open_long_reads_what_the_open_reads_and_changes_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let root = storage_root(StateVersion::V1);
        let quote = Lending::quote_open_long(netuid, LIFT, LONG_COLLATERAL).unwrap();
        assert_eq!(storage_root(StateVersion::V1), root);
        assert_eq!(quote.lifted_alpha, 1_000 * RAO);
        // The alpha the open asks for is the dump cover of the lift, with its headroom:
        // the collateral and the lifted alpha reach it.
        assert_eq!(
            Some(quote.required_alpha),
            Lending::dump_cover(
                netuid,
                &LiftedPool {
                    tao: POOL_TAO,
                    alpha: POOL_ALPHA,
                    lifted_tao: LIFT,
                    lifted_alpha: quote.lifted_alpha,
                },
                LONG_COLLATERAL,
                &LongParamsStore::<Test>::get(),
            )
        );
        assert!(quote.required_alpha > 0);
        assert!(LONG_COLLATERAL + quote.lifted_alpha >= quote.required_alpha);
        // The open does what the quote said.
        System::reset_events();
        open_standard_long(alice(), netuid);
        assert_eq!(
            last_event(),
            Event::LongOpened {
                who: alice(),
                netuid,
                lifted_tao: LIFT,
                lifted_alpha: quote.lifted_alpha,
                collateral: LONG_COLLATERAL,
            }
        );
        // The cover is reported, not checked: too little collateral is quoted with the
        // alpha it would need.
        let thin = Lending::quote_open_long(netuid, LIFT, 100 * RAO).unwrap();
        assert!(100 * RAO + thin.lifted_alpha < thin.required_alpha);
        // With the check off, the quote asks for nothing.
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            LongParams {
                dump_cover_bps: 0,
                ..LongParams::default()
            }
        ));
        assert_eq!(
            Lending::quote_open_long(netuid, LIFT, 100 * RAO)
                .unwrap()
                .required_alpha,
            0
        );
    });
}

#[test]
fn quote_open_long_fails_as_the_open_would_before_it_reads_the_caller() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let quote = |lift: u64| Lending::quote_open_long(netuid, lift, LONG_COLLATERAL);
        assert_eq!(quote(0), Err(Error::<Test>::InvalidAmount.into()));
        assert_eq!(quote(POOL_TAO), Err(Error::<Test>::InvalidAmount.into()));
        assert_eq!(quote(RAO), Err(Error::<Test>::BelowMinNotional.into()));
        assert_eq!(
            quote(POOL_TAO / 101 + 1),
            Err(Error::<Test>::LongInterestCapExceeded.into())
        );
        assert_eq!(
            Lending::quote_open_long(NetUid::from(77), LIFT, LONG_COLLATERAL),
            Err(Error::<Test>::StableSubnetNotAllowed.into())
        );
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_eq!(
            quote(LIFT),
            Err(Error::<Test>::DissolutionInProgress.into())
        );
        assert_ok!(Lending::set_is_longing_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_eq!(quote(LIFT), Err(Error::<Test>::LongingDisabled.into()));
    });
}

#[test]
fn quote_close_long_is_the_close_and_changes_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_eq!(
            Lending::quote_close_long(&alice(), netuid),
            Err(Error::<Test>::NoPosition.into())
        );
        open_standard_long(alice(), netuid);
        step_lending(400);
        let root = storage_root(StateVersion::V1);
        let quote = Lending::quote_close_long(&alice(), netuid).unwrap();
        assert_eq!(storage_root(StateVersion::V1), root);
        let held = balance(&alice());
        let staked = stake(alice(), netuid);
        System::reset_events();
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert_eq!(
            last_event(),
            Event::LongClosed {
                who: alice(),
                netuid,
                lifted_tao: quote.lifted_tao,
                lifted_alpha: quote.lifted_alpha,
                interest_burned: quote.interest_burned,
                collateral_returned: quote.collateral_returned,
            }
        );
        assert_eq!(
            long_charges(),
            vec![(alice(), quote.interest_burned, quote.alpha_sold, 2_000)]
        );
        assert_eq!(balance(&alice()), held - quote.lifted_tao);
        assert_eq!(stake(alice(), netuid), staked + quote.collateral_returned);
        assert_eq!(
            quote.collateral_returned,
            LONG_COLLATERAL - quote.alpha_sold
        );
        assert!(quote.interest_burned > 0);
    });
}
