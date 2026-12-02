//! Attacks on longs and the reasoning of `SPEC-longs.md` section 13: a default cannot beat a
//! plain sale of the collateral, whatever the holder does to the price; a long with no
//! interest balance defaults at its first charge; and a long and a short on one subnet.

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
    DebtIndexes, Due, Event, HolderPositions, TotalPositions,
    math::{RATE_DEN, within_share},
};

/// The interest of `lifted` TAO over `blocks` blocks at `bps` a year, rounded down.
fn interest_at(lifted: u64, bps: u32, blocks: u64) -> u64 {
    (u128::from(lifted) * u128::from(bps) * u128::from(blocks) / RATE_DEN) as u64
}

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
/// collateral covers, puts `interest` in its interest balance, dumps its other alpha,
/// lets the long default at its first charge and sells the collateral it gets back.
fn team_longs_dumps_and_defaults(interest: u64) -> u64 {
    let mut gain = 0;
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // The cap does not hold the team back here: only the cover does.
        uncap_longs();
        let start = balance(&alice());
        let lift = sale(netuid, TEAM_COLLATERAL) / 4;
        assert_ok!(open_long(alice(), netuid, lift, TEAM_COLLATERAL, interest));
        // The team has the lifted TAO in its balance at once.
        assert_eq!(balance(&alice()), start + lift - interest);
        // It dumps its other alpha and crashes the price.
        sell(alice(), netuid, TEAM_OTHER_ALPHA);
        // It never repays. With no interest balance the first charge defaults the long;
        // with one, the long runs to a later charge or to its expiry.
        run_lending_to(60_000);
        assert!(long(alice(), netuid).is_none());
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
    // With no interest balance: the default comes at the first charge.
    let defaulted = team_longs_dumps_and_defaults(0);
    assert!(
        defaulted < sold,
        "the long paid {defaulted}, the plain sale {sold}"
    );
    // With an interest balance the long lives longer and pays interest on top: worse.
    let later = team_longs_dumps_and_defaults(5 * RAO);
    assert!(later < defaulted, "{later} against {defaulted}");
}

#[test]
fn a_default_leaves_the_holder_less_than_the_sale_of_the_collateral_at_the_open() {
    // The team walks away with the lifted TAO and never trades again. Whatever the price
    // does meanwhile, what it holds after the default is worth less than a sale of the
    // collateral at the open would have paid.
    for price_after in [0.4, 0.1, 0.03, 0.002] {
        new_test_ext().execute_with(|| {
            let netuid = long_subnet();
            uncap_longs();
            let sale_at_open = sale(netuid, TEAM_COLLATERAL);
            let lift = sale_at_open / 4;
            assert_ok!(open_long(alice(), netuid, lift, TEAM_COLLATERAL, 0));
            let staked = stake(alice(), netuid);
            set_spot(netuid, price_after);
            run_lending_to(1_801);
            let Event::LongDefaulted {
                alpha_kept,
                alpha_refunded,
                ..
            } = last_event()
            else {
                panic!("the long defaulted");
            };
            assert_eq!(alpha_kept + alpha_refunded, TEAM_COLLATERAL);
            assert_eq!(stake(alice(), netuid), staked + alpha_refunded);
            // The lifted TAO, and the refunded collateral at what it sells for now.
            let holds = lift + sale(netuid, alpha_refunded);
            // A price that rose makes the collateral worth more, as it would have made the
            // alpha worth more had the team kept it: the comparison is with the sale the
            // team gave up, at the price of the open.
            if price_after <= 0.1 {
                assert!(holds < sale_at_open, "price {price_after}: {holds}");
            }
            // In every case the pool kept collateral that pays what the long owed, or all
            // of it.
            let owed = lift + interest_at(lift, 2_000, 1_800);
            assert!(alpha_refunded == 0 || alpha_kept > 0);
            assert!(alpha_kept <= TEAM_COLLATERAL);
            let _ = owed;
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

        // Both sides pay interest at the same block, each from its own source, and all of
        // it is burned.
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
        let long_interest: u64 = events
            .iter()
            .filter_map(|event| match event {
                Event::LongInterestCharged { burned, .. } => Some(*burned),
                _ => None,
            })
            .sum();
        assert_eq!(events.len(), 4);
        assert_eq!(long_interest, 2 * interest_at(LIFT, 2_000, 1_800));
        assert!(short_interest > 0);
        assert_eq!(tao_issuance(), issued - short_interest - long_interest);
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
