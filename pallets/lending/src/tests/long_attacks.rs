//! Attacks on longs and the reasoning of `SPEC-longs.md` section 13: a default cannot beat a
//! plain sale of the collateral, whatever the holder does to the price; and a long and a
//! short on one subnet.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Due, Event, HolderPositions, LongParamsStore, TotalPositions, math::within_share,
    params::LongParams,
};

/// Sells `alpha` of the stake of `who` on the tests' hotkey into the pool, with the normal
/// unstake.
fn sell(who: U256, netuid: NetUid, alpha: u64) {
    assert_ok!(SubtensorModule::remove_stake(
        RuntimeOrigin::signed(who),
        long_hotkey(),
        netuid,
        AlphaBalance::from(alpha)
    ));
}

/// The largest lift the collateral covers on the pool of `netuid`: the cover reads the pool
/// after the lift, so the lift is a little less than a quarter of what the collateral sells
/// for now.
fn largest_lift(netuid: NetUid, collateral: u64) -> u64 {
    let (mut low, mut high) = (10 * RAO, sale(netuid, collateral) / 4 + 1);
    let covered = |lift: u64| {
        Lending::quote_open_long(netuid, lift, collateral)
            .is_ok_and(|quote| quote.sale_value >= quote.cover)
    };
    assert!(covered(low) && !covered(high));
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if covered(mid) {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

/// The team's collateral and the other alpha it holds and dumps.
const TEAM_COLLATERAL: u64 = 40_000 * RAO;
const TEAM_OTHER_ALPHA: u64 = 60_000 * RAO;

/// The TAO the team (Alice) ends with over what it started with, when it sells its
/// collateral at the start and then dumps its other alpha: the plain sale.
fn team_sells() -> u64 {
    let mut gain = 0;
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let start = balance(&alice());
        sell(alice(), netuid, TEAM_COLLATERAL);
        sell(alice(), netuid, TEAM_OTHER_ALPHA);
        assert_eq!(stake(alice(), netuid), 0);
        gain = balance(&alice()) - start;
    });
    gain
}

/// The TAO the team ends with over what it started with, when it opens the largest long its
/// collateral covers, dumps its other alpha, never repays, lets the long run to its expiry
/// and sells the collateral it gets back.
fn team_longs_dumps_and_defaults() -> u64 {
    let mut gain = 0;
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // The cap does not hold the team back here: only the cover does.
        uncap_longs();
        let start = balance(&alice());
        let lift = largest_lift(netuid, TEAM_COLLATERAL);
        assert_ok!(open_long(alice(), netuid, lift, TEAM_COLLATERAL));
        // The team has the lifted TAO in its balance at once.
        assert_eq!(balance(&alice()), start + lift);
        // It dumps its other alpha and crashes the price.
        sell(alice(), netuid, TEAM_OTHER_ALPHA);
        // It never repays. The long pays its interest from its collateral for seven days
        // and then defaults at its expiry.
        System::reset_events();
        run_lending_to(60_000);
        assert!(long(alice(), netuid).is_none());
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::LongExpired { .. }))
        );
        // It sells the collateral the default gave back.
        let refunded = stake(alice(), netuid);
        if refunded > 0 {
            sell(alice(), netuid, refunded);
        }
        gain = balance(&alice()) - start;
        assert_invariants();
    });
    gain
}

#[test]
fn a_team_that_opens_a_long_and_dumps_its_alpha_does_not_beat_selling_the_collateral() {
    let sold = team_sells();
    let defaulted = team_longs_dumps_and_defaults();
    assert!(
        defaulted < sold,
        "the long paid {defaulted}, the plain sale {sold}"
    );
}

#[test]
fn a_default_leaves_the_holder_less_than_the_sale_of_the_collateral_at_the_open() {
    // The team walks away with the lifted TAO and never trades again. Whatever the price
    // does meanwhile, what it holds after the default is worth less than a sale of the
    // collateral at the open would have paid.
    for price_after in [0.1, 0.03, 0.002] {
        new_test_ext().execute_with(|| {
            let netuid = long_subnet();
            uncap_longs();
            assert_ok!(Lending::set_long_params(
                RuntimeOrigin::root(),
                LongParams {
                    max_long_duration_blocks: 7_200,
                    ..LongParamsStore::<Test>::get()
                }
            ));
            let sale_at_open = sale(netuid, TEAM_COLLATERAL);
            let lift = largest_lift(netuid, TEAM_COLLATERAL);
            assert!(lift < sale_at_open / 4);
            assert_ok!(open_long(alice(), netuid, lift, TEAM_COLLATERAL));
            let staked = stake(alice(), netuid);
            set_spot(netuid, price_after);
            System::reset_events();
            run_lending_to(7_201);
            let Event::LongExpired {
                alpha_kept,
                alpha_refunded,
                ..
            } = last_event()
            else {
                panic!("the long expired");
            };
            // The collateral paid interest, and the default kept or refunded the rest.
            let sold: u64 = long_charges().iter().map(|charge| charge.2).sum();
            assert_eq!(alpha_kept + alpha_refunded + sold, TEAM_COLLATERAL);
            assert_eq!(stake(alice(), netuid), staked + alpha_refunded);
            // The lifted TAO, and the refunded collateral at what it sells for now.
            let holds = lift + sale(netuid, alpha_refunded);
            assert!(holds < sale_at_open, "price {price_after}: {holds}");
            assert_invariants();
        });
    }
}

