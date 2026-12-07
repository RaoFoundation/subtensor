//! A short never ends by time (`SPEC-v2.3.md` section 9): a short that pays its charges
//! stays open far past any duration, and the chain only charges it. It ends by its
//! holder's close, a default at a charge, or the dissolution of its subnet. A long keeps
//! its end date (`SPEC-longs.md` section 8): the chain still ends it at
//! `max_long_duration_blocks`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;

use super::{mock::*, setup::*};
use crate::{Event, LongParamsStore, Schedule, TotalPositions, params::LongParams};

/// Far past the launch duration of a long, 50,400 blocks, and its end window.
const FAR: u64 = 100_000;

fn set_long_duration(blocks: u32) {
    assert_ok!(Lending::set_long_params(
        RuntimeOrigin::root(),
        LongParams {
            max_long_duration_blocks: blocks,
            ..LongParamsStore::<Test>::get()
        }
    ));
}

#[test]
fn a_short_has_no_end_entry_and_stays_open_far_past_any_duration() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        // The short has its charge and nothing else in the schedule.
        assert_eq!(scheduled_charges(), 1);
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(Schedule::<Test>::iter_keys().count(), 1);
        System::reset_events();
        run_lending_to(FAR);
        let pos = position(alice(), netuid).expect("the short stays open");
        assert!(pos.collateral > 0);
        // The chain charged it in every window and did nothing else to it.
        let events = lending_events();
        assert!(events.len() >= 50, "{} charges", events.len());
        assert!(
            events
                .iter()
                .all(|event| matches!(event, Event::InterestCharged { .. }))
        );
        assert_eq!(scheduled_charges(), 1);
        assert_eq!(scheduled_ends(), 0);
        assert_eq!(TotalPositions::<Test>::get(), 1);
        assert_invariants();
        // The holder still ends it.
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert!(position(alice(), netuid).is_none());
        assert_invariants();
    });
}

#[test]
fn a_long_still_ends_at_its_maximum_duration_while_a_short_stays_open() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        set_long_duration(7_200);
        open_standard(bob(), netuid);
        open_standard_long(alice(), netuid);
        // Only the long has an end entry.
        assert_eq!(scheduled_ends(), 1);
        let opened = long(alice(), netuid).unwrap();
        let expiry = Lending::long_expires_at(opened.opened_at);
        assert_eq!(expiry, opened.opened_at + 7_200);
        let view = Lending::long_position_view(&alice(), netuid).unwrap();
        assert_eq!(view.ends_from, expiry);
        assert_eq!(view.ends_by, Lending::ends_by(opened.opened_at));

        run_lending_to(expiry - 1);
        assert!(long(alice(), netuid).is_some());
        System::reset_events();
        run_lending_to(expiry);

        // The long ended at its end date; the short opened with it did not.
        assert!(long(alice(), netuid).is_none());
        assert!(
            lending_events()
                .iter()
                .any(|event| matches!(event, Event::LongExpired { who, .. } if *who == alice()))
        );
        assert_eq!(scheduled_ends(), 0);
        assert!(position(bob(), netuid).is_some());
        assert_invariants();

        run_lending_to(FAR);
        assert!(position(bob(), netuid).is_some());
        assert_eq!(TotalPositions::<Test>::get(), 1);
        assert_invariants();
    });
}
