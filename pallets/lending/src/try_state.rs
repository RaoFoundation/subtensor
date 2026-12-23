//! Invariant checks over storage (`SPEC-v2.3.md` section 14 for shorts, `SPEC-longs.md`
//! section 16 for longs; a message that starts with `L` names an invariant of the longs).
//!
//! Storage can show the invariants that are statements about a state: of the shorts 1, 2, 3,
//! 8, 9, 10, 11 and 13; of the longs 1, 2, 8, 9, 10 and 11. The others are statements about
//! a transition (what one open, charge, close or settlement changes) or about another
//! pallet's code (the deregistration ranking), and storage keeps no history to check them
//! against; the tests assert them around every operation.
//!
//! The debt index is checked with the interest invariants: a subnet has an index exactly
//! while it has open positions and its settlement has not started, and no position has
//! accrued past its subnet's sums.

use alloc::collections::BTreeMap;
use frame_support::{ensure, traits::Get};
use frame_system::pallet_prelude::BlockNumberFor;
use sp_runtime::{SaturatedConversion, TryRuntimeError};
use subtensor_runtime_common::{AlphaBalance, NetUid};

use pallet_subtensor::SubnetAlphaOut;
use subtensor_runtime_common::Token;

use crate::{
    BlockStartPools, BuyLongLockedCollateral, BuyLongPositions, ColdkeyRootStakeLockedTotal,
    Config, DebtIndexes, HolderHotkeyUseCount, HolderPositions, LendingParamsStore,
    LongCollateralTotal, LongLiftTotal, LongParamsStore, LongPositions, MaxPositionsPerHolderStore,
    Pallet, Positions, RootStakeLockedTotal, Schedule, ScheduleTicket, ShortLiftTotal,
    ShortParamsStore, ShortProceedsTotal, ShortRootCollateral, ShortSettleAlpha, ShortSettlePrice,
    SyntheticOutstanding, TotalPositions,
    longs::LongOf,
    math::{ACCRUAL_DEN, RATE_DEN},
    schedule::Lane,
    types::Side,
};

impl<T: Config> Pallet<T> {
    /// Runs every invariant check.
    pub fn do_try_state() -> Result<(), TryRuntimeError> {
        Self::check_params()?;
        Self::check_books()?;
        Self::check_custody()?;
        Self::check_interest()?;
        Self::check_settle_averages()?;
        Self::check_live_subnets()?;
        Self::check_indexes()
    }

    /// No subnet returned by `get_all_subnet_netuids` (live `NetworksAdded` entries) may
    /// simultaneously be marked dissolving in `SubnetState`. `step_pools_and_averages`
    /// relies on this invariant to skip per-subnet `is_dissolving` reads.
    fn check_live_subnets() -> Result<(), TryRuntimeError> {
        for netuid in pallet_subtensor::Pallet::<T>::get_all_subnet_netuids() {
            ensure!(
                !Self::is_dissolving(netuid),
                "a live subnet in NetworksAdded is marked dissolving in SubnetState"
            );
        }
        Ok(())
    }

    /// Settle averages are a pair: a subnet has both maps or neither. Trading subnets that
    /// are not dissolving must hold both once the block hook or trading-start seed has run
    /// (positions imply trading, so any open book requires a snapshot).
    fn check_settle_averages() -> Result<(), TryRuntimeError> {
        for netuid in ShortSettlePrice::<T>::iter_keys() {
            ensure!(
                ShortSettleAlpha::<T>::contains_key(netuid),
                "settle: ShortSettlePrice without ShortSettleAlpha"
            );
            ensure!(!netuid.is_root(), "settle: root has a settle snapshot");
        }
        for netuid in ShortSettleAlpha::<T>::iter_keys() {
            ensure!(
                ShortSettlePrice::<T>::contains_key(netuid),
                "settle: ShortSettleAlpha without ShortSettlePrice"
            );
        }
        for netuid in SyntheticOutstanding::<T>::iter_keys().chain(LongLiftTotal::<T>::iter_keys())
        {
            if SyntheticOutstanding::<T>::get(netuid) == 0 && LongLiftTotal::<T>::get(netuid) == 0 {
                continue;
            }
            ensure!(
                ShortSettlePrice::<T>::contains_key(netuid)
                    && ShortSettleAlpha::<T>::contains_key(netuid),
                "settle: open positions without settle averages"
            );
        }
        Ok(())
    }

