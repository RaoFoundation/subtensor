//! The try-state checks catch each broken invariant (spec section 14).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{BoundedVec, assert_ok};
use pallet_subtensor::SubnetAlphaOut;
use sp_core::U256;
use sp_runtime::TryRuntimeError;
use subtensor_runtime_common::{AlphaBalance, NetUid};

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, HolderPositions, LendingParamsStore, LongCollateralTotal, LongLiftTotal,
    LongParamsStore, LongPositions, Positions, ShortParamsStore, ShortProceedsTotal,
    SyntheticOutstanding, TotalPositions,
    math::{ACCRUAL_DEN, RATE_DEN},
    params::{LendingParams, ShortParams},
    types::DebtIndex,
};

/// Runs `corrupt` on a chain with two open shorts and returns what try-state says.
fn broken(corrupt: impl FnOnce(NetUid)) -> Result<(), TryRuntimeError> {
    let mut outcome = Ok(());
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        open_standard(bob(), netuid);
        assert_ok!(Lending::do_try_state());
        corrupt(netuid);
        outcome = Lending::do_try_state();
    });
    outcome
}

fn fails_with(corrupt: impl FnOnce(NetUid), message: &'static str) {
    assert_eq!(broken(corrupt), Err(TryRuntimeError::Other(message)));
}

