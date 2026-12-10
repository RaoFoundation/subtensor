//! A flat rate: with `apr_bps = rate_cap_bps` every position pays that one rate, whatever
//! the staker yield and whatever its utilisation.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::{
    Event, LendingParamsStore, LongParamsStore, ShortParamsStore,
    math::RATE_DEN,
    params::{LendingParams, LongParams, ShortParams},
};

fn set_short(change: impl FnOnce(&mut ShortParams)) {
    let mut params = ShortParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_short_params(RuntimeOrigin::root(), params));
}

fn set_lending(change: impl FnOnce(&mut LendingParams)) {
    let mut params = LendingParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_lending_params(RuntimeOrigin::root(), params));
}

fn set_long(change: impl FnOnce(&mut LongParams)) {
    let mut params = LongParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), params));
}

// A flat rate: `apr_bps = rate_cap_bps = 1,800` on both independent sides is 18% a
// year for every position. Each base rate is `min(max(apr, y), cap)`, so its cap
// holds it at the APR whatever the subnet yield, and the rate is `min(cap, base * u)`,
// so the cap holds it there whatever the utilisation.
#[test]
fn an_apr_equal_to_the_rate_cap_is_a_flat_rate() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_lending(|p| {
            p.apr_bps = 1_800;
            p.rate_cap_bps = 1_800;
        });
        set_long(|p| {
            p.apr_bps = 1_800;
            p.rate_cap_bps = 1_800;
        });
        assert_ok!(Lending::do_try_state());
        open_standard(alice(), netuid);
        open_standard_long(alice(), netuid);
        let short_rate = || Lending::position_view(&alice(), netuid).unwrap().rate_bps;
        let long_rate = || {
            Lending::long_position_view(&alice(), netuid)
                .unwrap()
                .rate_bps
        };
        let market = || Lending::market_view(netuid).unwrap();
        // Whatever the staker yield: no root TAO, a yield of 25.66% and a yield of 192%.
        for root_proportion in [0.0, 0.1283, 0.96] {
            set_root_proportion(netuid, root_proportion);
            assert_eq!(market().base_rate_bps, 1_800, "{root_proportion}");
            assert_eq!(market().long_base_rate_bps, 1_800, "{root_proportion}");
            assert_eq!((short_rate(), long_rate()), (1_800, 1_800));
        }
        // Whatever the utilisation: the short covered, stretched and far under water;
        // the long with collateral that sells for far more and for far less than its
        // lift.
        for price in [0.02, 0.1, 1.0, 40.0, 0.001] {
            set_spot(netuid, price);
            assert_eq!((short_rate(), long_rate()), (1_800, 1_800), "{price}");
        }
        set_spot(netuid, 0.1);
        set_root_proportion(netuid, 0.1283);

        // The charges: 18% a year, on the debt of the short at the spot price and on the
        // lifted TAO of the long, for the blocks since the open.
        let short_at = short_charge_block(alice(), netuid);
        let long_at = charge_block(Side::Long, alice(), netuid);
        System::reset_events();
        run_lending_to(short_at.max(long_at));
        let debt = position(alice(), netuid).unwrap().notional(spot(netuid));
        let short_interest = lending_events()
            .into_iter()
            .find_map(|event| match event {
                Event::InterestCharged { tao, rate_bps, .. } => Some((tao, rate_bps)),
                _ => None,
            })
            .unwrap();
        assert_eq!(short_interest.1, 1_800);
        let by_hand = (u128::from(debt) * 1_800 * u128::from(short_at - 1) / RATE_DEN) as u64;
        // The interest sale of the long moved the price a hair in its block.
        assert!(
            short_interest.0.abs_diff(by_hand) <= by_hand / 10_000,
            "{} against {by_hand}",
            short_interest.0
        );
        let (_, burned, _, rate) = long_charges()[0];
        assert_eq!(rate, 1_800);
        let due = interest_at(LIFT, 1_800, long_at - 1);
        assert!(burned >= due && burned <= due + 2, "{burned} against {due}");
        // A year of it is 18% of the lifted TAO.
        assert_eq!(interest_at(LIFT, 1_800, 2_628_000), LIFT / 100 * 18);

        // An overdue short pays the rate cap: the same 18%.
        set_short(|p| p.max_short_duration_blocks = 7_200);
        set_spot(netuid, 0.6);
        run_lending_to(short_end_block(netuid));
        let overdue = position(alice(), netuid).unwrap();
        assert!(overdue.overdue);
        assert_eq!(short_rate(), 1_800);
        assert_invariants();
    });
}

/// The block at which the chain tries to end the short of Alice.
fn short_end_block(netuid: NetUid) -> u64 {
    end_block(Side::Short, alice(), netuid)
}
