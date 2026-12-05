//! Swap-math overflow in the long cover and at a default.
//!
//! `get_base_needed_for_quote` used to return 0 when its power did not fit, and the
//! callers added 1 rao. The cover then priced its interest headroom as 1 rao, and a
//! default kept 1 rao of collateral instead of enough to repay the lift. An overflow
//! now refuses the open, and a default keeps all of the collateral, the same as a sale
//! the pool cannot price.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{assert_noop, assert_ok};
use pallet_subtensor::SubnetAlphaIn;
use pallet_subtensor_swap::SwapBalancer;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    Error, Event, LendingParamsStore, LongParamsStore,
    longs::DefaultCause,
    math::interest_at_cap,
    params::{LendingParams, LongParams},
};

fn set_long(change: impl FnOnce(&mut LongParams)) {
    let mut params = LongParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), params));
}

fn set_lending(change: impl FnOnce(&mut LendingParams)) {
    let mut params = LendingParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), params));
}

/// The interest headroom's power, on the pool a cover reads. `None` is the overflow.
fn headroom_power(netuid: NetUid, lifted_tao: u64, collateral: u64) -> Option<Option<u64>> {
    let pool_tao = pool_tao(netuid);
    let pool_alpha = pool_alpha(netuid);
    let lifted_alpha = crate::math::lifted_alpha(lifted_tao, pool_tao, pool_alpha)?;
    let long = LongParamsStore::<Test>::get();
    let lending = LendingParamsStore::<Test>::get();
    let balancer = SwapBalancer::<Test>::get(netuid);
    let tao_left = pool_tao.checked_sub(lifted_tao)?;
    let alpha_left = pool_alpha.checked_sub(lifted_alpha)?;
    let supply = Lending::dumpable_alpha(netuid);
    let locked = collateral.saturating_add(lifted_alpha);
    let dumped_alpha = u64::try_from(supply.saturating_sub(u128::from(locked))).ok()?;
    let dumped_alpha = dumped_alpha.max(alpha_left);
    let squeeze = balancer.exp_base_quote(alpha_left, dumped_alpha.saturating_sub(alpha_left));
    let dumped_tao = crate::math::value_floor(tao_left, squeeze);
    let interest = interest_at_cap(
        lifted_tao,
        lending.rate_cap_bps,
        long.max_long_duration_blocks,
    )?;
    if interest >= dumped_tao {
        return None;
    }
    Some(balancer.try_get_base_needed_for_quote(dumped_tao, dumped_alpha, interest))
}

#[test]
fn an_interest_headroom_overflow_refuses_the_open() {
    new_test_ext().execute_with(|| {
        let mut found = false;
        for weight in [1, 50, 99] {
            let netuid = long_subnet_weighted(weight);
            set_long(|params| {
                params.max_long_share_bps = 2_800;
                params.dump_cover_bps = 10_000;
            });
            for cap in [150_000, 1_280_000, 10_000_000] {
                set_lending(|params| params.rate_cap_bps = cap);
                for lift in [100 * RAO, 1_000 * RAO, 5_000 * RAO] {
                    let Some(power) = headroom_power(netuid, lift, LONG_COLLATERAL) else {
                        continue;
                    };
                    if power.is_some() {
                        continue;
                    }
                    found = true;
                    let quote = Lending::quote_open_long(netuid, lift, LONG_COLLATERAL).unwrap();
                    assert_eq!(
                        quote.required_alpha,
                        u64::MAX,
                        "weight {weight} cap {cap} lift {lift}: overflow priced as a headroom"
                    );
                    assert_noop!(
                        open_long(alice(), netuid, lift, LONG_COLLATERAL),
                        Error::<Test>::CoverageNotMet
                    );
                    assert!(long(alice(), netuid).is_none());
                }
            }
        }
        assert!(
            found,
            "the search never reached an interest-headroom overflow"
        );
    });
}

#[test]
fn a_default_whose_sale_power_overflows_keeps_all_the_collateral() {
    new_test_ext().execute_with(|| {
        // A heavy TAO weight makes a lift of a few percent overflow the sale
        // formula. At that weight the alpha is cheap, so the open's own pool
        // cannot pay the lift from the collateral. Raising the spot afterwards
        // (less alpha left in the pool) makes the collateral's sale pay the lift,
        // which is the state where the old code kept 1 rao.
        let netuid = long_subnet_weighted(99);
        set_long(|params| {
            params.max_long_share_bps = 2_800;
            params.dump_cover_bps = 0;
        });
        let lift = pool_tao(netuid) / 25;
        let collateral = 1_000 * RAO;
        assert_ok!(open_long(alice(), netuid, lift, collateral));
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(10 * RAO));
        let pos = long(alice(), netuid).unwrap();
        let worth = sale(netuid, pos.collateral);
        assert!(
            worth >= pos.lifted_tao,
            "the collateral's sale pays the lift, worth {worth}"
        );
        assert!(
            SwapBalancer::<Test>::get(netuid)
                .try_get_base_needed_for_quote(pool_tao(netuid), pool_alpha(netuid), pos.lifted_tao)
                .is_none(),
            "the sale power overflows"
        );
        assert_eq!(
            Lending::alpha_to_raise(netuid, pos.collateral, worth, pos.lifted_tao),
            pos.collateral
        );
        System::reset_events();
        assert_ok!(Lending::default_long(
            netuid,
            &alice(),
            &pos,
            &crate::longs::LongInterest::default(),
            DefaultCause::Expiry,
        ));
        let Event::LongExpired {
            alpha_kept,
            alpha_refunded,
            ..
        } = last_event()
        else {
            panic!("the long defaulted");
        };
        assert_eq!(alpha_kept, collateral);
        assert_eq!(alpha_refunded, 0);
        assert_invariants();
    });
}
