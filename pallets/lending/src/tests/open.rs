//! `open_short`: the ten checks in their order, what a successful open writes, and the
//! invariants every open ends with (spec sections 3 to 5; invariants 1 to 6).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use pallet_subtensor::{
    FirstEmissionBlockNumber, NetworkRegistrationAllowed, SubnetAlphaOut, SubnetVolume,
    SubtokenEnabled, TotalStake,
};
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    Due, Error, Event, Expiries, HolderPositions, LendingParamsStore, NextDue, ShortParamsStore,
    TotalPositions,
    math::{ALPHA_SUPPLY_CAP, short_cover, value_floor, within_share},
    params::{LendingParams, ShortParams},
};

fn open(who: U256, netuid: NetUid, q: u64, collateral: u64, min_tao_out: u64) -> DispatchResult {
    Lending::open_short(
        RuntimeOrigin::signed(who),
        netuid,
        q,
        collateral,
        min_tao_out,
    )
}

type DispatchResult = frame_support::dispatch::DispatchResult;

#[test]
fn an_open_mints_sells_locks_and_records() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let issued = alpha_issuance(netuid);
        let pool_before = (pool_tao(netuid), pool_alpha(netuid));
        let stake_before = TotalStake::<Test>::get().to_u64();
        let tao_issued = tao_issuance();
        let author_before = balance(&U256::from(BLOCK_AUTHOR));
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        System::set_block_number(7);
        System::reset_events();

        assert_ok!(open(alice(), netuid, Q, COLLATERAL, quote.proceeds));

        // The position: what was minted, what the sale paid and what was locked.
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(
            (pos.q, pos.proceeds, pos.collateral),
            (Q, quote.proceeds, COLLATERAL)
        );
        assert_eq!((pos.opened_at, pos.accrual.last_accrued), (7, 7));
        assert_eq!((pos.accrual.due, pos.accrual.remainder), (0, 0));
        // The first interest charge is one interval after the open.
        assert_eq!(pos.charge_at, 7 + 1_800);
        assert!(Due::<Test>::contains_key(pos.charge_at, (netuid, alice())));
        assert_eq!(NextDue::<Test>::get(), Some(pos.charge_at));
        assert!(Expiries::<Test>::contains_key((
            7u64.to_be_bytes(),
            netuid,
            alice()
        )));
        assert_eq!(HolderPositions::<Test>::get(alice()).to_vec(), vec![netuid]);
        assert_eq!(TotalPositions::<Test>::get(), 1);
        assert_eq!(books(netuid), (Q, 0, pos.proceeds));
        assert_eq!(
            lending_events(),
            vec![Event::PositionOpened {
                who: alice(),
                netuid,
                q: Q,
                proceeds: pos.proceeds,
                collateral: COLLATERAL,
            }]
        );

        // Custody holds the proceeds and the collateral; the holder paid the collateral only.
        assert_eq!(
            balance(&custody(alice(), netuid)),
            pos.proceeds + COLLATERAL
        );
        assert_eq!(balance(&alice()), START_BALANCE - COLLATERAL);

        // Invariant 6: issuance rose by exactly `q`, and all of it is in the pool (the fee
        // alpha of the sale is sold into the pool for the block author).
        assert_eq!(alpha_issuance(netuid), issued + Q);
        assert_eq!(pool_alpha(netuid), pool_before.1 + Q);
        assert_eq!(
            SubnetAlphaOut::<Test>::get(netuid).to_u64(),
            1_000_000 * RAO
        );
        // The pool paid the proceeds and the author's fee; no TAO was created or destroyed.
        let author_fee = balance(&U256::from(BLOCK_AUTHOR)) - author_before;
        assert!(author_fee > 0);
        assert_eq!(pool_tao(netuid), pool_before.0 - pos.proceeds - author_fee);
        assert_eq!(
            TotalStake::<Test>::get().to_u64(),
            stake_before - pos.proceeds - author_fee
        );
        assert_eq!(tao_issuance(), tao_issued);
        assert_invariants();
    });
}

