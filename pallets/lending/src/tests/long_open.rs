//! `open_long`: the ten checks in their order, what a successful open writes, and the
//! invariants every open ends with (`SPEC-longs.md` sections 3 to 5; invariants 1 to 5).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use pallet_subtensor::{
    FirstEmissionBlockNumber, NetworkRegistrationAllowed, SubnetAlphaIn, SubnetTAO,
    SubtokenEnabled, TotalStake,
};
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Due, Error, Event, Expiries, HolderPositions, IsLongingEnabled, IsShortingEnabled,
    LendingParamsStore, LongParamsStore, NextDue, TotalPositions,
    math::{RateSums, lifted_alpha, long_cover, value_floor, within_share},
    params::{LendingParams, LongParams},
    types::{DebtIndex, LongAccrual, LongPosition},
};

/// The least collateral whose sale into the pool of `netuid` now pays at least `tao`.
fn collateral_for(netuid: NetUid, tao: u64) -> u64 {
    let (mut low, mut high) = (0u64, 400_000 * RAO);
    assert!(sale(netuid, high) >= tao);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if sale(netuid, mid) >= tao {
            high = mid;
        } else {
            low = mid;
        }
    }
    high
}

fn set_long_params(change: impl FnOnce(&mut LongParams)) {
    let mut params = LongParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), params));
}

#[test]
fn an_open_lifts_the_pool_pays_the_holder_and_records_the_long() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        System::set_block_number(7);
        let balance_before = balance(&alice());
        let stake_before = stake(alice(), netuid);
        let (pool_tao_before, pool_alpha_before) = (pool_tao(netuid), pool_alpha(netuid));
        let alpha_out_before = alpha_out(netuid);
        let alpha_issued = alpha_issuance(netuid);
        let tao_issued = tao_issuance();
        let total_stake = TotalStake::<Test>::get().to_u64();
        let spot_before = spot(netuid);
        let quote = Lending::quote_open_long(netuid, LIFT, LONG_COLLATERAL).unwrap();
        // 100 TAO of a pool of 50,000 TAO and 500,000 alpha take 1,000 alpha with them.
        assert_eq!(quote.lifted_alpha, 1_000 * RAO);
        assert_eq!(quote.cover, 4 * LIFT);
        assert!(quote.sale_value >= quote.cover);

        System::reset_events();
        open_standard_long(alice(), netuid);

        // The position.
        assert_eq!(
            long(alice(), netuid),
            Some(LongPosition {
                lifted_tao: LIFT,
                lifted_alpha: quote.lifted_alpha,
                collateral: LONG_COLLATERAL,
                interest: LONG_INTEREST,
                hotkey: long_hotkey(),
                opened_at: 7,
                accrual: LongAccrual {
                    seen: RateSums::default(),
                    remainder: 0,
                    due: 0,
                },
                charge_at: 7 + 1_800,
            })
        );
        // The pool is thinner by the lift, in its own ratio: the price did not move.
        assert_eq!(pool_tao(netuid), pool_tao_before - LIFT);
        assert_eq!(pool_alpha(netuid), pool_alpha_before - quote.lifted_alpha);
        assert_eq!(spot(netuid), spot_before);
        // The holder got the lifted TAO and paid the interest balance into custody.
        assert_eq!(balance(&alice()), balance_before + LIFT - LONG_INTEREST);
        assert_eq!(balance(&long_custody(alice(), netuid)), LONG_INTEREST);
        // The collateral left the holder's stake.
        assert_eq!(stake(alice(), netuid), stake_before - LONG_COLLATERAL);
        // No alpha was minted or burned: the lifted alpha left the reserve for the alpha
        // outside the pool, where the collateral already was.
        assert_eq!(alpha_issuance(netuid), alpha_issued);
        assert_eq!(alpha_out(netuid), alpha_out_before + quote.lifted_alpha);
        // No TAO was minted or burned: the lifted TAO left the staked total for a balance.
        assert_eq!(tao_issuance(), tao_issued);
        assert_eq!(TotalStake::<Test>::get().to_u64(), total_stake - LIFT);
        // The books and the shared indexes.
        assert_eq!(lift_total(netuid), LIFT);
        assert_eq!(
            DebtIndexes::<Test>::get(netuid),
            Some(DebtIndex::starting_at(7))
        );
        assert!(Due::<Test>::contains_key(
            7 + 1_800,
            (Side::Long, netuid, alice())
        ));
        assert_eq!(NextDue::<Test>::get(), Some(7 + 1_800));
        assert!(Expiries::<Test>::contains_key((
            Side::Long,
            7u64.to_be_bytes(),
            netuid,
            alice()
        )));
        assert_eq!(
            HolderPositions::<Test>::get(alice()).to_vec(),
            vec![(Side::Long, netuid)]
        );
        assert_eq!(TotalPositions::<Test>::get(), 1);
        // A long is not a short: the shorts' books are untouched.
        assert_eq!(books(netuid), (0, 0, 0));
        assert!(position(alice(), netuid).is_none());
        assert_eq!(
            lending_events(),
            vec![Event::LongOpened {
                who: alice(),
                netuid,
                lifted_tao: LIFT,
                lifted_alpha: quote.lifted_alpha,
                collateral: LONG_COLLATERAL,
                interest: LONG_INTEREST,
            }]
        );
        assert_invariants();
    });
}