    /// Invariant 13: live parameter groups decode and `cover_bps` satisfies its solvency floor.
    fn check_params() -> Result<(), TryRuntimeError> {
        ensure!(
            ShortParamsStore::<T>::try_get()
                .is_ok_and(|p| p.cover_bps >= crate::params::MIN_SHORT_COVER_BPS),
            "13: ShortParams absent, undecodable, or cover_bps below minimum"
        );
        ensure!(
            LongParamsStore::<T>::try_get().is_ok(),
            "L11: LongParams absent or undecodable"
        );
        ensure!(
            LendingParamsStore::<T>::try_get().is_ok(),
            "13: LendingParams absent or undecodable"
        );
        ensure!(
            (1..=T::MaxPositionsPerHolder::get()).contains(&MaxPositionsPerHolderStore::<T>::get()),
            "the active position limit is outside its encoded bound"
        );
        Ok(())
    }

    /// Invariants 1 and 2: per subnet, the sum of `q` over its open shorts is
    /// `SyntheticOutstanding`, the sum of their stored `P` is `ShortProceedsTotal`, and the
    /// sum of their stored `L` is `ShortLiftTotal`, and the sum of their `opening_tao` (the
    /// protected principal the open-interest cap counts) is `ShortCapPrincipalTotal`.
    fn check_books() -> Result<(), TryRuntimeError> {
        let mut minted = BTreeMap::<NetUid, u128>::new();
        let mut proceeds = BTreeMap::<NetUid, u128>::new();
        let mut short_lifted = BTreeMap::<NetUid, u128>::new();
        let mut principal = BTreeMap::<NetUid, u128>::new();
        for (netuid, _, pos) in Positions::<T>::iter() {
            let b = principal.entry(netuid).or_default();
            *b = b.saturating_add(u128::from(pos.opening_tao()));
            let q = minted.entry(netuid).or_default();
            *q = q.saturating_add(u128::from(pos.q));
            let p = proceeds.entry(netuid).or_default();
            *p = p.saturating_add(u128::from(pos.proceeds));
            let l = short_lifted.entry(netuid).or_default();
            *l = l.saturating_add(u128::from(pos.lifted_tao));
            ensure!(
                pos.kind == crate::types::ShortKind::Lift || pos.lifted_tao == 0,
                "2: a minted short has lifted TAO"
            );
        }
        let stored_minted: BTreeMap<NetUid, u128> = SyntheticOutstanding::<T>::iter()
            .map(|(netuid, total)| (netuid, u128::from(total)))
            .collect();
        let stored_proceeds: BTreeMap<NetUid, u128> = ShortProceedsTotal::<T>::iter()
            .map(|(netuid, total)| (netuid, u128::from(total)))
            .collect();
        let stored_short_lifted: BTreeMap<NetUid, u128> = ShortLiftTotal::<T>::iter()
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
        for netuid in short_lifted.keys().chain(stored_short_lifted.keys()) {
            ensure!(
                short_lifted.get(netuid).copied().unwrap_or(0)
                    == stored_short_lifted.get(netuid).copied().unwrap_or(0),
                "2b: ShortLiftTotal is not the sum of the shorts' lifted TAO"
            );
        }
        let stored_principal: BTreeMap<NetUid, u128> = crate::ShortCapPrincipalTotal::<T>::iter()
            .map(|(netuid, total)| (netuid, u128::from(total)))
            .collect();
        for netuid in principal.keys().chain(stored_principal.keys()) {
            ensure!(
                principal.get(netuid).copied().unwrap_or(0)
                    == stored_principal.get(netuid).copied().unwrap_or(0),
                "2c: ShortCapPrincipalTotal is not the sum of the shorts' opening principal"
            );
        }
        // Invariant 1 of the longs: per subnet, the sum of `L` over its open longs is
        // `LongLiftTotal`.
        let mut lifted = BTreeMap::<NetUid, u128>::new();
        for (netuid, _, pos) in LongPositions::<T>::iter().chain(BuyLongPositions::<T>::iter()) {
            let total = lifted.entry(netuid).or_default();
            *total = total.saturating_add(u128::from(pos.lifted_tao));
        }
        let stored_lifted: BTreeMap<NetUid, u128> = LongLiftTotal::<T>::iter()
            .map(|(netuid, total)| (netuid, u128::from(total)))
            .collect();
        for netuid in lifted.keys().chain(stored_lifted.keys()) {
            ensure!(
                lifted.get(netuid).copied().unwrap_or(0)
                    == stored_lifted.get(netuid).copied().unwrap_or(0),
                "L1: LongLiftTotal is not the sum of the longs' lifted TAO"
            );
        }
        // Invariant 14 of the longs: per subnet, the sum of `A` over its open longs is
        // `LongCollateralTotal`.
        let mut locked = BTreeMap::<NetUid, u128>::new();
        for (netuid, _, pos) in LongPositions::<T>::iter().chain(BuyLongPositions::<T>::iter()) {
            let total = locked.entry(netuid).or_default();
            *total = total.saturating_add(u128::from(pos.collateral));
        }
        for (netuid, who, (source_hotkey, conviction_collateral)) in
            BuyLongLockedCollateral::<T>::iter()
        {
            let pos = BuyLongPositions::<T>::get(netuid, &who)
                .ok_or("buy-long locked collateral without an open position")?;
            ensure!(
                source_hotkey == pos.hotkey,
                "buy-long collateral has a stale source hotkey"
            );
            let locked_mass = conviction_collateral.locked_mass.to_u64();
            ensure!(
                !conviction_collateral.is_zero(),
                "empty buy-long lock record"
            );
            ensure!(
                locked_mass <= pos.collateral,
                "buy-long locked collateral exceeds its collateral"
            );
            let rolled_collateral = pallet_subtensor::Pallet::<T>::lending_roll_lock(
                &who,
                netuid,
                &pos.hotkey,
                conviction_collateral.clone(),
            );
            if !Self::is_dissolving(netuid) && !rolled_collateral.is_zero() {
                if pallet_subtensor::Pallet::<T>::is_perpetual_lock(&who, netuid) {
                    let aggregate = pallet_subtensor::HotkeyLock::<T>::get(netuid, &pos.hotkey)
                        .ok_or("buy-long collateral has no hotkey aggregate")?;
                    let rolled_aggregate = pallet_subtensor::Pallet::<T>::lending_roll_lock(
                        &who,
                        netuid,
                        &pos.hotkey,
                        aggregate,
                    );
                    ensure!(
                        rolled_collateral.locked_mass <= rolled_aggregate.locked_mass,
                        "buy-long collateral exceeds its hotkey aggregate"
                    );
                } else {
                    let now_u64: u64 = frame_system::Pallet::<T>::block_number().saturated_into();
                    let age = now_u64.saturating_sub(pos.opened_at.saturated_into::<u64>());
                    let prune_threshold =
                        pallet_subtensor::staking::lock::LOCK_STATE_ZERO_THRESHOLD;
                    if let Some(aggregate) =
                        pallet_subtensor::DecayingHotkeyLock::<T>::get(netuid, &pos.hotkey)
                    {
                        let rolled_aggregate = pallet_subtensor::Pallet::<T>::lending_roll_lock(
                            &who,
                            netuid,
                            &pos.hotkey,
                            aggregate.clone(),
                        );
                        let dt = aggregate
                            .last_update
                            .abs_diff(conviction_collateral.last_update);
                        // Decaying locks can accumulate up to ~1 rao/block of floor-rounding
                        // drift across intermediate aggregate touches even when `dt == 0`.
                        let drift_slack = dt.max(age).max(prune_threshold);
                        ensure!(
                            rolled_collateral.locked_mass
                                <= rolled_aggregate
                                    .locked_mass
                                    .saturating_add(AlphaBalance::from(drift_slack)),
                            "buy-long collateral exceeds its hotkey aggregate"
                        );
                    } else {
                        // DecayingHotkeyLock is pruned to `None` once its mass drops below
                        // `LOCK_STATE_ZERO_THRESHOLD` (100 rao), while an untouched buy-long
                        // lock may still roll slightly above 100 rao due to cumulative drift.
                        let max_pruned = prune_threshold.saturating_add(age.max(prune_threshold));
                        ensure!(
                            rolled_collateral.locked_mass.to_u64() <= max_pruned,
                            "buy-long collateral has no hotkey aggregate"
                        );
                    }
                }
            }
            let second = pallet_subtensor::Lock::<T>::iter_prefix((&who, netuid))
                .any(|(hotkey, _)| hotkey != pos.hotkey);
            ensure!(!second, "buy-long holder has two conviction-lock hotkeys");
            ensure!(
                pallet_subtensor::LockingColdkeys::<T>::contains_key((netuid, &pos.hotkey, &who)),
                "buy-long collateral is absent from the lock-migration index"
            );
        }
        let stored_locked: BTreeMap<NetUid, u128> = LongCollateralTotal::<T>::iter()
            .map(|(netuid, total)| (netuid, u128::from(total)))
            .collect();
        for netuid in locked.keys().chain(stored_locked.keys()) {
            ensure!(
                locked.get(netuid).copied().unwrap_or(0)
                    == stored_locked.get(netuid).copied().unwrap_or(0),
                "L14: LongCollateralTotal is not the sum of the longs' collateral"
            );
        }
        Ok(())
    }

