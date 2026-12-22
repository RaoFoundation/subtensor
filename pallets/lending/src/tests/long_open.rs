//! `open_long`: the nine checks in their order, what a successful open writes, and the
//! invariants every open ends with (`SPEC-longs.md` sections 3 to 5; invariants 1 to 5).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use pallet_subtensor::{
    FirstEmissionBlockNumber, NetworkRegistrationAllowed, SubnetAlphaOutEmission, SubnetTAO,
    SubtokenEnabled, TotalStake,
};
use sp_core::U256;
use sp_runtime::DispatchError;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance, Token};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Error, Event, HolderPositions, IsLongingEnabled, IsShortingEnabled,
    LendingParamsStore, LongParamsStore, MaxPositionsPerHolderStore, TotalPositions,
    math::{RateSums, lifted_alpha, within_share},
    params::{LendingParams, LongParams},
    types::{DebtIndex, LongAccrual, LongPosition},
};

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
        assert!(LONG_COLLATERAL + quote.lifted_alpha >= quote.required_alpha);

        System::reset_events();
        open_standard_long(alice(), netuid);

        // The position.
        assert_eq!(
            long(alice(), netuid),
            Some(LongPosition {
                lifted_tao: LIFT,
                lifted_alpha: quote.lifted_alpha,
                collateral: LONG_COLLATERAL,
                hotkey: long_hotkey(),
                opened_at: 7,
                accrual: LongAccrual {
                    seen: RateSums::default(),
                    remainder: 0,
                },
                charge_by: 3_599,
            })
        );
        // The pool is thinner by the lift, in its own ratio: the price did not move.
        assert_eq!(pool_tao(netuid), pool_tao_before - LIFT);
        assert_eq!(pool_alpha(netuid), pool_alpha_before - quote.lifted_alpha);
        assert_eq!(spot(netuid), spot_before);
        // The holder got the lifted TAO, and paid no TAO: a long locks none.
        assert_eq!(balance(&alice()), balance_before + LIFT);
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
        assert!(Lending::charge_is_scheduled(
            Side::Long,
            netuid,
            &alice(),
            3_599
        ));
        assert!(Lending::end_is_scheduled(
            Side::Long,
            netuid,
            &alice(),
            7u64
        ));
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
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::LongingDisabled
        );
        // It is the first check: it wins over every other one.
        assert_noop!(
            open_long(alice(), NetUid::from(77), 0, 0),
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
                Lending::open_long(origin, netuid, LIFT, LONG_COLLATERAL, long_hotkey())
                    .map_err(|e| e.error),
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
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::DissolutionInProgress
        );
        // It wins over the amount check.
        assert_noop!(
            open_long(alice(), netuid, 0, 0),
            Error::<Test>::DissolutionInProgress
        );
    });
}

#[test]
fn check_3_only_root_is_excluded_and_emission_flags_do_not_gate_a_long_open() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        assert_noop!(
            open_long(alice(), NetUid::ROOT, LIFT, LONG_COLLATERAL),
            Error::<Test>::SubnetNotInEmission
        );
        assert_noop!(
            Lending::quote_open_long(NetUid::ROOT, LIFT, LONG_COLLATERAL),
            Error::<Test>::SubnetNotInEmission
        );
        assert_noop!(
            open_long(alice(), NetUid::from(77), LIFT, LONG_COLLATERAL),
            Error::<Test>::StableSubnetNotAllowed
        );
        FirstEmissionBlockNumber::<Test>::remove(netuid);
        SubtokenEnabled::<Test>::insert(netuid, false);
        NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        open_standard_long(alice(), netuid);
        assert!(long(alice(), netuid).is_some());
        assert_invariants();
    });
}

#[test]
fn check_3_a_stable_subnet_refuses_a_long_open_and_quote() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        pallet_subtensor::SubnetMechanism::<Test>::insert(netuid, 0);
        assert_noop!(
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::StableSubnetNotAllowed
        );
        assert_noop!(
            Lending::quote_open_long(netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::StableSubnetNotAllowed
        );
        assert_invariants();
    });
}