#[test]
fn check_1_longing_must_be_enabled() {
    new_test_ext().execute_with(|| {
        // Shorting is on; longing has its own switch, and it is off.
        let netuid = lending_subnet();
        give_stake(alice(), long_hotkey(), netuid, START_STAKE);
        assert!(IsShortingEnabled::<Test>::get());
        assert!(!IsLongingEnabled::<Test>::get());
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::LongingDisabled
        );
        // It is the first check: it wins over every other one.
        assert_noop!(
            open_long(alice(), NetUid::from(77), 0, 0, 0),
            Error::<Test>::LongingDisabled
        );
        // The shorting switch does not open longs, and the longing switch does not need it.
        assert_ok!(Lending::set_is_shorting_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert_ok!(Lending::set_is_longing_enabled(RuntimeOrigin::root(), true));
        open_standard_long(alice(), netuid);
        assert_noop!(
            Lending::open_short(RuntimeOrigin::signed(alice()), netuid, Q, COLLATERAL, 0),
            Error::<Test>::ShortingDisabled
        );
        assert_invariants();
    });
}

#[test]
fn an_unsigned_or_root_origin_cannot_open_a_long() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        for origin in [RuntimeOrigin::none(), RuntimeOrigin::root()] {
            assert_noop!(
                Lending::open_long(
                    origin,
                    netuid,
                    LIFT,
                    LONG_COLLATERAL,
                    LONG_INTEREST,
                    long_hotkey()
                ),
                DispatchError::BadOrigin
            );
        }
    });
}

#[test]
fn check_2_the_subnet_must_not_be_dissolving() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::DissolutionInProgress
        );
        // It wins over the amount check.
        assert_noop!(
            open_long(alice(), netuid, 0, 0, 0),
            Error::<Test>::DissolutionInProgress
        );
    });
}

#[test]
fn check_3_the_subnet_must_be_in_the_emission_set() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        for missing in [NetUid::from(77), NetUid::ROOT] {
            assert_noop!(
                open_long(alice(), missing, LIFT, LONG_COLLATERAL, LONG_INTEREST),
                Error::<Test>::SubnetNotInEmission
            );
        }
        FirstEmissionBlockNumber::<Test>::remove(netuid);
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::SubnetNotInEmission
        );
        FirstEmissionBlockNumber::<Test>::insert(netuid, 0);
        SubtokenEnabled::<Test>::insert(netuid, false);
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::SubnetNotInEmission
        );
        SubtokenEnabled::<Test>::insert(netuid, true);
        NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        // It wins over the amount check.
        assert_noop!(
            open_long(alice(), netuid, 0, 0, 0),
            Error::<Test>::SubnetNotInEmission
        );
        NetworkRegistrationAllowed::<Test>::insert(netuid, true);
        open_standard_long(alice(), netuid);
    });
}

#[test]
fn check_4_one_long_per_coldkey_per_subnet_and_a_short_does_not_block_it() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // A short on the subnet does not block a long of the same coldkey.
        open_standard(alice(), netuid);
        open_standard_long(alice(), netuid);
        assert_eq!(
            HolderPositions::<Test>::get(alice()).to_vec(),
            vec![(Side::Short, netuid), (Side::Long, netuid)]
        );
        // A second long does not open, whatever its amounts.
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::PositionExists
        );
        assert_noop!(
            open_long(alice(), netuid, 0, 0, 0),
            Error::<Test>::PositionExists
        );
        // Another coldkey opens its own, and the same coldkey opens one on another subnet.
        open_standard_long(bob(), netuid);
        let other = another_subnet(1);
        give_stake(alice(), long_hotkey(), other, START_STAKE);
        open_standard_long(alice(), other);
        assert_invariants();
    });
}