    /// Invariant 3: the custody of each position holds its `C + P + L` (`L` is zero for a
    /// minted short; `C` is locked root stake, not custody, for a short opened with root
    /// stake). Anyone can send TAO to a custody account, so a surplus is not a fault
    /// here: it goes back to the holder when the position ends. The tests assert the
    /// equality after every operation.
    fn check_custody() -> Result<(), TryRuntimeError> {
        for (netuid, who, pos) in Positions::<T>::iter() {
            let root_backed = Self::is_root_backed(netuid, &who);
            let collateral = if root_backed { 0 } else { pos.collateral };
            let books = collateral
                .checked_add(pos.proceeds)
                .and_then(|books| books.checked_add(pos.lifted_tao))
                .ok_or("3: collateral + proceeds + lifted TAO overflows")?;
            let custody = Self::custody_of(&who, netuid, pos.opened_at);
            ensure!(
                Self::balance(&custody) >= books,
                "3: custody holds less than collateral + proceeds + lifted TAO"
            );
        }
        // A root-stake lock is the collateral of an open short: it is that short's `C`, it
        // is never empty, and the per-pair totals the unstake guards read are its sums.
        let mut locked = BTreeMap::<(T::AccountId, T::AccountId), u128>::new();
        let mut locked_by_coldkey = BTreeMap::<T::AccountId, u128>::new();
        let mut hotkey_uses = BTreeMap::<(T::AccountId, T::AccountId), u32>::new();
        for (netuid, who, lock) in ShortRootCollateral::<T>::iter() {
            let pos = Positions::<T>::get(netuid, &who)
                .ok_or("3r: a root-stake lock without an open short")?;
            ensure!(lock.locked > 0, "3r: an empty root-stake lock is stored");
            ensure!(
                lock.locked == pos.collateral,
                "3r: a root-stake lock is not its short's collateral"
            );
            let total = locked
                .entry((who.clone(), lock.hotkey.clone()))
                .or_default();
            *total = total.saturating_add(u128::from(lock.locked));
            let ck_total = locked_by_coldkey.entry(who.clone()).or_default();
            *ck_total = ck_total.saturating_add(u128::from(lock.locked));
            let uses = hotkey_uses.entry((who, lock.hotkey)).or_default();
            *uses = uses.saturating_add(1);
        }
        for (who, hotkey, total) in RootStakeLockedTotal::<T>::iter() {
            ensure!(
                locked.remove(&(who, hotkey)) == Some(u128::from(total)),
                "3r: RootStakeLockedTotal is not the sum of the root-stake locks"
            );
        }
        ensure!(
            locked.is_empty(),
            "3r: a root-stake lock is missing from RootStakeLockedTotal"
        );
        for (who, total) in ColdkeyRootStakeLockedTotal::<T>::iter() {
            ensure!(
                total > 0,
                "3r: a zero entry is stored in ColdkeyRootStakeLockedTotal"
            );
            ensure!(
                locked_by_coldkey.remove(&who) == Some(u128::from(total)),
                "3r: ColdkeyRootStakeLockedTotal is not the sum of the coldkey's root-stake locks"
            );
        }
        ensure!(
            locked_by_coldkey.is_empty(),
            "3r: a coldkey root-stake lock is missing from ColdkeyRootStakeLockedTotal"
        );
        for (_, who, pos) in LongPositions::<T>::iter().chain(BuyLongPositions::<T>::iter()) {
            let uses = hotkey_uses.entry((who, pos.hotkey)).or_default();
            *uses = uses.saturating_add(1);
        }
        for (who, hotkey, count) in HolderHotkeyUseCount::<T>::iter() {
            ensure!(
                count > 0,
                "3h: a zero entry is stored in HolderHotkeyUseCount"
            );
            ensure!(
                hotkey_uses.remove(&(who, hotkey)) == Some(count),
                "3h: HolderHotkeyUseCount does not match live positions referencing hotkey"
            );
        }
        ensure!(
            hotkey_uses.is_empty(),
            "3h: a live position hotkey reference is missing from HolderHotkeyUseCount"
        );
        // Invariant 2 of the longs: the alpha the longs of a subnet hold (collateral and
        // lifted alpha) is part of the subnet's alpha outside the pool. A long locks no TAO.
        let (held, _) =
            <Self as pallet_subtensor::LendingInterface<T::AccountId>>::alpha_held_per_subnet();
        for (netuid, alpha) in held {
            ensure!(
                alpha <= u128::from(SubnetAlphaOut::<T>::get(netuid).to_u64()),
                "L2: the longs hold more alpha than is outside the pool"
            );
        }
        Ok(())
    }

