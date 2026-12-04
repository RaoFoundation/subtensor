//! A buying long: the holder locks alpha, the pool lifts TAO, and the same call spends
//! that TAO on alpha that stays locked.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use sp_runtime::DispatchError;

use super::{mock::*, setup::*};
use crate::{BuyLongPositions, Error, Event};

#[test]
fn a_buying_long_locks_the_bought_alpha_and_pays_the_holder_no_tao() {
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        let held = balance(&alice());
        let staked = stake(alice(), netuid);
        assert_eq!(
            Lending::open_buy_long(
                RuntimeOrigin::signed(alice()),
                netuid,
                LIFT,
                LONG_COLLATERAL,
                long_hotkey(),
                0
            ),
            Err(DispatchError::from(Error::<Test>::BuyLongingDisabled))
        );
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        System::reset_events();
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid,
            LIFT,
            LONG_COLLATERAL,
            long_hotkey(),
            0
        ));
        // The holder does not receive the lifted TAO.
        assert_eq!(balance(&alice()), held);
        let pos = BuyLongPositions::<Test>::get(netuid, alice()).unwrap();
        assert!(pos.collateral > LONG_COLLATERAL);
        assert_eq!(pos.lifted_tao, LIFT);
        let Event::BuyLongOpened {
            alpha_bought,
            collateral_locked,
            ..
        } = last_event()
        else {
            panic!("the buying long opened");
        };
        assert_eq!(collateral_locked, LONG_COLLATERAL + alpha_bought);
        assert!(alpha_bought > 0);
        assert_eq!(stake(alice(), netuid), staked - LONG_COLLATERAL);

        System::reset_events();
        assert_ok!(Lending::close_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid
        ));
        assert!(BuyLongPositions::<Test>::get(netuid, alice()).is_none());
        assert_eq!(balance(&alice()), held);
        assert!(stake(alice(), netuid) > staked - LONG_COLLATERAL);
        assert_invariants();
    });
}