#[test]
fn the_sale_is_the_normal_swap_and_counts_as_volume() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let volume = SubnetVolume::<Test>::get(netuid);
        open_standard(alice(), netuid);
        assert!(SubnetVolume::<Test>::get(netuid) > volume);
    });
}

#[test]
fn check_1_shorting_must_be_enabled() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::ShortingDisabled
        );
        // The switch is the first check: it wins over every later one.
        assert_noop!(
            open(alice(), NetUid::from(99), 0, 0, u64::MAX),
            Error::<Test>::ShortingDisabled
        );
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert_ok!(open(alice(), netuid, Q, COLLATERAL, 0));
    });
}

#[test]
fn an_unsigned_or_root_origin_cannot_open() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_noop!(
            Lending::open_short(RuntimeOrigin::root(), netuid, Q, COLLATERAL, 0),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Lending::open_short(RuntimeOrigin::none(), netuid, Q, COLLATERAL, 0),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn check_2_the_subnet_must_not_be_dissolving() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::DissolutionInProgress
        );
        // It wins over the emission set (the flag took the subnet out of it) and the amount.
        assert_noop!(
            open(alice(), netuid, 0, 0, 0),
            Error::<Test>::DissolutionInProgress
        );
        // And it holds through the cleanup, until the subnet is gone.
        run_block_idle();
        if cleanup_pending(netuid) {
            assert_noop!(
                open(alice(), netuid, Q, COLLATERAL, 0),
                Error::<Test>::DissolutionInProgress
            );
        }
    });
}

#[test]
fn check_3_the_subnet_must_be_in_the_emission_set() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // A subnet that does not exist.
        assert_noop!(
            open(alice(), NetUid::from(77), Q, COLLATERAL, 0),
            Error::<Test>::SubnetNotInEmission
        );
        // Root is never emitted to.
        assert_noop!(
            open(alice(), NetUid::ROOT, Q, COLLATERAL, 0),
            Error::<Test>::SubnetNotInEmission
        );
        // Each condition of `get_subnets_to_emit_to`, one at a time.
        FirstEmissionBlockNumber::<Test>::remove(netuid);
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::SubnetNotInEmission
        );
        FirstEmissionBlockNumber::<Test>::insert(netuid, 0);

        SubtokenEnabled::<Test>::insert(netuid, false);
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::SubnetNotInEmission
        );
        SubtokenEnabled::<Test>::insert(netuid, true);

        NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::SubnetNotInEmission
        );
        // It wins over the amount check.
        assert_noop!(
            open(alice(), netuid, 0, 0, 0),
            Error::<Test>::SubnetNotInEmission
        );
        NetworkRegistrationAllowed::<Test>::insert(netuid, true);

        assert_ok!(open(alice(), netuid, Q, COLLATERAL, 0));
    });
}

#[test]
fn check_4_one_short_per_coldkey_per_subnet() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::PositionExists
        );
        // It wins over the amount check.
        assert_noop!(
            open(alice(), netuid, 0, 0, 0),
            Error::<Test>::PositionExists
        );
        // Another coldkey opens on the same subnet, and Alice on another subnet.
        open_standard(bob(), netuid);
        let other = another_subnet(1);
        open_standard(alice(), other);
        assert_eq!(TotalPositions::<Test>::get(), 3);
        assert_invariants();
    });
}

#[test]
fn check_4_the_per_holder_limit() {
    new_test_ext().execute_with(|| {
        let first = lending_subnet();
        let mut subnets = vec![first];
        for index in 1..MAX_POSITIONS_PER_HOLDER as u64 {
            subnets.push(another_subnet(index));
        }
        for netuid in &subnets {
            open_standard(alice(), *netuid);
        }
        assert_eq!(
            HolderPositions::<Test>::get(alice()).len(),
            MAX_POSITIONS_PER_HOLDER as usize
        );
        let extra = another_subnet(50);
        assert_noop!(
            open(alice(), extra, Q, COLLATERAL, 0),
            Error::<Test>::TooManyPositions
        );
        // It wins over the amount check, and the limit is per holder.
        assert_noop!(
            open(alice(), extra, 0, 0, 0),
            Error::<Test>::TooManyPositions
        );
        assert_ok!(open(bob(), extra, Q, COLLATERAL, 0));
        // Closing one makes room again.
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            first,
            u64::MAX
        ));
        assert_ok!(open(alice(), extra, Q, COLLATERAL, 0));
        assert_invariants();
    });
}