    /// Invariants 8 and 9: no stored position has a collateral of zero with interest due (the
    /// scheduled charge that leaves one so defaults it, and no other operation does), and the
    /// rate of every position at the spot price satisfies `apr <= base <= rate <= cap`. The
    /// carried remainder of an accrual is below one rao.
    ///
    /// The debt index: a subnet has one exactly while it has open positions, it is not
    /// ahead of the chain, and every position's sums are within the sums of the index.
    ///
    /// Invariant 8 of the longs: the rate of every long satisfies
    /// `apr <= base <= rate <= cap`. (Invariant 7 has no state to check: an accrual takes
    /// its interest from the collateral at once, and a stored long carries none.)
    fn check_interest() -> Result<(), TryRuntimeError> {
        let lending = LendingParamsStore::<T>::get();
        let now = frame_system::Pallet::<T>::block_number();
        for (netuid, index) in DebtIndexes::<T>::iter() {
            ensure!(
                SyntheticOutstanding::<T>::get(netuid) > 0 || LongLiftTotal::<T>::get(netuid) > 0,
                "debt index of a subnet with no open position"
            );
            ensure!(index.at <= now, "debt index ahead of the chain");
        }
        let with_positions =
            SyntheticOutstanding::<T>::iter_keys().chain(LongLiftTotal::<T>::iter_keys());
        for netuid in with_positions {
            ensure!(
                DebtIndexes::<T>::contains_key(netuid),
                "a subnet with open positions has no debt index"
            );
        }
        for (netuid, _, pos) in LongPositions::<T>::iter().chain(BuyLongPositions::<T>::iter()) {
            let rates = DebtIndexes::<T>::get(netuid)
                .map(|index| index.rates)
                .ok_or("a long has no rate sums to accrue to")?;
            ensure!(
                rates.covers(&pos.accrual.seen),
                "a long has accrued past its subnet's rate sums"
            );
            ensure!(
                pos.accrual.remainder < RATE_DEN,
                "L8: accrual remainder is a rao or more"
            );
            let long = crate::LongParamsStore::<T>::get();
            let base = Self::long_base_rate_bps(netuid);
            let rate = pos.rate_bps(
                Self::sale_value(netuid, pos.collateral),
                base,
                long.rate_cap_bps,
            );
            ensure!(
                base <= rate && rate <= long.rate_cap_bps,
                "L8: base <= rate <= cap does not hold"
            );
        }
        for (netuid, _, pos) in Positions::<T>::iter() {
            let sums = DebtIndexes::<T>::get(netuid)
                .map(|index| index.sums)
                .ok_or("a position has no debt sums to accrue to")?;
            ensure!(
                sums.covers(&pos.accrual.seen),
                "a position has accrued past its subnet's debt sums"
            );
            ensure!(
                !(pos.collateral == 0 && pos.accrual.due > 0),
                "8: no open position has no collateral and interest due"
            );
            ensure!(
                pos.accrual.remainder < ACCRUAL_DEN,
                "9: accrual remainder is a rao or more"
            );
            let short = ShortParamsStore::<T>::get();
            let base = Self::short_rate_bps(netuid, &lending, &short);
            let price = Self::short_interest_price(netuid);
            let rate = pos.rate_bps(base, lending.rate_cap_bps, price);
            // Shorts have no APR floor: base = min(y_measured, cap), then util-scaled.
            ensure!(
                base <= rate && rate <= lending.rate_cap_bps,
                "9: util-scaled short rate <= position rate <= cap does not hold"
            );
        }
        Ok(())
    }

