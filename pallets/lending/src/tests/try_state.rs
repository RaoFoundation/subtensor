//! The try-state checks catch each broken invariant (spec section 14).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{BoundedVec, assert_ok};
use sp_runtime::TryRuntimeError;
use subtensor_runtime_common::NetUid;

use super::{mock::*, setup::*};
use crate::{
    DebtIndexes, DissolvingSubnets, Due, Expiries, HolderPositions, LendingParamsStore, NextDue,
    PendingLendingParams, Positions, ShortParamsStore, ShortProceedsTotal, SyntheticOutstanding,
    TotalPositions, WorkBudgetsStore,
    math::ACCRUAL_DEN,
    params::{LendingParams, ShortParams, WorkBudgets},
    types::{DebtIndex, Settlement},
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
        "3: custody holds less than collateral + proceeds",
    );
    fails_with(
        |netuid| {
            Positions::<Test>::mutate(netuid, alice(), |pos| {
                pos.as_mut().unwrap().collateral = u64::MAX;
            });
        },
        "3: collateral + proceeds overflows",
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
        "8: a position has no collateral and interest due",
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
        "a subnet with open positions has no debt sums, or two",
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
                pos.as_mut().unwrap().accrual.seen = flat_sums(spot(netuid), 2_000, 1);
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
            Due::<Test>::remove(pos.charge_at, (Side::Short, netuid, alice()));
        },
        "position without a scheduled charge",
    );
    fails_with(
        |netuid| {
            let pos = position(alice(), netuid).unwrap();
            Expiries::<Test>::remove((Side::Short, pos.opened_at.to_be_bytes(), netuid, alice()));
        },
        "10: position missing from the expiry index",
    );
    fails_with(
        |netuid| Due::<Test>::insert(9_999, (Side::Short, netuid, carol()), ()),
        "Due entry without a position",
    );
    fails_with(
        |netuid| Due::<Test>::insert(9_999, (Side::Short, netuid, alice()), ()),
        "Due entry is not at the position's charge block",
    );
    fails_with(|_| NextDue::<Test>::put(5_000), "Due entry before NextDue");
    fails_with(|_| NextDue::<Test>::kill(), "Due entry before NextDue");
    fails_with(
        |netuid| Expiries::<Test>::insert((Side::Short, 7u64.to_be_bytes(), netuid, carol()), ()),
        "10: expiry entry without a position",
    );
    fails_with(
        |netuid| Expiries::<Test>::insert((Side::Short, 7u64.to_be_bytes(), netuid, alice()), ()),
        "10: expiry entry is not at the position's opening block",
    );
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
fn invariant_11_the_settlement_record() {
    // The first settlement step takes the subnet's debt index into its record.
    let start = |netuid: NetUid, done: bool| {
        let index = DebtIndexes::<Test>::take(netuid).unwrap();
        DissolvingSubnets::<Test>::insert(
            netuid,
            Settlement {
                price: Default::default(),
                at: 1u64,
                sums: index.sums,
                rates: index.rates,
                settled_tao: 0,
                pot_taken: 0,
                done,
            },
        );
    };
    fails_with(
        |netuid| start(netuid, false),
        "11: settlement record of a subnet that is not being dissolved",
    );
    fails_with(
        |netuid| {
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
            start(netuid, true);
        },
        "11: a short is left after the settlement",
    );
    // A record next to an index that still steps is a subnet with two sets of sums.
    fails_with(
        |netuid| {
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
            let sums = debt_sums(netuid);
            DissolvingSubnets::<Test>::insert(
                netuid,
                Settlement {
                    price: Default::default(),
                    at: 1u64,
                    sums,
                    rates: Default::default(),
                    settled_tao: 0,
                    pot_taken: 0,
                    done: false,
                },
            );
        },
        "debt index of a subnet whose settlement has started",
    );
    // While the settlement runs, open shorts of the subnet are as they should be.
    assert_eq!(
        broken(|netuid| {
            assert_ok!(SubtensorModule::do_dissolve_network(netuid));
            start(netuid, false);
        }),
        Ok(())
    );
}

#[test]
fn invariant_13_the_parameters() {
    fails_with(
        |_| {
            ShortParamsStore::<Test>::put(ShortParams {
                cover_bps: 9_999,
                ..ShortParams::default()
            });
        },
        "13: ShortParams out of bounds",
    );
    fails_with(
        |_| {
            LendingParamsStore::<Test>::put(LendingParams {
                rate_cap_bps: 1_999,
                ..LendingParams::default()
            });
        },
        "13: LendingParams out of bounds",
    );
    fails_with(
        |_| {
            WorkBudgetsStore::<Test>::put(WorkBudgets {
                settlement_batch_size: 0,
                ..WorkBudgets::default()
            });
        },
        "13: WorkBudgets out of bounds",
    );
    fails_with(
        |_| {
            PendingLendingParams::<Test>::put((
                LendingParams {
                    apr_bps: 0,
                    ..LendingParams::default()
                },
                100,
            ));
        },
        "13: pending LendingParams out of bounds",
    );
    // A pending group whose block has come was not applied.
    fails_with(
        |_| PendingLendingParams::<Test>::put((LendingParams::default(), 1)),
        "13: pending LendingParams is overdue",
    );
    assert_eq!(
        broken(|_| PendingLendingParams::<Test>::put((LendingParams::default(), 2))),
        Ok(())
    );
}