#[test]
fn check_4_the_per_holder_limit_is_shared_with_shorts() {
    new_test_ext().execute_with(|| {
        let first = long_subnet();
        let mut subnets = vec![first];
        for index in 1..MAX_POSITIONS_PER_HOLDER as u64 {
            subnets.push(another_subnet(index));
        }
        // Shorts on every subnet but the last, and one long: the list is full.
        for netuid in &subnets[..subnets.len() - 1] {
            open_standard(alice(), *netuid);
        }
        open_standard_long(alice(), first);
        assert_eq!(
            HolderPositions::<Test>::get(alice()).len(),
            MAX_POSITIONS_PER_HOLDER as usize
        );
        let last = *subnets.last().unwrap();
        give_stake(alice(), long_hotkey(), last, START_STAKE);
        assert_noop!(
            open_long(alice(), last, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::TooManyPositions
        );
        // It wins over the amount check, and it holds for a short as well.
        assert_noop!(
            open_long(alice(), last, 0, 0, 0),
            Error::<Test>::TooManyPositions
        );
        assert_noop!(
            Lending::open_short(RuntimeOrigin::signed(alice()), last, Q, COLLATERAL, 0),
            Error::<Test>::TooManyPositions
        );
        // Closing the long makes room for one position of either side.
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), first));
        assert_ok!(open_long(
            alice(),
            last,
            LIFT,
            LONG_COLLATERAL,
            LONG_INTEREST
        ));
        assert_invariants();
    });
}

#[test]
fn check_5_the_lift_must_be_positive_and_leave_a_pool() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        assert_noop!(
            open_long(alice(), netuid, 0, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::InvalidAmount
        );
        // A lift of the whole pool TAO, or more, leaves no pool.
        for lift in [POOL_TAO, POOL_TAO + 1, u64::MAX] {
            assert_noop!(
                open_long(alice(), netuid, lift, LONG_COLLATERAL, LONG_INTEREST),
                Error::<Test>::InvalidAmount
            );
        }
        // A pool with no TAO has no ratio to lift in.
        let empty = another_subnet(1);
        SubnetTAO::<Test>::insert(empty, TaoBalance::ZERO);
        assert_noop!(
            open_long(alice(), empty, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::InvalidAmount
        );
        // It is before the minimum size: a lift of one rao is refused for its size.
        assert_noop!(
            open_long(alice(), netuid, 1, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::BelowMinNotional
        );
    });
}

#[test]
fn check_6_the_minimum_size_is_the_lifted_tao() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let min = LendingParamsStore::<Test>::get().min_notional;
        assert_eq!(min, 10 * RAO);
        assert_noop!(
            open_long(alice(), netuid, min - 1, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::BelowMinNotional
        );
        assert_ok!(open_long(
            alice(),
            netuid,
            min,
            LONG_COLLATERAL,
            LONG_INTEREST
        ));
        // The parameter is the one of the shorts: raising it raises both.
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            LendingParams {
                min_notional: 50 * RAO,
                ..LendingParamsStore::<Test>::get()
            }
        ));
        assert_noop!(
            open_long(bob(), netuid, 50 * RAO - 1, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::BelowMinNotional
        );
        assert_ok!(open_long(
            bob(),
            netuid,
            50 * RAO,
            LONG_COLLATERAL,
            LONG_INTEREST
        ));
        assert_invariants();
    });
}