#[test]
fn a_sound_state_passes() {
    assert_eq!(broken(|_| ()), Ok(()));
    // An empty chain passes too.
    new_test_ext().execute_with(|| {
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn invariant_1_the_outstanding_book() {
    fails_with(
        |netuid| SyntheticOutstanding::<Test>::mutate(netuid, |total| *total += 1),
        "1: SyntheticOutstanding is not the sum of the shorts' q",
    );
    fails_with(
        SyntheticOutstanding::<Test>::remove,
        "1: SyntheticOutstanding is not the sum of the shorts' q",
    );
    // A book of a subnet with no short.
    fails_with(
        |_| SyntheticOutstanding::<Test>::insert(NetUid::from(40), 1),
        "1: SyntheticOutstanding is not the sum of the shorts' q",
    );
    fails_with(
        |netuid| {
            Positions::<Test>::mutate(netuid, alice(), |pos| pos.as_mut().unwrap().q -= 1);
        },
        "1: SyntheticOutstanding is not the sum of the shorts' q",
    );
}

#[test]
fn invariant_2_the_proceeds_total() {
    fails_with(
        |netuid| ShortProceedsTotal::<Test>::mutate(netuid, |total| *total -= 1),
        "2: ShortProceedsTotal is not the sum of the shorts' proceeds",
    );
    fails_with(
        |_| ShortProceedsTotal::<Test>::insert(NetUid::from(40), 5),
        "2: ShortProceedsTotal is not the sum of the shorts' proceeds",
    );
}

#[test]
fn invariant_3_custody_holds_the_books() {
    fails_with(
        |netuid| {
            Lending::burn(&custody(alice(), netuid), 1);
        },
        "3: custody holds less than collateral + proceeds + lifted TAO",
    );
    fails_with(
        |netuid| {
            Positions::<Test>::mutate(netuid, alice(), |pos| {
                pos.as_mut().unwrap().collateral = u64::MAX;
            });
        },
        "3: collateral + proceeds + lifted TAO overflows",
    );
    // A surplus someone sent is not a fault.
    assert_eq!(
        broken(|netuid| fund(&custody(alice(), netuid), RAO)),
        Ok(())
    );
}

#[test]
fn invariant_8_no_collateral_with_interest_due() {
    fails_with(
        |netuid| {
            Positions::<Test>::mutate(netuid, alice(), |pos| {
                let pos = pos.as_mut().unwrap();
                pos.collateral = 0;
                pos.accrual.due = 1;
            });
        },
        "8: no open position has no collateral and interest due",
    );
    // Either one alone is a state the pallet reaches.
    assert_eq!(
        broken(|netuid| {
            Positions::<Test>::mutate(netuid, alice(), |pos| {
                pos.as_mut().unwrap().accrual.due = 1;
            });
        }),
        Ok(())
    );
}

#[test]
fn invariant_9_the_accrual_remainder() {
    fails_with(
        |netuid| {
            Positions::<Test>::mutate(netuid, alice(), |pos| {
                pos.as_mut().unwrap().accrual.remainder = ACCRUAL_DEN;
            });
        },
        "9: accrual remainder is a rao or more",
    );
}

#[test]
fn the_debt_index_belongs_to_a_subnet_with_open_shorts_and_is_never_behind_a_position() {
    // A subnet with open shorts and no sums to accrue to.
    fails_with(
        DebtIndexes::<Test>::remove,
        "a subnet with open positions has no debt index",
    );
    // An index of a subnet with no short.
    fails_with(
        |netuid| {
            DebtIndexes::<Test>::insert(
                NetUid::from(u16::from(netuid) + 7),
                DebtIndex::starting_at(1u64),
            );
        },
        "debt index of a subnet with no open position",
    );
    // An index from the future.
    fails_with(
        |netuid| {
            DebtIndexes::<Test>::mutate(netuid, |index| index.as_mut().unwrap().at = 9);
        },
        "debt index ahead of the chain",
    );
    // A position that has accrued more blocks than its subnet has counted.
    fails_with(
        |netuid| {
            Positions::<Test>::mutate(netuid, alice(), |pos| {
                pos.as_mut().unwrap().accrual.seen = flat_sums(2_000, 1);
            });
        },
        "a position has accrued past its subnet's debt sums",
    );
    // The index steps with the chain and the positions follow it at their charges.
    new_test_ext().execute_with(|| {
        let netuid = lending_subnet();
        open_standard(alice(), netuid);
        run_lending_to(2_000);
        assert_eq!(DebtIndexes::<Test>::get(netuid).unwrap().at, 2_000);
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn invariant_10_the_schedule_and_the_expiry_index() {
    fails_with(
        |netuid| {
            let pos = position(alice(), netuid).unwrap();
            Lending::unschedule_charge(Side::Short, netuid, &alice(), pos.charge_by);
        },
        "position without a scheduled charge",
    );
    fails_with(
        |netuid| {
            let pos = position(alice(), netuid).unwrap();
            Lending::unschedule_end(Side::Short, netuid, &alice(), pos.opened_at);
        },
        "10: position with no scheduled end",
    );
    // An entry of the schedule is of an open position, in the window of that position
    // and at the place of its ticket for that window.
    let entry = |lane: Lane, window: u64, place: u64, who: U256| {
        move |netuid: NetUid| {
            crate::Schedule::<Test>::insert(
                (
                    lane,
                    window.to_be_bytes(),
                    place.to_be_bytes(),
                    (Side::Short, netuid, who),
                ),
                (),
            );
        }
    };
    fails_with(
        entry(Lane::Charge, 9_999, 0, carol()),
        "10: schedule entry without a position",
    );
    fails_with(
        entry(Lane::Charge, 9_999, 0, alice()),
        "10: schedule entry is not in the window of its position",
    );
    fails_with(
        entry(Lane::ShortEnd, 7, 0, carol()),
        "10: schedule entry without a position",
    );
    fails_with(
        entry(Lane::ShortEnd, 7, 0, alice()),
        "10: schedule entry is not in the window of its position",
    );
    fails_with(
        entry(Lane::LongEnd, 0, 0, alice()),
        "10: schedule entry in the lane of another side",
    );
    // Ticket place is no longer recomputed in try-state: the ticket mixes the parent hash
    // at schedule time, so a second entry for Alice in the right window at another place
    // is not rejected by invariant 10.
}

#[test]
fn the_holder_lists_and_the_count() {
    fails_with(
        |_| HolderPositions::<Test>::remove(alice()),
        "HolderPositions misses an open position",
    );
    fails_with(
        |netuid| {
            HolderPositions::<Test>::insert(
                carol(),
                BoundedVec::truncate_from(vec![(Side::Short, netuid)]),
            );
        },
        "HolderPositions lists a position that is not open",
    );
    fails_with(
        |netuid| {
            HolderPositions::<Test>::insert(
                alice(),
                BoundedVec::truncate_from(vec![(Side::Short, netuid), (Side::Short, netuid)]),
            );
        },
        "HolderPositions lists a position twice",
    );
    fails_with(
        |_| HolderPositions::<Test>::insert(carol(), BoundedVec::default()),
        "HolderPositions stores an empty list",
    );
    fails_with(
        |_| TotalPositions::<Test>::put(3),
        "TotalPositions is not the number of open positions",
    );
}

#[test]
fn invariant_11_the_positions_of_a_flagged_subnet_wait_for_the_one_settlement() {
    // Between the flag and the settlement the positions are open, with their debt index,
    // as before.
    assert_eq!(
        broken(|netuid| {
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        }),
        Ok(())
    );
    // The settlement is whole: after it the subnet has no position, no book and no debt
    // index, and nothing that records a settlement.
    assert_eq!(
        broken(|netuid| {
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
            let done = settle_now(netuid);
            assert_eq!(done.shorts, 2);
            assert!(!has_lending_records(netuid));
        }),
        Ok(())
    );
    // A book that outlives the settlement is caught.
    for tamper in [
        (|netuid| SyntheticOutstanding::<Test>::insert(netuid, 5)) as fn(NetUid),
        |netuid| ShortProceedsTotal::<Test>::insert(netuid, 5),
    ] {
        assert!(
            broken(|netuid| {
                assert_ok!(SubtensorModule::do_dissolve_network(netuid));
                settle_now(netuid);
                tamper(netuid);
            })
            .is_err()
        );
    }
}

#[test]
fn invariant_13_the_parameters() {
    assert_eq!(
        broken(|_| {
            ShortParamsStore::<Test>::put(ShortParams {
                cover_bps: crate::params::MIN_SHORT_COVER_BPS,
                max_short_share_bps: u32::MAX,
                max_short_duration_blocks: u32::MAX,
            });
            LendingParamsStore::<Test>::put(LendingParams {
                rate_cap_bps: u32::MAX,
                ..LendingParams::default()
            });
        }),
        Ok(())
    );
    fails_with(
        |_| {
            ShortParamsStore::<Test>::put(ShortParams {
                cover_bps: crate::params::MIN_SHORT_COVER_BPS - 1,
                ..ShortParams::default()
            });
        },
        "13: ShortParams absent, undecodable, or cover_bps below minimum",
    );
    fails_with(
        |_| {
            ShortParamsStore::<Test>::kill();
        },
        "13: ShortParams absent, undecodable, or cover_bps below minimum",
    );
    fails_with(
        |_| {
            LendingParamsStore::<Test>::kill();
        },
        "13: LendingParams absent or undecodable",
    );
}

/// Runs `corrupt` on a chain with two open longs and a short and returns what try-state
/// says.
fn broken_long(corrupt: impl FnOnce(NetUid)) -> Result<(), TryRuntimeError> {
    let mut outcome = Ok(());
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        open_standard_long(bob(), netuid);
        open_standard(carol(), netuid);
        assert_ok!(Lending::do_try_state());
        corrupt(netuid);
        outcome = Lending::do_try_state();
    });
    outcome
}

fn long_fails_with(corrupt: impl FnOnce(NetUid), message: &'static str) {
    assert_eq!(broken_long(corrupt), Err(TryRuntimeError::Other(message)));
}

fn corrupt_long(netuid: NetUid, change: impl FnOnce(&mut crate::types::LongPosition<U256, u64>)) {
    LongPositions::<Test>::mutate(netuid, alice(), |pos| change(pos.as_mut().unwrap()));
}

#[test]
fn a_sound_state_with_longs_passes() {
    assert_eq!(broken_long(|_| ()), Ok(()));
}

#[test]
fn long_invariant_1_the_lift_total() {
    let message = "L1: LongLiftTotal is not the sum of the longs' lifted TAO";
    long_fails_with(
        |netuid| LongLiftTotal::<Test>::mutate(netuid, |total| *total += 1),
        message,
    );
    long_fails_with(LongLiftTotal::<Test>::remove, message);
    // A total of a subnet with no long.
    long_fails_with(
        |_| LongLiftTotal::<Test>::insert(NetUid::from(40), 1),
        message,
    );
    long_fails_with(
        |netuid| corrupt_long(netuid, |pos| pos.lifted_tao -= 1),
        message,
    );
}

#[test]
fn long_invariant_2_the_alpha_of_the_longs_is_outside_the_pool() {
    // The alpha the longs hold cannot be more than the alpha outside the pool.
    long_fails_with(
        |netuid| {
            corrupt_long(netuid, |pos| pos.collateral = u64::MAX / 2);
            LongCollateralTotal::<Test>::insert(netuid, u64::MAX / 2 + LONG_COLLATERAL);
        },
        "L2: the longs hold more alpha than is outside the pool",
    );
    long_fails_with(
        |netuid| SubnetAlphaOut::<Test>::insert(netuid, AlphaBalance::from(RAO)),
        "L2: the longs hold more alpha than is outside the pool",
    );
}

#[test]
fn long_invariant_8_the_accrual_of_a_long() {
    long_fails_with(
        |netuid| corrupt_long(netuid, |pos| pos.accrual.remainder = RATE_DEN),
        "L8: accrual remainder is a rao or more",
    );
    // A long cannot have accrued past the sums of its subnet.
    long_fails_with(
        |netuid| corrupt_long(netuid, |pos| pos.accrual.seen.base = u128::MAX),
        "a long has accrued past its subnet's rate sums",
    );
    long_fails_with(
        |netuid| {
            step_lending(10);
            let ahead = DebtIndexes::<Test>::get(netuid).unwrap().rates;
            DebtIndexes::<Test>::mutate(netuid, |index| {
                index.as_mut().unwrap().rates = Default::default();
            });
            corrupt_long(netuid, |pos| pos.accrual.seen = ahead);
        },
        "a long has accrued past its subnet's rate sums",
    );
}

#[test]
fn the_debt_index_of_a_subnet_with_longs_only() {
    // The index serves both sides: a subnet with a long and no short has one.
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        assert_ok!(Lending::do_try_state());
        DebtIndexes::<Test>::remove(netuid);
        assert_eq!(
            Lending::do_try_state(),
            Err(TryRuntimeError::Other(
                "a subnet with open positions has no debt index"
            ))
        );
    });
    // And loses it with its last position, of either side.
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        open_standard(alice(), netuid);
        assert_ok!(Lending::close_long(RuntimeOrigin::signed(alice()), netuid));
        assert!(DebtIndexes::<Test>::contains_key(netuid));
        assert_ok!(Lending::close_short(
            RuntimeOrigin::signed(alice()),
            netuid,
            u64::MAX
        ));
        assert!(!DebtIndexes::<Test>::contains_key(netuid));
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn long_invariant_9_the_schedule_and_the_expiry_index_by_side() {
    long_fails_with(
        |netuid| {
            let pos = long(alice(), netuid).unwrap();
            Lending::unschedule_charge(Side::Long, netuid, &alice(), pos.charge_by);
        },
        "position without a scheduled charge",
    );
    long_fails_with(
        |netuid| {
            let pos = long(alice(), netuid).unwrap();
            Lending::unschedule_end(Side::Long, netuid, &alice(), pos.opened_at);
        },
        "10: position with no scheduled end",
    );
    // An entry of the other side does not stand in for it: Carol holds a short, not a
    // long, and Alice a long, not a short.
    long_fails_with(
        |netuid| {
            crate::Schedule::<Test>::insert(
                (
                    Lane::Charge,
                    9_999u64.to_be_bytes(),
                    0u64.to_be_bytes(),
                    (Side::Long, netuid, carol()),
                ),
                (),
            );
        },
        "10: schedule entry without a position",
    );
    long_fails_with(
        |netuid| {
            crate::Schedule::<Test>::insert(
                (
                    Lane::ShortEnd,
                    0u64.to_be_bytes(),
                    0u64.to_be_bytes(),
                    (Side::Short, netuid, alice()),
                ),
                (),
            );
        },
        "10: schedule entry without a position",
    );
    long_fails_with(
        |netuid| {
            HolderPositions::<Test>::insert(
                alice(),
                BoundedVec::truncate_from(vec![(Side::Short, netuid)]),
            );
        },
        "HolderPositions misses an open position",
    );
    long_fails_with(
        |_| TotalPositions::<Test>::put(2),
        "TotalPositions is not the number of open positions",
    );
}

#[test]
fn long_invariant_10_no_long_and_no_book_is_left_after_the_settlement() {
    // A flagged subnet's long is open until the settlement, and gone after it.
    new_test_ext().execute_with(|| {
        let netuid = long_subnet();
        open_standard_long(alice(), netuid);
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_ok!(Lending::do_try_state());
        assert_eq!(settle_now(netuid).longs, 1);
        assert!(!has_lending_records(netuid));
        assert_ok!(Lending::do_try_state());
    });
    // A book of the longs that outlives them.
    for tamper in [
        (|netuid| LongLiftTotal::<Test>::insert(netuid, 5)) as fn(NetUid),
        |netuid| LongCollateralTotal::<Test>::insert(netuid, 5),
    ] {
        new_test_ext().execute_with(|| {
            let netuid = long_subnet();
            open_standard_long(alice(), netuid);
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
            settle_now(netuid);
            assert_ok!(Lending::do_try_state());
            tamper(netuid);
            assert!(Lending::do_try_state().is_err());
        });
    }
}

#[test]
fn long_invariant_14_the_collateral_total() {
    let message = "L14: LongCollateralTotal is not the sum of the longs' collateral";
    long_fails_with(
        |netuid| LongCollateralTotal::<Test>::mutate(netuid, |total| *total += 1),
        message,
    );
    long_fails_with(LongCollateralTotal::<Test>::remove, message);
    // A total of a subnet with no long.
    long_fails_with(
        |_| LongCollateralTotal::<Test>::insert(NetUid::from(40), 1),
        message,
    );
    long_fails_with(
        |netuid| corrupt_long(netuid, |pos| pos.collateral -= 1),
        message,
    );
}

#[test]
fn long_invariant_11_the_long_parameters() {
    assert_eq!(
        broken_long(|_| {
            LongParamsStore::<Test>::mutate(|params| {
                params.dump_cover_bps = u32::MAX;
                params.max_long_duration_blocks = 1;
                params.apr_bps = 5_000;
                params.rate_cap_bps = 1_000;
            });
        }),
        Ok(())
    );
    long_fails_with(
        |_| {
            LongParamsStore::<Test>::kill();
        },
        "L11: LongParams absent or undecodable",
    );
}

#[test]
fn followup_7_check_books_handles_pruned_zero_collateral_and_dt_rounding_slack() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));

        // Case 1: aggregate has a newer `last_update` (dt = 5) and 2 rao less mass due to
        // intermediate fixed-point truncation -> within dt-bounded slack, check_books passes.
        pallet_subtensor::DecayingHotkeyLock::<Test>::mutate(netuid, long_hotkey(), |agg| {
            let agg = agg.as_mut().unwrap();
            agg.last_update = agg.last_update.saturating_add(5);
            agg.locked_mass = AlphaBalance::from(u64::from(agg.locked_mass).saturating_sub(2));
        });
        System::set_block_number(System::block_number() + 5);
        assert_ok!(Lending::do_try_state());

        // Case 2: decaying collateral has rolled to zero while the hotkey aggregate was
        // already pruned to None -> check_books rolls collateral first and skips cleanly.
        pallet_subtensor::UnlockRate::<Test>::put(1);
        System::set_block_number(System::block_number() + 10_000_000);
        pallet_subtensor::DecayingHotkeyLock::<Test>::remove(netuid, long_hotkey());
        assert_ok!(Lending::do_try_state());
    });
}