#[test]
fn a_long_and_a_short_on_one_subnet_keep_their_own_books_and_caps() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let pool_before = pool_tao(netuid);
        let spot_before = spot(netuid);
        let alpha_issued = alpha_issuance(netuid);

        // Alice holds one of each on the subnet; Bob a long, Carol a short.
        open_standard_long(alice(), netuid);
        // The lift did not move the price.
        assert_eq!(spot(netuid), spot_before);
        open_standard(alice(), netuid);
        // The short's sale did.
        assert!(spot(netuid) < spot_before);
        open_standard_long(bob(), netuid);
        open_standard(carol(), netuid);
        assert_eq!(
            HolderPositions::<Test>::get(alice()).to_vec(),
            vec![(Side::Long, netuid), (Side::Short, netuid)]
        );
        assert_eq!(TotalPositions::<Test>::get(), 4);
        // One debt index serves both sides.
        assert_eq!(DebtIndexes::<Test>::iter().count(), 1);

        // Each side has its own books.
        let (minted, _, proceeds) = books(netuid);
        assert_eq!(minted, 2 * Q);
        assert_eq!(
            proceeds,
            position(alice(), netuid).unwrap().proceeds
                + position(carol(), netuid).unwrap().proceeds
        );
        assert_eq!(lift_total(netuid), 2 * LIFT);
        // And its own cap on the live pool: each is within 1% on its own.
        assert!(within_share(u128::from(proceeds), pool_tao(netuid), 100));
        assert!(within_share(u128::from(2 * LIFT), pool_tao(netuid), 100));
        // The pair thinned the pool: the lifts and the proceeds left it, and the swap fee
        // of the two sales, which is paid to the block author.
        let left = pool_before - 2 * LIFT - proceeds;
        assert!(pool_tao(netuid) <= left && pool_tao(netuid) > left - RAO);
        // Only the shorts changed alpha issuance.
        assert_eq!(alpha_issuance(netuid), alpha_issued + 2 * Q);
        assert_invariants();

        // Both sides pay interest at the same block, each from its own source: a short
        // from its TAO collateral, a long by a sale of its alpha collateral. All of it is
        // burned.
        let issued = tao_issuance();
        System::reset_events();
        run_lending_to(1_801);
        let events = lending_events();
        let short_interest: u64 = events
            .iter()
            .filter_map(|event| match event {
                Event::InterestCharged { burned, .. } => Some(*burned),
                _ => None,
            })
            .sum();
        let long_interest: u64 = long_charges().iter().map(|charge| charge.1).sum();
        assert_eq!(events.len(), 4);
        let due = 2 * interest_at(LIFT, 2_000, 1_800);
        assert!(long_interest >= due && long_interest <= due + 4);
        assert!(short_interest > 0);
        assert_eq!(tao_issuance(), issued - short_interest - long_interest);
        assert_eq!(alpha_issuance(netuid), alpha_issued + 2 * Q);
        assert_eq!(Due::<Test>::iter_key_prefix(3_601).count(), 4);
        assert_invariants();

        // Alice closes both. Each close touches its own position only.
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert!(position(alice(), netuid).is_some());
        assert_eq!(lift_total(netuid), LIFT);
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        assert_eq!(books(netuid).0, Q);
        // The index stays while Bob's long and Carol's short are open.
        assert!(DebtIndexes::<Test>::contains_key(netuid));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(carol()),
            netuid,
            u64::MAX
        ));
        assert!(DebtIndexes::<Test>::contains_key(netuid));
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(bob()), netuid));
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert_invariants();
    });
}

#[test]
fn a_dissolution_settles_a_long_and_a_short_of_one_coldkey() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard(alice(), netuid);
        open_standard_long(alice(), netuid);
        step_lending(500);
        let events = dissolve_to_completion(netuid);
        let settled: Vec<&Event<Test>> = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    Event::ShortSettledOnDissolution { .. }
                        | Event::LongSettledOnDissolution { .. }
                )
            })
            .collect();
        // Each position is settled exactly once, the short first.
        assert_eq!(settled.len(), 2);
        assert!(matches!(
            settled[0],
            Event::ShortSettledOnDissolution { who, .. } if *who == alice()
        ));
        assert!(matches!(
            settled[1],
            Event::LongSettledOnDissolution { who, .. } if *who == alice()
        ));
        assert_eq!(TotalPositions::<Test>::get(), 0);
        assert!(HolderPositions::<Test>::get(alice()).is_empty());
        assert_eq!((books(netuid), lift_total(netuid)), ((0, 0, 0), 0));
        assert_invariants();
    });
}