#[test]
fn check_7_the_lift_cap_reads_the_live_pool_after_the_lift() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let collateral = 50_000 * RAO;
        // The cap is 1% of the pool TAO that is left after the lift: `L <= T0 / 101`.
        let most = POOL_TAO / 101;
        assert!(within_share(u128::from(most), POOL_TAO - most, 100));
        assert!(!within_share(
            u128::from(most + 1),
            POOL_TAO - most - 1,
            100
        ));
        assert_eq!(Lending::market_view(netuid).unwrap().long_cap_room, most);
        assert_noop!(
            open_long(alice(), netuid, most + 1, collateral, LONG_INTEREST),
            Error::<Test>::LongInterestCapExceeded
        );
        // It is before the cover: with no collateral at all, the cap is still the error.
        assert_noop!(
            open_long(alice(), netuid, most + 1, 0, LONG_INTEREST),
            Error::<Test>::LongInterestCapExceeded
        );
        assert_ok!(open_long(alice(), netuid, most, collateral, LONG_INTEREST));
        assert_eq!(lift_total(netuid), most);
        // Invariant 4: right after the open the total is within the cap of the live pool.
        assert!(within_share(u128::from(most), pool_tao(netuid), 100));
        // One long filled the cap: the next one has no room, however small.
        assert_eq!(Lending::market_view(netuid).unwrap().long_cap_room, 0);
        assert_noop!(
            open_long(bob(), netuid, 10 * RAO, collateral, LONG_INTEREST),
            Error::<Test>::LongInterestCapExceeded
        );
        // The cap of the shorts is its own: a short still opens.
        open_standard(bob(), netuid);
        assert_invariants();
    });
}

#[test]
fn the_lift_cap_follows_its_parameter_and_never_closes_an_open_long() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.max_long_share_bps = 5_000);
        // At 50% the most is a third of the pool.
        let most = POOL_TAO / 3;
        let collateral = 400_000 * RAO;
        give_stake(alice(), long_hotkey(), netuid, 400_000 * RAO);
        // The cover is not the subject here.
        set_long_params(|params| params.cover_bps = 10_000);
        assert_noop!(
            open_long(alice(), netuid, most + 1, collateral, LONG_INTEREST),
            Error::<Test>::LongInterestCapExceeded
        );
        assert_ok!(open_long(alice(), netuid, most, collateral, LONG_INTEREST));
        // Lowering the cap below the live total refuses new opens and leaves the long open.
        set_long_params(|params| params.max_long_share_bps = 100);
        assert_noop!(
            open_long(bob(), netuid, 10 * RAO, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::LongInterestCapExceeded
        );
        assert!(long(alice(), netuid).is_some());
        step_lending(1);
        assert!(long(alice(), netuid).is_some());
        assert_invariants();
    });
}

#[test]
fn check_8_the_cover_is_the_sale_value_of_the_collateral_and_is_exact_at_its_boundary() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let cover = long_cover(LIFT, 40_000).unwrap();
        assert_eq!(cover, 4 * LIFT);
        let least = collateral_for(netuid, cover);
        assert!(sale(netuid, least) >= cover);
        assert!(sale(netuid, least - 1) < cover);
        assert_noop!(
            open_long(alice(), netuid, LIFT, least - 1, LONG_INTEREST),
            Error::<Test>::CoverageNotMet
        );
        // No collateral covers nothing.
        assert_noop!(
            open_long(alice(), netuid, LIFT, 0, LONG_INTEREST),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open_long(alice(), netuid, LIFT, least, LONG_INTEREST));
        assert_invariants();
    });
}

#[test]
fn the_cover_is_what_a_sale_would_pay_and_not_the_collateral_at_spot() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // Collateral that is worth four times the lift at the spot price.
        let at_spot = 4_001 * RAO;
        assert!(value_floor(at_spot, spot(netuid)) >= 4 * LIFT);
        // Its sale pays less: the price impact and the fee of the sale.
        assert!(sale(netuid, at_spot) < 4 * LIFT);
        assert_noop!(
            open_long(alice(), netuid, LIFT, at_spot, LONG_INTEREST),
            Error::<Test>::CoverageNotMet
        );
        // A pile of alpha on a thin pool: worth a hundred times the lift at spot, and no
        // sale of it could ever pay four times the lift, because the pool holds less.
        let thin = another_subnet(1);
        SubnetTAO::<Test>::insert(thin, TaoBalance::from(1_000 * RAO));
        SubnetAlphaIn::<Test>::insert(thin, AlphaBalance::from(10_000 * RAO));
        uncap_longs();
        give_stake(alice(), long_hotkey(), thin, 400_000 * RAO);
        let lift = 300 * RAO;
        let pile = 310_000 * RAO;
        assert!(value_floor(pile, spot(thin)) >= 100 * lift);
        assert!(sale(thin, pile) < 1_000 * RAO);
        assert_noop!(
            open_long(alice(), thin, lift, pile, LONG_INTEREST),
            Error::<Test>::CoverageNotMet
        );
    });
}