#[test]
fn check_5_the_amount_and_the_supply_cap() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_noop!(
            open(alice(), netuid, 0, COLLATERAL, 0),
            Error::<Test>::InvalidAmount
        );
        // Issuance is the pool's alpha plus the alpha outside it: leave room for one rao
        // less than the mint.
        let in_pool = pool_alpha(netuid);
        SubnetAlphaOut::<Test>::insert(
            netuid,
            AlphaBalance::from(ALPHA_SUPPLY_CAP - in_pool - Q + 1),
        );
        assert_eq!(alpha_issuance(netuid), ALPHA_SUPPLY_CAP - Q + 1);
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::AlphaSupplyCap
        );
        // It wins over the slippage bound.
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, u64::MAX),
            Error::<Test>::AlphaSupplyCap
        );
        assert_noop!(
            open(alice(), netuid, u64::MAX, COLLATERAL, 0),
            Error::<Test>::AlphaSupplyCap
        );
        // Exactly at the cap is allowed.
        SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(ALPHA_SUPPLY_CAP - in_pool - Q));
        assert_ok!(open(alice(), netuid, Q, COLLATERAL, 0));
        assert_eq!(alpha_issuance(netuid), ALPHA_SUPPLY_CAP);
        assert_invariants();
    });
}

#[test]
fn check_6_the_sale_must_pay_min_tao_out() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, quote.proceeds + 1),
            Error::<Test>::SlippageExceeded
        );
        // It wins over the minimum size, the cap, the cover and the balance.
        assert_noop!(
            open(alice(), netuid, RAO, 0, u64::MAX),
            Error::<Test>::SlippageExceeded
        );
        assert_ok!(open(alice(), netuid, Q, COLLATERAL, quote.proceeds));
    });
}

#[test]
fn check_7_the_minimum_size_is_read_at_the_slow_price() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // 10 TAO at a slow price just under 0.1: 100 alpha is a hair short of it.
        let slow_price = slow(netuid);
        assert!(value_floor(100 * RAO, slow_price) < 10 * RAO);
        assert_noop!(
            open(alice(), netuid, 100 * RAO, COLLATERAL, 0),
            Error::<Test>::BelowMinNotional
        );
        // It wins over the cover and the balance.
        assert_noop!(
            open(alice(), netuid, 50 * RAO, 0, 0),
            Error::<Test>::BelowMinNotional
        );
        let enough = 100 * RAO + 1;
        assert!(value_floor(enough, slow_price) >= 10 * RAO);
        assert_ok!(open(alice(), netuid, enough, COLLATERAL, 0));

        // The size is `q * S`, not the proceeds: with the slow price halved, twice the alpha
        // is needed, whatever the sale pays.
        set_slow(netuid, 0.05);
        assert_noop!(
            open(bob(), netuid, 199 * RAO, COLLATERAL, 0),
            Error::<Test>::BelowMinNotional
        );
        assert_ok!(open(bob(), netuid, 201 * RAO, COLLATERAL, 0));
        // And the parameter is live.
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            LendingParams {
                min_notional: RAO,
                ..LendingParamsStore::<Test>::get()
            }
        ));
        assert_ok!(open(carol(), netuid, 21 * RAO, COLLATERAL, 0));
        assert_invariants();
    });
}