#[test]
fn check_books_handles_decaying_dt0_drift_pruned_threshold_and_dissolving_perpetual_swap() {
    new_test_ext().execute_with(|| {
        let netuid = buy_long_subnet();
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        assert_ok!(open_buy_long(alice(), netuid, LIFT, LONG_COLLATERAL));

        // Scenario 1: Decaying buy-long with cumulative rounding drift at `dt == 0`
        // (aggregate and collateral share the same `last_update`, aggregate is 5 rao lower).
        let now = System::block_number() + 20;
        System::set_block_number(now);
        crate::BuyLongLockedCollateral::<Test>::mutate(netuid, alice(), |entry| {
            let (_, lock) = entry.as_mut().unwrap();
            lock.last_update = now;
        });
        pallet_subtensor::DecayingHotkeyLock::<Test>::mutate(netuid, long_hotkey(), |agg| {
            let agg = agg.as_mut().unwrap();
            agg.last_update = now;
            agg.locked_mass = AlphaBalance::from(u64::from(agg.locked_mass).saturating_sub(5));
        });
        assert_ok!(Lending::do_try_state());

        // Scenario 2: Decaying aggregate decayed from 101 -> 99 (< 100 rao) and was pruned
        // to `None`, while untouched buy-long collateral still reads 101 rao.
        crate::BuyLongLockedCollateral::<Test>::mutate(netuid, alice(), |entry| {
            let (_, lock) = entry.as_mut().unwrap();
            lock.locked_mass = AlphaBalance::from(101);
            lock.last_update = now;
        });
        pallet_subtensor::DecayingHotkeyLock::<Test>::remove(netuid, long_hotkey());
        assert_ok!(Lending::do_try_state());

        // Scenario 3: Dissolving-subnet perpetual buy-long coldkey swap passes `do_try_state()`
        // and preserves the perpetual aggregate bucket for Phase 2.1 `on_dissolve`.
        let sn2 = another_subnet(88);
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        give_stake(bob(), long_hotkey(), sn2, START_STAKE);
        assert_ok!(SubtensorModule::do_set_perpetual_lock(&bob(), sn2, true));
        assert_ok!(SubtensorModule::do_lock_stake(
            &bob(),
            sn2,
            &long_hotkey(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        begin_block_on(sn2);
        assert_ok!(open_buy_long(bob(), sn2, LIFT, LONG_COLLATERAL));
        assert_ok!(SubtensorModule::do_dissolve_network(sn2));
        let dest = U256::from(88_001);
        assert_ok!(SubtensorModule::do_swap_coldkey(&bob(), &dest));
        assert!(SubtensorModule::is_perpetual_lock(&dest, sn2));
        assert_ok!(Lending::do_try_state());
    });
}
