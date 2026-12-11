//! Independent interest-alpha-sold books for regular and buying longs (Jacob #1).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::assert_ok;
use pallet_subtensor::LendingInterface;
use sp_core::U256;
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::LongInterestAlphaSold;

fn fresh() -> U256 {
    U256::from(88_401)
}

fn sold(side: Side, who: U256, netuid: NetUid) -> u64 {
    LongInterestAlphaSold::<Test>::get((netuid, side, who))
}

#[test]
fn regular_and_buying_longs_keep_independent_interest_sold_books() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        begin_block_on(netuid);
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));

        // Run far enough that each side's first charge has fired (they may share a block).
        run_lending_to(charge_block(Side::Long, alice(), netuid));
        run_lending_to(charge_block(Side::BuyLong, alice(), netuid));
        let long_sold = sold(Side::Long, alice(), netuid);
        let buy_sold = sold(Side::BuyLong, alice(), netuid);
        assert!(long_sold > 0, "regular long must record interest sales");
        assert!(buy_sold > 0, "buying long must record interest sales");

        // Closing the regular long consumes only its book.
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert!(long(alice(), netuid).is_none());
        assert_eq!(sold(Side::Long, alice(), netuid), 0);
        assert_eq!(
            sold(Side::BuyLong, alice(), netuid),
            buy_sold,
            "buying-long interest history must survive the regular close"
        );
        assert!(buy_long(alice(), netuid).is_some());

        assert_ok!(Lending::close_buy_long(
            RuntimeOrigin::signed(alice()),
            netuid
        ));
        assert!(buy_long(alice(), netuid).is_none());
        assert_eq!(sold(Side::BuyLong, alice(), netuid), 0);
        assert_eq!(sold(Side::Long, alice(), netuid), 0);
        assert_invariants();
    });
}

#[test]
fn coldkey_swap_moves_interest_sold_with_each_long_position() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        begin_block_on(netuid);
        assert_ok!(open_long(alice(), netuid, LIFT, LONG_COLLATERAL));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));

        run_lending_to(charge_block(Side::Long, alice(), netuid));
        run_lending_to(charge_block(Side::BuyLong, alice(), netuid));
        let long_sold = sold(Side::Long, alice(), netuid);
        let buy_sold = sold(Side::BuyLong, alice(), netuid);
        assert!(long_sold > 0 && buy_sold > 0);

        let new = fresh();
        fund(&new, START_BALANCE);
        <Lending as LendingInterface<U256>>::on_coldkey_swap(&alice(), &new)
            .expect("destination holds no position");

        assert_eq!(sold(Side::Long, alice(), netuid), 0);
        assert_eq!(sold(Side::BuyLong, alice(), netuid), 0);
        assert_eq!(sold(Side::Long, new, netuid), long_sold);
        assert_eq!(sold(Side::BuyLong, new, netuid), buy_sold);
        assert!(long(alice(), netuid).is_none());
        assert!(buy_long(alice(), netuid).is_none());
        assert!(long(new, netuid).is_some());
        assert!(buy_long(new, netuid).is_some());

        // Closing under the new coldkey still sees the prior interest sales.
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(new), netuid));
        assert_eq!(sold(Side::Long, new, netuid), 0);
        assert_eq!(sold(Side::BuyLong, new, netuid), buy_sold);
        assert_ok!(Lending::close_buy_long(RuntimeOrigin::signed(new), netuid));
        assert_eq!(sold(Side::BuyLong, new, netuid), 0);
        assert_eq!(sold(Side::Long, alice(), netuid), 0);
        assert_eq!(sold(Side::BuyLong, alice(), netuid), 0);
        assert_invariants();
    });
}
