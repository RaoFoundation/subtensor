//! Invariant checks over storage (spec section 14).
//!
//! Storage can show the invariants that are statements about a state: 1, 2, 3, 8, 9, 10, 11
//! and 13. The others are statements about a transition (what one open, charge, close or
//! settlement changes: 4, 5, 6, 7, 12) or about another pallet's code (14), and storage keeps
//! no history to check them against; the tests assert them around every operation.
//!
//! The debt index is checked with the interest invariants: a subnet has an index exactly
//! while it has open shorts and its settlement has not started, and no position has accrued
//! past its subnet's sums.

use alloc::collections::BTreeMap;
use frame_support::ensure;
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::TryRuntimeError;
use subtensor_runtime_common::NetUid;

use crate::{
    Config, DebtIndexes, DissolvingSubnets, Due, Expiries, HolderPositions, LendingParamsStore,
    NextDue, Pallet, PendingLendingParams, Positions, ShortParamsStore, ShortProceedsTotal,
    SyntheticOutstanding, TotalPositions, WorkBudgetsStore, math::ACCRUAL_DEN,
};

impl<T: Config> Pallet<T> {
    /// Runs every invariant check.
    pub fn do_try_state() -> Result<(), TryRuntimeError> {
        Self::check_params()?;
        Self::check_books()?;
        Self::check_custody()?;
        Self::check_interest()?;
        Self::check_indexes()?;
        Self::check_dissolution()
    }

    /// Invariant 13: every live and pending parameter is within its bounds, and a pending
    /// group is not overdue: `on_initialize` applies it in its block, never before.
    fn check_params() -> Result<(), TryRuntimeError> {
        ensure!(
            ShortParamsStore::<T>::get().validate().is_ok(),
            "13: ShortParams out of bounds"
        );
        ensure!(
            LendingParamsStore::<T>::get().validate().is_ok(),
            "13: LendingParams out of bounds"
        );
        ensure!(
            WorkBudgetsStore::<T>::get().validate().is_ok(),
            "13: WorkBudgets out of bounds"
        );
        let budgets = Self::work_budgets();
        ensure!(
            budgets.max_charges_per_block >= 1
                && budgets.max_expiries_per_block >= 1
                && budgets.settlement_batch_size >= 1,
            "13: a work budget in force is zero"
        );
        if let Some((pending, apply_at)) = PendingLendingParams::<T>::get() {
            ensure!(
                pending.validate().is_ok(),
                "13: pending LendingParams out of bounds"
            );
            ensure!(
                apply_at > frame_system::Pallet::<T>::block_number(),
                "13: pending LendingParams is overdue"
            );
        }
        Ok(())
    }

    /// Invariants 1 and 2: per subnet, the sum of `q` over its open shorts is
    /// `SyntheticOutstanding` and the sum of their stored `P` is `ShortProceedsTotal`.
    fn check_books() -> Result<(), TryRuntimeError> {
        let mut minted = BTreeMap::<NetUid, u128>::new();
        let mut proceeds = BTreeMap::<NetUid, u128>::new();
        for (netuid, _, pos) in Positions::<T>::iter() {
            let q = minted.entry(netuid).or_default();
            *q = q.saturating_add(u128::from(pos.q));
            let p = proceeds.entry(netuid).or_default();
            *p = p.saturating_add(u128::from(pos.proceeds));
        }
        let stored_minted: BTreeMap<NetUid, u128> = SyntheticOutstanding::<T>::iter()
            .map(|(netuid, total)| (netuid, u128::from(total)))
            .collect();
        let stored_proceeds: BTreeMap<NetUid, u128> = ShortProceedsTotal::<T>::iter()
            .map(|(netuid, total)| (netuid, u128::from(total)))
            .collect();
        for netuid in minted.keys().chain(stored_minted.keys()) {
            ensure!(
                minted.get(netuid).copied().unwrap_or(0)
                    == stored_minted.get(netuid).copied().unwrap_or(0),
                "1: SyntheticOutstanding is not the sum of the shorts' q"
            );
        }
        for netuid in proceeds.keys().chain(stored_proceeds.keys()) {
            ensure!(
                proceeds.get(netuid).copied().unwrap_or(0)
                    == stored_proceeds.get(netuid).copied().unwrap_or(0),
                "2: ShortProceedsTotal is not the sum of the shorts' proceeds"
            );
        }
        Ok(())
    }

    /// Invariant 3: the custody of each position holds its `C + P`. Anyone can send TAO to a
    /// custody account, so a surplus is not a fault here: it goes back to the holder when the
    /// position ends. The tests assert the equality after every operation.
    fn check_custody() -> Result<(), TryRuntimeError> {
        for (netuid, who, pos) in Positions::<T>::iter() {
            let books = pos
                .collateral
                .checked_add(pos.proceeds)
                .ok_or("3: collateral + proceeds overflows")?;
            let custody = Self::custody_of(&who, netuid, pos.opened_at);
            ensure!(
                Self::balance(&custody) >= books,
                "3: custody holds less than collateral + proceeds"
            );
        }
        Ok(())
    }