#[test]
fn flipping_emission_flags_after_open_does_not_stop_a_long_charge_or_close() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        SubtokenEnabled::<Test>::insert(netuid, false);
        NetworkRegistrationAllowed::<Test>::insert(netuid, false);
        run_lending_to(1_801);
        assert_eq!(long_charges().len(), 1);
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert!(long(alice(), netuid).is_none());
        assert_invariants();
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
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::PositionExists
        );
        assert_noop!(
            open_long(alice(), netuid, 0, 0),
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
        assert_eq!(MaxPositionsPerHolderStore::<Test>::get(), 256);
        assert_eq!(MAX_POSITIONS_PER_HOLDER, 256);
        assert_ok!(Lending::set_max_positions_per_holder(
            RuntimeOrigin::root(),
            32
        ));
        pallet_subtensor::SubnetLimit::<Test>::put(64);
        pallet_subtensor::NetworkMinLockCost::<Test>::put(TaoBalance::new(0));
        pallet_subtensor::NetworkLastLockCost::<Test>::put(TaoBalance::new(0));
        fund(&alice(), 64 * LONG_COLLATERAL + 1_000 * RAO);
        let first = long_subnet();
        give_stake(alice(), long_hotkey(), first, LONG_COLLATERAL);
        let mut subnets = vec![first];
        for index in 1..64 {
            subnets.push(another_subnet(index));
        }
        for index in 0..32 {
            let netuid = subnets[index as usize];
            give_stake(alice(), long_hotkey(), netuid, LONG_COLLATERAL);
            open_standard_long(alice(), netuid);
        }
        assert_noop!(
            open_long(alice(), subnets[32], LIFT, LONG_COLLATERAL),
            Error::<Test>::TooManyPositions
        );
        assert_noop!(
            Lending::set_max_positions_per_holder(RuntimeOrigin::root(), 0),
            Error::<Test>::InvalidParams
        );
        assert_noop!(
            Lending::set_max_positions_per_holder(
                RuntimeOrigin::root(),
                MAX_POSITIONS_PER_HOLDER + 1
            ),
            Error::<Test>::InvalidParams
        );
        assert_ok!(Lending::set_max_positions_per_holder(
            RuntimeOrigin::root(),
            33
        ));
        give_stake(alice(), long_hotkey(), subnets[32], LONG_COLLATERAL);
        assert_ok!(open_long(alice(), subnets[32], LIFT, LONG_COLLATERAL));
        assert_noop!(
            Lending::open_short(
                RuntimeOrigin::signed(alice()),
                subnets[33],
                Q,
                COLLATERAL,
                0
            ),
            Error::<Test>::TooManyPositions
        );
        assert_invariants();
    });
}

#[test]
fn check_4_the_per_holder_limit_at_the_compile_time_cap() {
    new_test_ext().execute_with(|| {
        fund(
            &alice(),
            MAX_POSITIONS_PER_HOLDER as u64 * COLLATERAL + 1_000 * RAO,
        );
        pallet_subtensor::SubnetLimit::<Test>::put((MAX_POSITIONS_PER_HOLDER + 1) as u16);
        pallet_subtensor::NetworkMinLockCost::<Test>::put(TaoBalance::new(0));
        pallet_subtensor::NetworkLastLockCost::<Test>::put(TaoBalance::new(0));
        let first = long_subnet();
        let mut subnets = vec![first];
        for index in 1..MAX_POSITIONS_PER_HOLDER as u64 {
            subnets.push(another_subnet(index));
        }
        assert_ok!(Lending::set_max_positions_per_holder(
            RuntimeOrigin::root(),
            MAX_POSITIONS_PER_HOLDER
        ));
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
            open_long(alice(), last, LIFT, LONG_COLLATERAL),
            Error::<Test>::TooManyPositions
        );
        // It wins over the amount check, and it holds for a short as well.
        assert_noop!(
            open_long(alice(), last, 0, 0),
            Error::<Test>::TooManyPositions
        );
        assert_noop!(
            Lending::open_short(RuntimeOrigin::signed(alice()), last, Q, COLLATERAL, 0),
            Error::<Test>::TooManyPositions
        );
        // Closing the long makes room for one position of either side.
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), first));
        assert_ok!(open_long(alice(), last, LIFT, LONG_COLLATERAL));
        assert_invariants();
    });
}