#[test]
fn check_8_the_open_interest_cap_on_the_live_pool() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // 1% of about 50,000 TAO is about 500 TAO: 6,000 alpha sells for more.
        assert_noop!(
            open(alice(), netuid, 6_000 * RAO, 10_000 * RAO, 0),
            Error::<Test>::ShortInterestCapExceeded
        );
        // It wins over the cover and the balance.
        assert_noop!(
            open(alice(), netuid, 6_000 * RAO, 0, 0),
            Error::<Test>::ShortInterestCapExceeded
        );
        // The cap is on the sum over the subnet's shorts: four shorts of 1,200 alpha (about
        // 119 TAO each) fit under it, the fifth does not.
        let q = 1_200 * RAO;
        for who in [alice(), bob(), carol(), dave()] {
            assert_ok!(open(who, netuid, q, COLLATERAL, 0));
            // Invariant 5, measured right after the open.
            assert!(within_share(
                u128::from(books(netuid).2),
                pool_tao(netuid),
                100
            ));
        }
        let eve = U256::from(2_000);
        fund(&eve, START_BALANCE);
        assert_noop!(
            open(eve, netuid, q, COLLATERAL, 0),
            Error::<Test>::ShortInterestCapExceeded
        );
        // A close frees its proceeds.
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(dave()),
            netuid,
            u64::MAX
        ));
        assert_ok!(open(eve, netuid, q, COLLATERAL, 0));
        assert_invariants();
    });
}

#[test]
fn check_8_the_cap_is_exact_at_its_boundary() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Find the largest `q` the cap admits by bisection on the quote.
        let (mut low, mut high) = (Q, 6_000 * RAO);
        while high - low > 1 {
            let mid = low + (high - low) / 2;
            match Lending::quote_open_short(netuid, mid) {
                Ok(_) => low = mid,
                Err(error) => {
                    assert_eq!(error, Error::<Test>::ShortInterestCapExceeded.into());
                    high = mid;
                }
            }
        }
        assert_noop!(
            open(alice(), netuid, high, 10_000 * RAO, 0),
            Error::<Test>::ShortInterestCapExceeded
        );
        assert_ok!(open(alice(), netuid, low, 10_000 * RAO, 0));
        let total = u128::from(books(netuid).2);
        let pool = pool_tao(netuid);
        // Invariant 5 holds, and with almost no room left: the sum is within a few rao of 1%
        // of the pool as the sale left it.
        assert!(within_share(total, pool, 100));
        assert!(!within_share(total + 2_000, pool, 100));
        // The spec's arithmetic: the sum is at most `T0 / 101`.
        assert!(total <= u128::from(POOL_TAO) / 101);
        assert_invariants();
    });
}

#[test]
fn the_cap_follows_its_parameter() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_share_bps: 1,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        // 0.01% of 50,000 TAO is 5 TAO.
        assert_noop!(
            open(alice(), netuid, Q, COLLATERAL, 0),
            Error::<Test>::ShortInterestCapExceeded
        );
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                max_short_share_bps: 5_000,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        // 50%: the spec's table, at most `T0 / 3`.
        assert_ok!(open(alice(), netuid, 150_000 * RAO, 60_000 * RAO, 0));
        let total = u128::from(books(netuid).2);
        assert!(within_share(total, pool_tao(netuid), 5_000));
        assert!(total <= u128::from(POOL_TAO) / 3);
        assert_invariants();
    });
}

#[test]
fn check_9_the_cover_is_exact_at_its_boundary() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        // Spot is at the slow price and the sale pays a little less than `q * S`.
        assert!(quote.notional > quote.proceeds);
        assert_eq!(quote.cover, 4 * quote.notional);
        assert_eq!(quote.min_collateral, quote.cover - quote.proceeds);
        assert_noop!(
            open(alice(), netuid, Q, quote.min_collateral - 1, 0),
            Error::<Test>::CoverageNotMet
        );
        // It wins over the balance.
        let pauper = U256::from(3_000);
        assert_noop!(open(pauper, netuid, Q, 0, 0), Error::<Test>::CoverageNotMet);
        assert_ok!(open(alice(), netuid, Q, quote.min_collateral, 0));
        // Invariant 4.
        let pos = position(alice(), netuid).unwrap();
        let cover = short_cover(pos.q, pos.proceeds, slow(netuid), 40_000).unwrap();
        assert_eq!(pos.collateral + pos.proceeds, cover);
        assert_invariants();
    });
}