    /// Invariant 10 of the shorts and 9 of the longs, the part storage can show, and the
    /// schedule: every open position of a live subnet has its end scheduled in the set of
    /// its opening block, so the hook ends every position that has reached its maximum
    /// duration, and has exactly one charge scheduled, in the window that ends at its
    /// `charge_by`. A position of a subnet being dissolved may have lost either entry: the
    /// dissolution settles it. No entry of the schedule is stale, each is at the place of
    /// its position's ticket, and `HolderPositions` and `TotalPositions` list exactly the
    /// open positions.
    fn check_indexes() -> Result<(), TryRuntimeError> {
        // The last block of the charge window and the opening block of an open position.
        let blocks = |side: Side, netuid: NetUid, who: &T::AccountId| match side {
            Side::Short => {
                Positions::<T>::get(netuid, who).map(|pos| (pos.charge_by, pos.opened_at))
            }
            Side::Long => {
                LongPositions::<T>::get(netuid, who).map(|pos| (pos.charge_by, pos.opened_at))
            }
            Side::BuyLong => {
                BuyLongPositions::<T>::get(netuid, who).map(|pos| (pos.charge_by, pos.opened_at))
            }
        };
        for (lane, window, place, (side, netuid, who)) in Schedule::<T>::iter_keys() {
            let (charge_by, opened_at) =
                blocks(side, netuid, &who).ok_or("10: schedule entry without a position")?;
            let window_num = u64::from_be_bytes(window);
            let expected: u64 = match lane {
                Lane::Charge => charge_by.saturated_into(),
                Lane::ShortEnd | Lane::LongEnd => Self::end_set(opened_at),
            };
            ensure!(
                lane == Lane::Charge || lane == Lane::end_of(side),
                "10: schedule entry in the lane of another side"
            );
            ensure!(
                window_num == expected,
                "10: schedule entry is not in the window of its position"
            );
            // Ticket includes the parent hash at schedule time, so it cannot be recomputed
            // here. The lookup must name this exact window and place.
            ensure!(
                ScheduleTicket::<T>::get((lane, side, netuid, &who)) == Some((window, place)),
                "10: schedule entry without a matching ticket lookup"
            );
        }
        for (lane, side, netuid, who) in ScheduleTicket::<T>::iter_keys() {
            let (window, place) = ScheduleTicket::<T>::get((lane, side, netuid, &who))
                .ok_or("10: ticket lookup vanished while iterating")?;
            ensure!(
                Schedule::<T>::contains_key((lane, window, place, (side, netuid, who.clone()))),
                "10: ticket lookup without a schedule entry"
            );
        }
        let shorts = Positions::<T>::iter()
            .map(|(netuid, who, pos)| (Side::Short, netuid, who, pos.charge_by, pos.opened_at));
        let longs = LongPositions::<T>::iter()
            .map(|(netuid, who, pos)| (Side::Long, netuid, who, pos.charge_by, pos.opened_at));
        let buy_longs = BuyLongPositions::<T>::iter()
            .map(|(netuid, who, pos)| (Side::BuyLong, netuid, who, pos.charge_by, pos.opened_at));
        let now = frame_system::Pallet::<T>::block_number();
        let mut open = 0u32;
        for (side, netuid, who, charge_by, opened_at) in shorts.chain(longs).chain(buy_longs) {
            open = open.saturating_add(1);
            ensure!(
                HolderPositions::<T>::get(&who).contains(&(side, netuid)),
                "HolderPositions misses an open position"
            );
            if Self::is_dissolving(netuid) {
                continue;
            }
            ensure!(
                Self::charge_is_scheduled(side, netuid, &who, charge_by),
                "position without a scheduled charge"
            );
            let indexed = Self::end_is_scheduled(side, netuid, &who, opened_at);
            // A long whose end was refused has left the schedule and is past its maximum
            // duration: its charges try its default again.
            let refused = side != Side::Short && Self::long_is_due(opened_at, now);
            ensure!(indexed || refused, "10: position with no scheduled end");
        }
        let mut listed = 0u32;
        for (who, held) in HolderPositions::<T>::iter() {
            ensure!(!held.is_empty(), "HolderPositions stores an empty list");
            for (index, (side, netuid)) in held.iter().enumerate() {
                ensure!(
                    blocks(*side, *netuid, &who).is_some(),
                    "HolderPositions lists a position that is not open"
                );
                ensure!(
                    !held
                        .iter()
                        .skip(index.saturating_add(1))
                        .any(|other| other == &(*side, *netuid)),
                    "HolderPositions lists a position twice"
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
        // The record of a pool at the start of a block is of this block or of an earlier
        // one.
        for (_, recorded) in BlockStartPools::<T>::iter() {
            ensure!(
                recorded.at <= now,
                "a block-start pool is ahead of the chain"
            );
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

    /// The open longs of `netuid` with their holders, for the tests' book checks.
    #[must_use]
    pub fn longs_of_subnet(netuid: NetUid) -> alloc::vec::Vec<(T::AccountId, LongOf<T>)> {
        LongPositions::<T>::iter_prefix(netuid).collect()
    }

    /// The open buying longs of `netuid` with their holders, for the tests' book checks.
    #[must_use]
    pub fn buy_longs_of_subnet(netuid: NetUid) -> alloc::vec::Vec<(T::AccountId, LongOf<T>)> {
        BuyLongPositions::<T>::iter_prefix(netuid).collect()
    }
}