#[test]
fn check_5_the_lift_must_be_positive_and_leave_a_pool() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        assert_noop!(
            open_long(alice(), netuid, 0, LONG_COLLATERAL),
            Error::<Test>::InvalidAmount
        );
        // A lift of the whole pool TAO, or more, leaves no pool.
        for lift in [POOL_TAO, POOL_TAO + 1, u64::MAX] {
            assert_noop!(
                open_long(alice(), netuid, lift, LONG_COLLATERAL),
                Error::<Test>::InvalidAmount
            );
        }
        // A pool with no TAO has no ratio to lift in.
        let empty = another_subnet(1);
        SubnetTAO::<Test>::insert(empty, TaoBalance::ZERO);
        assert_noop!(
            open_long(alice(), empty, LIFT, LONG_COLLATERAL),
            Error::<Test>::InvalidAmount
        );
        // It is before the minimum size: a lift of one rao is refused for its size.
        assert_noop!(
            open_long(alice(), netuid, 1, LONG_COLLATERAL),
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
            open_long(alice(), netuid, min - 1, LONG_COLLATERAL),
            Error::<Test>::BelowMinNotional
        );
        assert_ok!(open_long(alice(), netuid, min, LONG_COLLATERAL));
        // The parameter is the one of the shorts: raising it raises both.
        assert_ok!(Lending::set_lending_params(
            RuntimeOrigin::root(),
            LendingParams {
                min_notional: 50 * RAO,
                ..LendingParamsStore::<Test>::get()
            }
        ));
        assert_noop!(
            open_long(bob(), netuid, 50 * RAO - 1, LONG_COLLATERAL),
            Error::<Test>::BelowMinNotional
        );
        assert_ok!(open_long(bob(), netuid, 50 * RAO, LONG_COLLATERAL));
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
            open_long(alice(), netuid, most + 1, collateral),
            Error::<Test>::LongInterestCapExceeded
        );
        // It is before the cover: with no collateral at all, the cap is still the error.
        assert_noop!(
            open_long(alice(), netuid, most + 1, 0),
            Error::<Test>::LongInterestCapExceeded
        );
        assert_ok!(open_long(alice(), netuid, most, collateral));
        assert_eq!(lift_total(netuid), most);
        // Invariant 4: right after the open the total is within the cap of the live pool.
        assert!(within_share(u128::from(most), pool_tao(netuid), 100));
        // One long filled the cap: the next one has no room, however small.
        assert_eq!(Lending::market_view(netuid).unwrap().long_cap_room, 0);
        assert_noop!(
            open_long(bob(), netuid, 10 * RAO, collateral),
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
        // At 50% the most is a third of the pool. The cover is not the subject here.
        set_long_params(|params| {
            params.max_long_share_bps = 5_000;
            params.dump_cover_bps = 0;
        });
        let most = POOL_TAO / 3;
        let collateral = 400_000 * RAO;
        give_stake(alice(), long_hotkey(), netuid, 400_000 * RAO);
        assert_noop!(
            open_long(alice(), netuid, most + 1, collateral),
            Error::<Test>::LongInterestCapExceeded
        );
        assert_ok!(open_long(alice(), netuid, most, collateral));
        // Lowering the cap below the live total refuses new opens and leaves the long open.
        set_long_params(|params| params.max_long_share_bps = 100);
        assert_noop!(
            open_long(bob(), netuid, 10 * RAO, LONG_COLLATERAL),
            Error::<Test>::LongInterestCapExceeded
        );
        assert!(long(alice(), netuid).is_some());
        step_lending(1);
        assert!(long(alice(), netuid).is_some());
        assert_invariants();
    });
}

/// Whether the chain's amount is the model's, to one part in a hundred million.
fn close_to_model(amount: u64, model: f64) -> bool {
    (amount as f64 - model).abs() <= model * 1e-8
}

#[test]
fn check_8_the_cover_counts_alpha_and_is_exact_at_its_boundary() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let least = least_collateral_for(netuid, LIFT);
        let required = required_alpha(netuid, LIFT, least);
        // The amount of the spec. 1,900,000 alpha exist now: that is `X`. The lift takes
        // 0.2% of the pool, so the pool is whole again with
        // `1,900,000 * (2 * 0.002 - 0.002^2)`, about 7,592 alpha. The headroom is the alpha
        // that pays 3.84 TAO of interest on the pool after the dump, with no swap fee:
        // about 551 alpha.
        assert_eq!(Lending::dumpable_alpha(netuid), 1_900_000 * u128::from(RAO));
        assert!(close_to_model(
            required,
            model_required_alpha(netuid, LIFT, least, 0.5)
        ));
        assert!(
            required > 8_135 * RAO && required < 8_155 * RAO,
            "{required}"
        );
        // The collateral and the lifted alpha count together.
        let lifted = 1_000 * RAO;
        assert!(least + lifted >= required);
        assert!(least - 1 + lifted < required_alpha(netuid, LIFT, least - 1));
        assert_noop!(
            open_long(alice(), netuid, LIFT, least - 1),
            Error::<Test>::CoverageNotMet
        );
        // No collateral covers nothing: the lifted alpha alone is not enough.
        assert_noop!(
            open_long(alice(), netuid, LIFT, 0),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open_long(alice(), netuid, LIFT, least));
        assert_invariants();
    });
}