#[test]
fn the_cover_values_a_short_at_the_larger_of_proceeds_and_debt() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // The slow price lags far below spot: the sale pays much more than `q * S`.
        set_slow(netuid, 0.02);
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        assert!(quote.proceeds > 4 * quote.notional);
        assert_eq!(quote.cover, 4 * quote.proceeds);
        assert_eq!(quote.min_collateral, 3 * quote.proceeds);
        // The slow price far above spot: the debt is the larger.
        set_slow(netuid, 0.5);
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        assert_eq!(quote.notional, 500 * RAO);
        assert_eq!(quote.cover, 2_000 * RAO);
        assert_eq!(quote.min_collateral, 2_000 * RAO - quote.proceeds);
    });
}

#[test]
fn the_cover_follows_its_parameter() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // At the lowest multiple, 1x, a sale that pays `q * S` or more needs no collateral.
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                cover_bps: 10_000,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        set_slow(netuid, 0.09);
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        assert_eq!(quote.min_collateral, 0);
        assert_ok!(open(alice(), netuid, Q, 0, 0));
        let pos = position(alice(), netuid).unwrap();
        assert_eq!(pos.collateral, 0);
        assert_eq!(balance(&alice()), START_BALANCE);
        assert_invariants();
        // At the highest, 10x.
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            ShortParams {
                cover_bps: 100_000,
                ..ShortParamsStore::<Test>::get()
            }
        ));
        let quote = Lending::quote_open_short(netuid, Q).unwrap();
        assert_eq!(quote.min_collateral, 9 * quote.proceeds);
        assert_noop!(
            open(bob(), netuid, Q, quote.min_collateral - 1, 0),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open(bob(), netuid, Q, quote.min_collateral, 0));
        assert_invariants();
    });
}

#[test]
fn check_10_the_caller_must_be_able_to_pay_the_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let poor = U256::from(3_000);
        fund(&poor, COLLATERAL);
        // The whole balance cannot leave: the account keeps its existential deposit.
        assert_noop!(
            open(poor, netuid, Q, COLLATERAL, 0),
            Error::<Test>::InsufficientBalance
        );
        assert_noop!(
            open(poor, netuid, Q, COLLATERAL - EXISTENTIAL_DEPOSIT + 1, 0),
            Error::<Test>::InsufficientBalance
        );
        assert_ok!(open(poor, netuid, Q, COLLATERAL - EXISTENTIAL_DEPOSIT, 0));
        assert_eq!(balance(&poor), EXISTENTIAL_DEPOSIT);
        assert_invariants();
    });
}

#[test]
fn a_collateral_that_overflows_the_holdings_is_refused() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // C + P does not fit in 64 bits.
        assert_noop!(
            open(alice(), netuid, Q, u64::MAX, 0),
            Error::<Test>::Overflow
        );
        assert_noop!(
            open(alice(), netuid, Q, u64::MAX - 90 * RAO, 0),
            Error::<Test>::Overflow
        );
        assert_invariants();
    });
}

#[test]
fn a_refused_open_leaves_nothing_behind() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        let before = (
            pool_tao(netuid),
            pool_alpha(netuid),
            alpha_issuance(netuid),
            tao_issuance(),
            balance(&alice()),
            balance(&U256::from(BLOCK_AUTHOR)),
            TotalStake::<Test>::get(),
        );
        // Every check that runs after the sale: the sale is rolled back with the call.
        for (q, collateral, min_out) in [
            (Q, COLLATERAL, u64::MAX),
            (50 * RAO, COLLATERAL, 0),
            (6_000 * RAO, COLLATERAL, 0),
            (Q, RAO, 0),
            (Q, START_BALANCE, 0),
            (Q, u64::MAX, 0),
        ] {
            assert!(open(alice(), netuid, q, collateral, min_out).is_err());
            assert_eq!(
                before,
                (
                    pool_tao(netuid),
                    pool_alpha(netuid),
                    alpha_issuance(netuid),
                    tao_issuance(),
                    balance(&alice()),
                    balance(&U256::from(BLOCK_AUTHOR)),
                    TotalStake::<Test>::get(),
                )
            );
            assert_eq!(books(netuid), (0, 0, 0));
            assert_eq!(TotalPositions::<Test>::get(), 0);
        }
        assert_invariants();
    });
}

