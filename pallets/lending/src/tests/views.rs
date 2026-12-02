//! The runtime API views and quotes (spec section 13): a quote is what the call does.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use sp_io::storage::root as storage_root;
use sp_runtime::StateVersion;
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::{
    Error, Event, LendingParamsStore, ShortParamsStore,
    math::{value_floor, within_share},
    params::{LendingParams, WorkBudgets},
};

#[test]
fn params_shows_the_switch_every_group_and_a_pending_one() {
    new_test_ext().execute_with(|| {
        let view = Lending::params_view();
        assert!(!view.is_shorting_enabled);
        assert_eq!(view.short, ShortParamsStore::<Test>::get());
        assert_eq!(view.lending, LendingParamsStore::<Test>::get());
        assert_eq!(view.pending_lending, None);
        assert_eq!(view.budgets, Lending::work_budgets());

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
        // The budgets shown are the ones in force: clamped to the hard maxima.
        crate::WorkBudgetsStore::<Test>::put(WorkBudgets {
            max_charges_per_block: u32::MAX,
            max_expiries_per_block: 2,
            settlement_batch_size: 3,
        });
        let view = Lending::params_view();
        assert!(view.is_shorting_enabled);
        assert_eq!(view.lending.apr_bps, 2_000);
        assert_eq!(view.pending_lending, Some((raise, 1 + 21_600)));
        assert_eq!(
            view.budgets,
            WorkBudgets {
                max_charges_per_block: MAX_CHARGES_LIMIT,
                max_expiries_per_block: 2,
                settlement_batch_size: 3,
            }
        );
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
        assert_eq!((empty.staker_yield_bps, empty.base_rate_bps), (0, 2_000));
        assert!(empty.in_emission_set && !empty.is_dissolving);
        // The room under a 1% cap on the pool as a sale leaves it: `T / 101`.
        assert_eq!(empty.cap_room, POOL_TAO / 101);

        open_standard(alice(), netuid);
        let pos = position(alice(), netuid).unwrap();
        let view = Lending::market_view(netuid).unwrap();
        assert_eq!(view.synthetic_outstanding, Q);
        assert_eq!(view.short_proceeds_total, pos.proceeds);
        assert_eq!(
            (view.pool_tao, view.pool_alpha),
            (pool_tao(netuid), pool_alpha(netuid))
        );
        assert!(view.cap_room < empty.cap_room - pos.proceeds);
        // A sale of the room's size fits the cap; the fee makes the true limit a little
        // lower, so a sale a little over it does not.
        let room = view.cap_room;
        assert!(within_share(
            u128::from(pos.proceeds + room),
            view.pool_tao - room,
            100
        ));
        assert!(!within_share(
            u128::from(pos.proceeds + room + 2),
            view.pool_tao - room - 2,
            100
        ));

        // A dissolving subnet is still shown, with its flag.
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        let view = Lending::market_view(netuid).unwrap();
        assert!(view.is_dissolving && !view.in_emission_set);
        assert_eq!(view.synthetic_outstanding, Q);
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
        set_spot(second, 1.0);

        let view = Lending::position_view(&alice(), second).unwrap();
        let pos = position(alice(), second).unwrap();
        assert_eq!(view.netuid, second);
        assert_eq!(view.position, pos);
        assert_eq!(view.custody, custody(alice(), second));
        assert_eq!(view.notional, value_floor(Q, spot(second)));
        assert!(view.notional.abs_diff(1_000 * RAO) < RAO / 1_000);
        assert_eq!(view.rate_bps, pos.rate_bps(spot(second), 2_000, 20_000));
        assert!(view.rate_bps > 4_000);
        assert_eq!(view.expires_at, 12 + 50_400);

        let all = Lending::positions_of(&alice());
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], Lending::position_view(&alice(), first).unwrap());
        assert_eq!(all[1], view);
        assert_eq!(all[0].rate_bps, 2_000);
        assert_eq!(all[0].expires_at, 1 + 50_400);
        assert!(Lending::positions_of(&bob()).is_empty());
    });
}

#[test]
fn quote_open_short_is_the_open_and_changes_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        for q in [Q, 150 * RAO, 4_321 * RAO + 17] {
            let root = storage_root(StateVersion::V1);
            let before = spot(netuid);
            let quote = Lending::quote_open_short(netuid, q).unwrap();
            assert_eq!(storage_root(StateVersion::V1), root);
            // The size and the cover read the price before the sale.
            assert_eq!(quote.notional, value_floor(q, before));
            assert_eq!(quote.cover, 4 * quote.notional.max(quote.proceeds));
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
            Err(Error::<Test>::SubnetNotInEmission.into())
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