// The cover is the alpha count of the spec at every size, on a constant-product pool and
// on weighted pools: the pool's own alpha weight is in the exponent.
#[test]
fn the_cover_is_the_alpha_count_of_the_spec_on_every_pool() {
    for (weight, alpha_weight) in [(50, 0.5), (60, 0.4), (40, 0.6)] {
        new_test_ext().execute_with(|| {
            let netuid = long_subnet_weighted(weight);
            uncap_longs();
            let mut last = 0;
            for lift in [10 * RAO, LIFT, 1_000 * RAO, 5_000 * RAO] {
                for collateral in [0, LONG_COLLATERAL, 300_000 * RAO] {
                    let required = required_alpha(netuid, lift, collateral);
                    let model = model_required_alpha(netuid, lift, collateral, alpha_weight);
                    assert!(
                        close_to_model(required, model),
                        "weight {weight}, lift {lift}, collateral {collateral}: {required} \
                         against {model}"
                    );
                }
                // A larger lift needs more alpha.
                let required = required_alpha(netuid, lift, LONG_COLLATERAL);
                assert!(required > last);
                last = required;
            }
        });
    }
    // The less the pool weighs its alpha, the more alpha makes it whole.
    let required = |weight: u64| {
        let mut out = 0;
        new_test_ext().execute_with(|| {
            let netuid = long_subnet_weighted(weight);
            out = required_alpha(netuid, LIFT, LONG_COLLATERAL);
        });
        out
    };
    assert!(required(60) > required(50) && required(50) > required(40));
}

// Decision of 2026-12-03: `X` is the subnet's alpha supply at the open, and nothing else.
// It counts no future emission and no room for the shorts to mint.
#[test]
fn the_cover_counts_the_alpha_supply_at_the_open_and_nothing_that_comes_later() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let required = || required_alpha(netuid, LIFT, LONG_COLLATERAL);
        let model = || model_required_alpha(netuid, LIFT, LONG_COLLATERAL, 0.5);
        let base = required();
        assert_eq!(
            Lending::dumpable_alpha(netuid),
            u128::from(alpha_issuance(netuid))
        );
        // Alpha staked on any hotkey is part of the supply now: it counts.
        give_stake(dave(), U256::from(4_242), netuid, 1_000_000 * RAO);
        let more_stake = required();
        assert!(more_stake > base * 3 / 2);
        assert!(close_to_model(more_stake, model()));
        assert_eq!(
            Lending::dumpable_alpha(netuid),
            u128::from(alpha_issuance(netuid))
        );
        // The alpha the chain emits while the long is open does not count: an emission of
        // one alpha a block changes nothing.
        SubnetAlphaOutEmission::<Test>::insert(netuid, AlphaBalance::from(RAO));
        assert_eq!(required(), more_stake);
        // Nor does the longest life of a long, which the emission was counted over.
        set_long_params(|params| params.max_long_duration_blocks = 50_400);
        // The alpha the shorts can mint under their cap does not count: a cap of 20%
        // changes nothing.
        assert_ok!(Lending::set_short_params(
            RuntimeOrigin::root(),
            crate::params::ShortParams {
                max_short_share_bps: 2_000,
                ..crate::ShortParamsStore::<Test>::get()
            }
        ));
        assert_eq!(required(), more_stake);
        assert_eq!(
            Lending::dumpable_alpha(netuid),
            u128::from(alpha_issuance(netuid))
        );
        // Alpha a short has minted is in the supply: it counts from then on.
        uncap(netuid);
        open_standard(carol(), netuid);
        assert_eq!(
            Lending::dumpable_alpha(netuid),
            u128::from(alpha_issuance(netuid))
        );
        let with_a_short = required();
        assert!(with_a_short > more_stake);
        // The protocol's alpha is bought out of the pool, so it is already in the alpha
        // outside the pool: its own counter is not added again.
        pallet_subtensor::SubnetProtocolAlpha::<Test>::insert(
            netuid,
            AlphaBalance::from(123_456 * RAO),
        );
        assert_eq!(required(), with_a_short);
        // A long that is open does not change the supply: its lift moved alpha from the
        // pool to the alpha outside it.
        let issued = alpha_issuance(netuid);
        give_stake(alice(), long_hotkey(), netuid, 400_000 * RAO);
        assert_ok!(open_long(alice(), netuid, LIFT, 400_000 * RAO));
        assert_eq!(alpha_issuance(netuid), issued + 400_000 * RAO);
    });
}