#[test]
fn the_cover_measures_the_sale_before_the_lift() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        // A large lift, so the pool before it and the pool after it differ visibly.
        let lift = 5_000 * RAO;
        let least = collateral_for(netuid, 4 * lift);
        let before = sale(netuid, least);
        assert_eq!(
            Lending::quote_open_long(netuid, lift, least)
                .unwrap()
                .sale_value,
            before
        );
        give_stake(alice(), long_hotkey(), netuid, least);
        assert_ok!(open_long(alice(), netuid, lift, least, LONG_INTEREST));
        // On the thinner pool the same collateral sells for less than the cover: the open
        // was held to the sale the holder could have made instead, on the pool it found.
        let after = sale(netuid, least);
        assert!(after < before);
        assert!(after < 4 * lift);
        assert_invariants();
    });
}

#[test]
fn the_cover_follows_its_parameter() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_params(|params| params.cover_bps = 10_000);
        let least = collateral_for(netuid, LIFT);
        assert_noop!(
            open_long(alice(), netuid, LIFT, least - 1, LONG_INTEREST),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open_long(alice(), netuid, LIFT, least, LONG_INTEREST));
        // The cover of the shorts is its own parameter.
        set_long_params(|params| params.cover_bps = 100_000);
        let least = collateral_for(netuid, 10 * LIFT);
        assert_noop!(
            open_long(bob(), netuid, LIFT, least - 1, LONG_INTEREST),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open_long(bob(), netuid, LIFT, least, LONG_INTEREST));
        open_standard(carol(), netuid);
        assert_invariants();
    });
}

#[test]
fn check_9_the_caller_must_have_the_stake_on_the_hotkey() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // More than the caller has staked on the hotkey.
        assert_noop!(
            open_long(alice(), netuid, LIFT, START_STAKE + 1, LONG_INTEREST),
            Error::<Test>::InsufficientStake
        );
        // Stake on another hotkey does not count.
        let other_hotkey = U256::from(4_242);
        assert_noop!(
            Lending::open_long(
                RuntimeOrigin::signed(alice()),
                netuid,
                LIFT,
                LONG_COLLATERAL,
                LONG_INTEREST,
                other_hotkey
            ),
            Error::<Test>::InsufficientStake
        );
        // Nor does somebody else's stake.
        let nobody = U256::from(9_001);
        fund(&nobody, 10 * RAO);
        assert_noop!(
            open_long(nobody, netuid, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::InsufficientStake
        );
        // It is before the balance check: with no TAO for the interest either, the stake
        // is still the error.
        assert_noop!(
            open_long(nobody, netuid, LIFT, LONG_COLLATERAL, 1_000 * RAO),
            Error::<Test>::InsufficientStake
        );
        // All of the stake is collateral that the caller has.
        assert_ok!(open_long(alice(), netuid, LIFT, START_STAKE, LONG_INTEREST));
        assert_eq!(stake(alice(), netuid), 0);
        assert_invariants();
    });
}

#[test]
fn check_10_the_caller_must_be_able_to_pay_the_interest_balance() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let held = balance(&alice());
        // The lifted TAO is paid after the checks: it does not pay for the interest balance.
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, held + 1),
            Error::<Test>::InsufficientBalance
        );
        // The caller's account must stay alive.
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, held),
            Error::<Test>::InsufficientBalance
        );
        assert_ok!(open_long(
            alice(),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            held - EXISTENTIAL_DEPOSIT
        ));
        assert_eq!(balance(&alice()), EXISTENTIAL_DEPOSIT + LIFT);
        assert_invariants();
    });
}

#[test]
fn an_interest_balance_may_be_zero_and_not_below_the_existential_deposit() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // An amount an account cannot hold is refused.
        for dust in [1, EXISTENTIAL_DEPOSIT - 1] {
            assert_noop!(
                open_long(alice(), netuid, LIFT, LONG_COLLATERAL, dust),
                Error::<Test>::InvalidAmount
            );
        }
        // No interest balance at all is an open the spec allows.
        let held = balance(&alice());
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL, 0));
        assert_eq!(long(alice(), netuid).unwrap().interest, 0);
        assert_eq!(balance(&long_custody(alice(), netuid)), 0);
        assert_eq!(balance(&alice()), held + LIFT);
        assert_ok!(open_long(
            bob(),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            EXISTENTIAL_DEPOSIT
        ));
        assert_invariants();
    });
}

