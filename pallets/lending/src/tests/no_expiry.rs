//! A position never ends by time (`SPEC-v2.3.md` section 6, `SPEC-longs.md` section 8): a
//! short and a long that pay their charges stay open far past any former maximum
//! duration, and the chain only charges them. They end by the holder's close, a default at
//! a charge, or the removal of their subnet.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;

use super::{mock::*, setup::*};
use crate::{Event, LongParamsStore, TotalPositions, params::LongParams};

/// Far past the former maximum duration of a position, 50,400 blocks, and its end window.
const FAR: u64 = 100_000;

#[test]
fn a_short_stays_open_far_past_the_former_maximum_duration() {
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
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
fn a_long_stays_open_far_past_its_duration_parameter() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        // The duration parameter sizes the interest headroom of the dump cover and nothing
        // else: a long opened under a short one is not ended by it.
        assert_ok!(Lending::set_long_params(
            RuntimeOrigin::root(),
            LongParams {
                max_long_duration_blocks: 7_200,
                ..LongParamsStore::<Test>::get()
            }
        ));
        open_standard_long(alice(), netuid);
        System::reset_events();
        run_lending_to(FAR);
        let pos = long(alice(), netuid).expect("the long stays open");
        assert!(pos.collateral > 0);
        let events = lending_events();
        assert!(events.len() >= 50, "{} charges", events.len());
        assert!(
            events
                .iter()
                .all(|event| matches!(event, Event::LongInterestCharged { .. }))
        );
        assert_eq!(scheduled_charges(), 1);
        assert_eq!(TotalPositions::<Test>::get(), 1);
        assert_invariants();
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert!(long(alice(), netuid).is_none());
        assert_invariants();
    });
}