#[test]
fn the_cover_follows_its_parameter_and_zero_turns_it_off() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let at_one = required_alpha(netuid, LIFT, LONG_COLLATERAL);
        set_long_params(|params| params.dump_cover_bps = 20_000);
        let at_two = required_alpha(netuid, LIFT, LONG_COLLATERAL);
        assert!(close_to_model(
            at_two,
            model_required_alpha(netuid, LIFT, LONG_COLLATERAL, 0.5)
        ));
        // The parameter scales the dump cover and leaves the headroom as it is: the second
        // 10,000 bps add the dump cover once more, about 7,592 alpha.
        let dump = at_two - at_one;
        assert!(dump > 7_585 * RAO && dump < 7_600 * RAO, "{dump}");
        let least = least_collateral_for(netuid, LIFT);
        assert!(least > LONG_COLLATERAL);
        assert_noop!(
            open_long(alice(), netuid, LIFT, least - 1),
            Error::<Test>::CoverageNotMet
        );
        assert_ok!(open_long(alice(), netuid, LIFT, least));

        // Zero turns the whole check off, the headroom with it: any collateral opens.
        set_long_params(|params| params.dump_cover_bps = 0);
        assert_eq!(required_alpha(netuid, LIFT, RAO), 0);
        assert_eq!(least_collateral_for(netuid, LIFT), 0);
        assert_ok!(open_long(bob(), netuid, LIFT, RAO));
        // The cover of the shorts is its own parameter: a short opens as before.
        open_standard(carol(), netuid);
        assert_invariants();
    });
}

#[test]
fn the_interest_headroom_follows_the_rate_cap_and_the_longest_life() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let required = || required_alpha(netuid, LIFT, LONG_COLLATERAL);
        let model = || model_required_alpha(netuid, LIFT, LONG_COLLATERAL, 0.5);
        let base = required();
        // Twice the rate cap: twice the interest the long can owe, and about twice the
        // headroom, 550 alpha more.
        set_long_params(|params| params.rate_cap_bps = 40_000);
        let capped_higher = required();
        assert!(close_to_model(capped_higher, model()));
        let more = capped_higher - base;
        assert!(more > 545 * RAO && more < 556 * RAO, "{more}");
        // Twice the longest life: twice the interest again.
        set_long_params(|params| params.max_long_duration_blocks = 100_800);
        let longer = required();
        assert!(close_to_model(longer, model()));
        assert!(longer - capped_higher > 1_090 * RAO);
        // The headroom is sized on the pool that holds all the alpha but this long's: a
        // long with more collateral leaves less alpha to dump, and needs less headroom.
        assert!(
            required_alpha(netuid, LIFT, 500_000 * RAO)
                < required_alpha(netuid, LIFT, LONG_COLLATERAL)
        );
    });
}

#[test]
fn a_lift_whose_interest_the_dumped_pool_could_not_pay_has_no_cover() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        // A hundred million alpha outside a pool of 500,000: after a dump of it the pool
        // holds about 155 TAO, and a lift of 10,000 TAO can owe 384 TAO of interest.
        give_stake(dave(), U256::from(4_242), netuid, 100_000_000 * RAO);
        let lift = 10_000 * RAO;
        let quote = Lending::quote_open_long(netuid, lift, START_STAKE).unwrap();
        assert_eq!(quote.required_alpha, u64::MAX);
        assert_noop!(
            open_long(alice(), netuid, lift, START_STAKE),
            Error::<Test>::CoverageNotMet
        );
        // A small lift on the same pool has a cover, and it is large.
        let small = required_alpha(netuid, 10 * RAO, START_STAKE);
        assert!(small > 40_000 * RAO && small < u64::MAX);
        assert!(close_to_model(
            small,
            model_required_alpha(netuid, 10 * RAO, START_STAKE, 0.5)
        ));
    });
}