    /// Invariants 8 and 9: no stored position has a collateral of zero with interest due (the
    /// scheduled charge that leaves one so defaults it, and no other operation does), and the
    /// rate of every position at the spot price satisfies `apr <= base <= rate <= cap`. The
    /// carried remainder of an accrual is below one rao.
    ///
    /// The debt index: a subnet has one exactly while it has open shorts and no settlement
    /// record, it is not ahead of the chain, and every position's sums are within the sums
    /// it accrues to next (the index, or the settlement record's).
    fn check_interest() -> Result<(), TryRuntimeError> {
        let lending = LendingParamsStore::<T>::get();
        let now = frame_system::Pallet::<T>::block_number();
        for (netuid, index) in DebtIndexes::<T>::iter() {
            ensure!(
                SyntheticOutstanding::<T>::get(netuid) > 0,
                "debt index of a subnet with no open short"
            );
            ensure!(
                !DissolvingSubnets::<T>::contains_key(netuid),
                "debt index of a subnet whose settlement has started"
            );
            ensure!(index.at <= now, "debt index ahead of the chain");
        }
        for (netuid, _) in SyntheticOutstanding::<T>::iter() {
            ensure!(
                DebtIndexes::<T>::contains_key(netuid)
                    != DissolvingSubnets::<T>::contains_key(netuid),
                "a subnet with open shorts has no debt sums, or two"
            );
        }
        for (netuid, _, pos) in Positions::<T>::iter() {
            let sums = DebtIndexes::<T>::get(netuid)
                .map(|index| index.sums)
                .or_else(|| DissolvingSubnets::<T>::get(netuid).map(|record| record.sums))
                .ok_or("a position has no debt sums to accrue to")?;
            ensure!(
                sums.covers(&pos.accrual.seen),
                "a position has accrued past its subnet's debt sums"
            );
            ensure!(
                !(pos.collateral == 0 && pos.accrual.due > 0),
                "8: a position has no collateral and interest due"
            );
            ensure!(
                pos.accrual.remainder < ACCRUAL_DEN,
                "9: accrual remainder is a rao or more"
            );
            let base = Self::base_rate_bps(netuid, &lending);
            let rate = pos.rate_bps(Self::spot_price(netuid), base, lending.rate_cap_bps);
            ensure!(
                lending.apr_bps <= base && base <= rate && rate <= lending.rate_cap_bps,
                "9: apr <= base <= rate <= cap does not hold"
            );
        }
        Ok(())
    }

    /// Invariant 10, the part storage can show, and the schedule: every open short of a live
    /// subnet is in the expiry index at its opening block, so the walk reaches every overdue
    /// short, and has exactly one scheduled charge, at its `charge_at`, not before `NextDue`.
    /// A short of a subnet being dissolved may have lost either entry: the dissolution
    /// settles it. No entry of either index is stale, and `HolderPositions` and
    /// `TotalPositions` list exactly the open shorts.
    fn check_indexes() -> Result<(), TryRuntimeError> {
        let next = NextDue::<T>::get();
        for (at, (netuid, who), ()) in Due::<T>::iter() {
            let pos = Positions::<T>::get(netuid, &who).ok_or("Due entry without a position")?;
            ensure!(
                pos.charge_at == at,
                "Due entry is not at the position's charge block"
            );
            ensure!(
                next.is_some_and(|next| next <= at),
                "Due entry before NextDue"
            );
        }
        for (opened, netuid, who) in Expiries::<T>::iter_keys() {
            let pos =
                Positions::<T>::get(netuid, &who).ok_or("10: expiry entry without a position")?;
            ensure!(
                Self::block_key(pos.opened_at) == opened,
                "10: expiry entry is not at the position's opening block"
            );
        }
        let mut open = 0u32;
        for (netuid, who, pos) in Positions::<T>::iter() {
            open = open.saturating_add(1);
            ensure!(
                HolderPositions::<T>::get(&who).contains(&netuid),
                "HolderPositions misses an open position"
            );
            if Self::is_dissolving(netuid) {
                continue;
            }
            ensure!(
                Due::<T>::contains_key(pos.charge_at, (netuid, who.clone())),
                "position without a scheduled charge"
            );
            ensure!(
                Expiries::<T>::contains_key((Self::block_key(pos.opened_at), netuid, who)),
                "10: position missing from the expiry index"
            );
        }
        let mut listed = 0u32;
        for (who, held) in HolderPositions::<T>::iter() {
            ensure!(!held.is_empty(), "HolderPositions stores an empty list");
            for (index, netuid) in held.iter().enumerate() {
                ensure!(
                    Positions::<T>::contains_key(netuid, &who),
                    "HolderPositions lists a position that is not open"
                );
                ensure!(
                    !held
                        .iter()
                        .skip(index.saturating_add(1))
                        .any(|other| other == netuid),
                    "HolderPositions lists a subnet twice"
                );
                listed = listed.saturating_add(1);
            }
        }
        ensure!(
            listed == open,
            "HolderPositions does not list every open position once"
        );
        ensure!(
            TotalPositions::<T>::get() == open,
            "TotalPositions is not the number of open positions"
        );
        Ok(())
    }

    /// Invariant 11, the part storage can show: a settlement record belongs to a subnet that
    /// is being dissolved, and once the settlement is done the subnet has no short left, so
    /// none can be settled a second time.
    fn check_dissolution() -> Result<(), TryRuntimeError> {
        for (netuid, record) in DissolvingSubnets::<T>::iter() {
            ensure!(
                Self::is_dissolving(netuid),
                "11: settlement record of a subnet that is not being dissolved"
            );
            if record.done {
                ensure!(
                    Positions::<T>::iter_key_prefix(netuid).next().is_none(),
                    "11: a short is left after the settlement"
                );
                ensure!(
                    SyntheticOutstanding::<T>::get(netuid) == 0
                        && ShortProceedsTotal::<T>::get(netuid) == 0,
                    "11: a book is not empty after the settlement"
                );
            }
        }
        Ok(())
    }

    /// The open shorts of `netuid` with their holders, for the tests' book checks.
    #[must_use]
    pub fn shorts_of_subnet(
        netuid: NetUid,
    ) -> alloc::vec::Vec<(T::AccountId, crate::types::Position<BlockNumberFor<T>>)> {
        Positions::<T>::iter_prefix(netuid).collect()
    }
}
