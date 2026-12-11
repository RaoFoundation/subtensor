//! Attacks on longs and the reasoning of `SPEC-longs.md` section 13: a default cannot beat a
//! plain sale of the collateral, whatever the holder does to the price; and a long and a
//! short on one subnet.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{
    assert_noop, assert_ok,
    storage::{TransactionOutcome, with_transaction},
};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, Error, Event, HolderPositions, LongParamsStore, TotalPositions,
    math::within_share, params::LongParams,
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

/// The largest lift the collateral covers on the pool of `netuid`.
fn largest_lift(netuid: NetUid, collateral: u64) -> u64 {
    largest_covered_lift(netuid, collateral)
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

/// The largest lift an open of a long by the team would be let through with now, by the
/// open itself, run and rolled back.
fn largest_open(netuid: NetUid, collateral: u64) -> u64 {
    let opens = |lift: u64| {
        with_transaction(|| {
            TransactionOutcome::Rollback(open_long(alice(), netuid, lift, collateral))
        })
        .is_ok()
    };
    let mut low = crate::LendingParamsStore::<Test>::get().min_notional;
    assert!(opens(low));
    let mut high = pool_tao(netuid) / 2;
    assert!(!opens(high));
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if opens(mid) {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

/// The TAO the team ends with over what it started with, when it dumps its other alpha
/// first and opens the largest long it can in the same block, never repays, and sells the
/// collateral the default gives back. The dump comes before the open: the pool of the
/// start of the block is the pool before the dump.
fn team_dumps_longs_in_the_same_block_and_defaults() -> u64 {
    let mut gain = 0;
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        uncap_longs();
        let start = balance(&alice());
        // What the pool of the start of the block alone would let the collateral lift.
        let on_the_start_pool = largest_lift(netuid, TEAM_COLLATERAL);
        sell(alice(), netuid, TEAM_OTHER_ALPHA);
        let dumped = balance(&alice());
        // The open must pass on the live pool too. On the dumped pool the same lift is a
        // larger share, so the collateral covers less of it.
        assert_noop!(
            open_long(alice(), netuid, on_the_start_pool, TEAM_COLLATERAL),
            Error::<Test>::CoverageNotMet
        );
        let lift = largest_open(netuid, TEAM_COLLATERAL);
        assert!(lift < on_the_start_pool && lift > on_the_start_pool / 2);
        assert_ok!(open_long(alice(), netuid, lift, TEAM_COLLATERAL));
        assert_eq!(balance(&alice()), dumped + lift);
        System::reset_events();
        run_lending_to(60_000);
        assert!(long(alice(), netuid).is_none());
        let refunded = stake(alice(), netuid);
        if refunded > 0 {
            sell(alice(), netuid, refunded);
        }
        gain = balance(&alice()) - start;
        assert_invariants();
    });
    gain
}

// The dump cover is sized for a dump after the open. A dump before the open, in the same
// block, leaves the pool of the start of the block as it was: on that pool alone the team
// would lift as much as with no dump, out of a pool that holds less TAO. The open must
// pass on the live pool too, so the team does not beat the plain sale.
/// Walk-away TAO may beat a plain collateral sale by at most 100 bps: Karl's excess
/// alpha burn raises the pool price before refunded collateral is sold (Jacob Option B).
fn walk_away_within_100_bps(walked: u64, sold: u64) -> bool {
    u128::from(walked).saturating_mul(10_000) <= u128::from(sold).saturating_mul(10_100)
}

#[test]
fn a_team_that_dumps_and_then_opens_in_the_same_block_does_not_beat_selling_the_collateral() {
    let sold = team_sells();
    let dumped_first = team_dumps_longs_in_the_same_block_and_defaults();
    assert!(
        walk_away_within_100_bps(dumped_first, sold),
        "the long after a dump paid {dumped_first}, the plain sale {sold} (max 100 bps Karl burn edge)"
    );
}

#[test]
fn a_team_that_opens_a_long_and_dumps_its_alpha_does_not_beat_selling_the_collateral() {
    let sold = team_sells();
    let defaulted = team_longs_dumps_and_defaults();
    assert!(
        walk_away_within_100_bps(defaulted, sold),
        "the long paid {defaulted}, the plain sale {sold} (max 100 bps Karl burn edge)"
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
            assert!(lift < sale_at_open / 4 && lift > 400 * RAO);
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
            // Karl excess-alpha burn can raise the post-default sale price of refunded
            // collateral; allow at most a 100 bps edge over the open-time sale (Jacob Option B).
            let holds = lift + sale(netuid, alpha_refunded);
            assert!(
                walk_away_within_100_bps(holds, sale_at_open),
                "price {price_after}: holds {holds}, sale_at_open {sale_at_open}"
            );
            assert_invariants();
        });
    }
}

#[test]
fn a_long_and_a_short_on_one_subnet_keep_their_own_books_and_caps() {
    new_test_ext().execute_with(|| {
        minted_shorts();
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

        // Both sides pay interest, each from its own source: a short
        // from its TAO collateral, a long by a sale of its alpha collateral. The interest
        // of each is burned as TAO: the short's straight from its collateral, the long's
        // after the sale.
        let issued = tao_issuance();
        System::reset_events();
        // The hook first runs at the last block of the charge window of the four: all of
        // them are charged there.
        jump_lending_to(3_599);
        let events = lending_events();
        let short_interest: u64 = events
            .iter()
            .filter_map(|event| match event {
                Event::InterestCharged { tao, .. } => Some(*tao),
                _ => None,
            })
            .sum();
        let long_interest: u64 = long_charges().iter().map(|charge| charge.1).sum();
        assert_eq!(events.len(), 4);
        let due = 2 * interest_at(LIFT, 2_000, 3_598);
        assert!(long_interest >= due && long_interest <= due + 4);
        assert!(short_interest > 0);
        assert_eq!(tao_issuance(), issued - long_interest - short_interest);
        // No interest mints or burns alpha.
        assert_eq!(alpha_issuance(netuid), alpha_issued + 2 * Q);
        assert_eq!(scheduled_charges(), 4);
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