#[test]
fn check_9_the_caller_must_have_the_stake_on_the_hotkey() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // More than the caller has staked on the hotkey.
        assert_noop!(
            open_long(alice(), netuid, LIFT, START_STAKE + 1),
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
                other_hotkey
            )
            .map_err(|e| e.error),
            Error::<Test>::InsufficientStake
        );
        // Nor does somebody else's stake. A long takes no TAO from the caller, so a caller
        // with no TAO at all is refused for its stake, and for nothing else.
        let nobody = U256::from(9_001);
        assert_eq!(balance(&nobody), 0);
        assert_noop!(
            open_long(nobody, netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::InsufficientStake
        );
        // All of the stake is collateral that the caller has.
        assert_ok!(open_long(alice(), netuid, LIFT, START_STAKE));
        assert_eq!(stake(alice(), netuid), 0);
        assert_invariants();
    });
}

#[test]
fn a_long_needs_no_tao_of_the_caller() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // An account with stake and no TAO opens a long, and has the lifted TAO after it.
        let who = U256::from(9_003);
        give_stake(who, long_hotkey(), netuid, LONG_COLLATERAL);
        assert_eq!(balance(&who), 0);
        assert_ok!(open_long(who, netuid, LIFT, LONG_COLLATERAL));
        assert_eq!(balance(&who), LIFT);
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
            open_long(nobody, netuid, 0, 0),
            Error::<Test>::InvalidAmount
        );
        // Minimum size before cap, cover and stake.
        assert_noop!(
            open_long(nobody, netuid, RAO, 0),
            Error::<Test>::BelowMinNotional
        );
        // Cap before cover and stake.
        assert_noop!(
            open_long(nobody, netuid, over_cap, 0),
            Error::<Test>::LongInterestCapExceeded
        );
        // Cover before stake.
        assert_noop!(
            open_long(nobody, netuid, LIFT, 0),
            Error::<Test>::CoverageNotMet
        );
        // Stake last.
        assert_noop!(
            open_long(nobody, netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::InsufficientStake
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
        for (lift, collateral) in [
            (0, LONG_COLLATERAL),
            (LIFT, 0),
            (LIFT, START_STAKE + 1),
            (POOL_TAO, LONG_COLLATERAL),
        ] {
            assert!(open_long(alice(), netuid, lift, collateral).is_err());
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
            open_long(alice(), netuid, LIFT, LONG_COLLATERAL),
            Error::<Test>::InsufficientStake
        );
        assert_ok!(open_long(alice(), netuid, 10 * RAO, LONG_COLLATERAL - RAO));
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
            assert_ok!(open_long(alice(), netuid, lift, collateral));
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

#[test]
fn reconcile_alpha_accounting_preserves_open_long_alpha_at_non_unit_price() {
    use frame_support::traits::OnRuntimeUpgrade;
    use pallet_subtensor::migrations::migrate_reconcile_alpha_accounting::Migration;

    new_test_ext().execute_with(|| {
        let netuid = long_subnet_weighted(20);
        let collateral = START_STAKE / 4;
        let lift = 37 * RAO + 123_456_789;
        let lifted = lifted_alpha(lift, pool_tao(netuid), pool_alpha(netuid)).unwrap();
        assert_ne!(lifted, lift, "price must differ from 1:1");

        // Align SubnetAlphaOut to live stake before opening the long.
        pallet_subtensor::SubnetAlphaOut::<Test>::insert(
            netuid,
            pallet_subtensor::TotalAlphaStaked::<Test>::get(netuid),
        );
        assert_ok!(open_long(alice(), netuid, lift, collateral));
        let before = alpha_out(netuid);
        let (held, _) =
            <Lending as pallet_subtensor::LendingInterface<U256>>::alpha_held_per_subnet();
        assert_eq!(
            held.get(&netuid).copied(),
            Some(u128::from(collateral) + u128::from(lifted))
        );

        let _ = Migration::<Test>::on_runtime_upgrade();
        assert_eq!(alpha_out(netuid), before);
        assert_invariants();
    });
}