#[test]
fn opens_trade_on_weighted_pools_as_the_swap_does() {
    for weight in [10, 30, 50, 70, 90] {
        new_test_ext().execute_with(|| {
            let netuid = lending_subnet_weighted(weight);
            uncap(netuid);
            let issued = alpha_issuance(netuid);
            let quote = Lending::quote_open_short(netuid, Q).unwrap();
            // The quote is the open: the same proceeds, to the rao.
            assert_ok!(open(
                alice(),
                netuid,
                Q,
                quote.min_collateral,
                quote.proceeds
            ));
            let pos = position(alice(), netuid).unwrap();
            assert_eq!(pos.proceeds, quote.proceeds, "weight {weight}");
            assert_eq!(pos.collateral, quote.min_collateral);
            assert_eq!(alpha_issuance(netuid), issued + Q);
            assert_invariants();
        });
    }
}

#[test]
fn without_a_block_author_the_sale_fee_is_burned_and_issuance_still_rises_by_q() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        AuthorKnown::set(false);
        let issued = alpha_issuance(netuid);
        let pool = pool_alpha(netuid);
        open_standard(alice(), netuid);
        // The fee alpha is burned, not sold: it stays counted in issuance, outside the pool.
        assert_eq!(alpha_issuance(netuid), issued + Q);
        assert!(pool_alpha(netuid) < pool + Q);
        assert_invariants();
    });
}

// PROTECTED_REGRESSION: a short's cover values it at max(P, q * S), never at q * S alone.
// With spot above S, a short re-minted block after block was covered by its own sale
// proceeds under a q * S cover: the minter posted no collateral of its own and gained about
// 1,144 TAO at an eight-times rise on a 5,000 TAO pool.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn a_remint_loop_above_the_slow_price_is_not_covered_by_its_proceeds_and_gains_nothing() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        // Spot is eight times the slow price.
        set_slow(netuid, 0.0125);
        let start = balance(&alice());
        let pool = pool_tao(netuid);
        let q = 1_000 * RAO;
        let debt = value_floor(q, slow(netuid));

        for round in 0..20u64 {
            let quote = Lending::quote_open_short(netuid, q).unwrap();
            // The sale alone pays more than `M * q * S`: a cover on `q * S` asks for nothing.
            assert!(quote.proceeds > 4 * debt, "round {round}");
            assert_noop!(
                open(alice(), netuid, q, 0, 0),
                Error::<Test>::CoverageNotMet
            );
            // Nor does the collateral of a `q * S` cover on top of the proceeds pass.
            assert_noop!(
                open(alice(), netuid, q, 4 * debt, 0),
                Error::<Test>::CoverageNotMet
            );
            assert_eq!(quote.min_collateral, 3 * quote.proceeds);
            assert_noop!(
                open(alice(), netuid, q, quote.min_collateral - 1, 0),
                Error::<Test>::CoverageNotMet
            );
            assert_ok!(open(alice(), netuid, q, quote.min_collateral, 0));
            let pos = position(alice(), netuid).unwrap();
            // Whatever was minted, the short holds `M` times its proceeds.
            assert!(pos.collateral + pos.proceeds >= 4 * pos.proceeds);
            step_lending(1);
            assert_ok!(Lending::close_short(
                RuntimeOrigin::signed(alice()),
                netuid,
                u64::MAX
            ));
            assert!(position(alice(), netuid).is_none());
            assert!(balance(&alice()) < start, "round {round}");
            step_lending(1);
        }

        // The minter holds no position and less TAO than it started with: the loop paid fees
        // and interest and gained nothing. Nor did the pool pay for it.
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(balance(&alice()) < start);
        assert!(pool_tao(netuid) >= pool);
        assert_invariants();
    });
}