#[test]
fn the_checks_fail_in_the_order_of_the_spec() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let nobody = U256::from(9_002);
        let over_cap = POOL_TAO / 101 + 1;
        // Size before minimum size.
        assert_noop!(
            open_long(nobody, netuid, 0, 0, u64::MAX),
            Error::<Test>::InvalidAmount
        );
        // Minimum size before cap, cover, stake and balance.
        assert_noop!(
            open_long(nobody, netuid, RAO, 0, u64::MAX),
            Error::<Test>::BelowMinNotional
        );
        // Cap before cover, stake and balance.
        assert_noop!(
            open_long(nobody, netuid, over_cap, 0, u64::MAX),
            Error::<Test>::LongInterestCapExceeded
        );
        // Cover before stake and balance.
        assert_noop!(
            open_long(nobody, netuid, LIFT, 0, u64::MAX),
            Error::<Test>::CoverageNotMet
        );
        // Stake before balance.
        assert_noop!(
            open_long(nobody, netuid, LIFT, LONG_COLLATERAL, u64::MAX),
            Error::<Test>::InsufficientStake
        );
        // Balance last.
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, u64::MAX),
            Error::<Test>::InsufficientBalance
        );
    });
}

#[test]
fn a_refused_open_leaves_nothing_behind() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let before = (
            balance(&alice()),
            stake(alice(), netuid),
            pool_tao(netuid),
            pool_alpha(netuid),
            alpha_out(netuid),
            tao_issuance(),
        );
        System::reset_events();
        for (lift, collateral, interest) in [
            (0, LONG_COLLATERAL, LONG_INTEREST),
            (LIFT, 0, LONG_INTEREST),
            (LIFT, START_STAKE + 1, LONG_INTEREST),
            (LIFT, LONG_COLLATERAL, u64::MAX),
            (LIFT, LONG_COLLATERAL, 1),
        ] {
            assert!(open_long(alice(), netuid, lift, collateral, interest).is_err());
        }
        assert_eq!(
            before,
            (
                balance(&alice()),
                stake(alice(), netuid),
                pool_tao(netuid),
                pool_alpha(netuid),
                alpha_out(netuid),
                tao_issuance(),
            )
        );
        assert!(lending_events().is_empty());
        assert!(long(alice(), netuid).is_none());
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_eq!(lift_total(netuid), 0);
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn stake_that_a_lock_holds_is_not_collateral() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // Alice locks most of her stake. Only what is free can leave it.
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(START_STAKE - LONG_COLLATERAL + RAO),
        ));
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL, LONG_INTEREST),
            Error::<Test>::InsufficientStake
        );
        assert_ok!(open_long(
            alice(),
            netuid,
            10 * RAO,
            LONG_COLLATERAL - RAO,
            LONG_INTEREST
        ));
        assert_invariants();
    });
}

#[test]
fn lifts_keep_the_price_on_weighted_pools() {
    for weight in [20u64, 50, 80] {
        new_test_ext().execute_with(|| {
            let netuid = long_subnet_weighted(weight);
            let spot_before = spot(netuid);
            let (tao, alpha) = (pool_tao(netuid), pool_alpha(netuid));
            // The cover depends on the pool's weights; a quarter of the stake is ample.
            let collateral = START_STAKE / 4;
            let lift = 37 * RAO + 123_456_789;
            let lifted = lifted_alpha(lift, tao, alpha).unwrap();
            assert_ok!(open_long(alice(), netuid, lift, collateral, LONG_INTEREST));
            assert_eq!(long(alice(), netuid).unwrap().lifted_alpha, lifted);
            assert_eq!(pool_tao(netuid), tao - lift);
            assert_eq!(pool_alpha(netuid), alpha - lifted);
            // The alpha is rounded down, so the price moves by a rounding only: far less
            // than a billionth.
            let (now, then) = (spot(netuid).to_num::<f64>(), spot_before.to_num::<f64>());
            assert!(((now - then) / then).abs() < 1e-9, "weight {weight}");
            assert_invariants();
        });
    }
}
