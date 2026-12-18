//! What `pallet_subtensor` asks of lending (`pallet_subtensor::LendingInterface`): the re-key
//! of positions at a coldkey swap, the settlement of a dissolved subnet's positions, and
//! seeding dissolve-settle averages when a subnet starts trading.

use alloc::collections::BTreeMap;
use frame_support::{pallet_prelude::Weight, traits::Get};
use pallet_subtensor::{DestinationHoldsLendingPositions, LendingInterface};
use subtensor_runtime_common::NetUid;

use crate::{
    BuyLongPositions, Config, Event, HolderPositions, LongPositions, Pallet, Positions,
    RootStakeLockedTotal, ShortRootCollateral, WeightInfo, types::Side,
};

impl<T: Config> Pallet<T> {
    /// The re-key of [`LendingInterface::on_coldkey_swap`]: every position of `old`, short or
    /// long, moves to `new`, with its scheduled charge and its expiry entry. The TAO of a
    /// short moves from the custody account derived from `old` to the one derived from
    /// `new`, so a short's custody is always the account its own key derives. A long locks
    /// no TAO: its alpha is its books and moves with them; collateral that goes back to
    /// stake later goes to the stake of `new` on the long's hotkey.
    ///
    /// If `new` holds any open position, nothing moves and the result is `Err`: the swap
    /// that called this stops and reverts. Otherwise there is no failure path: every step
    /// is a storage move decided from values already read, or a custody operation that
    /// cannot fail. A swap of a coldkey to itself moves nothing.
    ///
    /// Returns the weight of moving the positions it found (`Self::rekey_weight`); a swap
    /// that moves nothing is charged the measured admission check, which reads the same two
    /// lists.
    pub(crate) fn rekey_positions(
        old: &T::AccountId,
        new: &T::AccountId,
    ) -> Result<Weight, DestinationHoldsLendingPositions> {
        let nothing_moved = <T as Config>::WeightInfo::coldkey_swap_destination_ok();
        if old == new {
            return Ok(nothing_moved);
        }
        if HolderPositions::<T>::decode_len(new).unwrap_or(0) != 0 {
            return Err(DestinationHoldsLendingPositions);
        }
        let held = HolderPositions::<T>::get(old);
        if held.is_empty() {
            return Ok(nothing_moved);
        }
        let moved = u32::try_from(held.len()).unwrap_or(u32::MAX);
        for (side, netuid) in held.iter().copied() {
            let (charge_by, opened_at) = match side {
                Side::Short => {
                    let Some(mut pos) = Positions::<T>::take(netuid, old) else {
                        continue;
                    };
                    let from = Self::custody_of(old, netuid, pos.opened_at);
                    let to = Self::custody_of(new, netuid, pos.opened_at);
                    Self::sweep(&from, &to);
                    // The swap moves the root stake under a lock to `new` on the same
                    // hotkey; the lock follows.
                    Self::rekey_root_collateral(netuid, old, new);
                    Self::write_down_books(netuid, new, &mut pos, &to);
                    Positions::<T>::insert(netuid, new, pos);
                    if let Some(opened) = crate::ShortFlowOpened::<T>::take(netuid, old) {
                        crate::ShortFlowOpened::<T>::insert(netuid, new, opened);
                    }
                    (pos.charge_by, pos.opened_at)
                }
                Side::Long => {
                    let Some(pos) = LongPositions::<T>::take(netuid, old) else {
                        continue;
                    };
                    let moved = (pos.charge_by, pos.opened_at);
                    if let Some(opened) = crate::LongFlowOpened::<T>::take(netuid, old) {
                        crate::LongFlowOpened::<T>::insert(netuid, new, opened);
                    }
                    LongPositions::<T>::insert(netuid, new, pos);
                    moved
                }
                Side::BuyLong => {
                    let Some(pos) = BuyLongPositions::<T>::take(netuid, old) else {
                        continue;
                    };
                    let moved = (pos.charge_by, pos.opened_at);
                    BuyLongPositions::<T>::insert(netuid, new, pos);
                    moved
                }
            };
            // The ticket of a position is a hash of its holder: each entry moves to the
            // place of the new holder in the same window.
            if Self::charge_is_scheduled(side, netuid, old, charge_by) {
                Self::unschedule_charge(side, netuid, old, charge_by);
                Self::schedule_charge(side, netuid, new, charge_by);
            }
            if Self::end_is_scheduled(side, netuid, old, opened_at) {
                Self::unschedule_end(side, netuid, old, opened_at);
                Self::schedule_end(side, netuid, new, opened_at);
            }
            Self::deposit_event(Event::PositionRekeyed {
                old: old.clone(),
                new: new.clone(),
                netuid,
            });
        }
        HolderPositions::<T>::remove(old);
        HolderPositions::<T>::insert(new, held);
        Ok(Self::rekey_weight(moved))
    }

    /// The weight of the re-key of `moved` positions: the measured weight of that many
    /// shorts or that many longs, whichever is larger, so it covers any mix of the two.
    fn rekey_weight(moved: u32) -> Weight {
        <T as Config>::WeightInfo::rekey_positions(moved)
            .max(<T as Config>::WeightInfo::rekey_long_positions(moved))
    }
}

impl<T: Config> LendingInterface<T::AccountId> for Pallet<T> {
    /// A destination that holds any open lending position is refused, whatever the source
    /// holds. A swap of a coldkey to itself moves nothing and is admitted.
    fn coldkey_swap_destination_ok(old: &T::AccountId, new: &T::AccountId) -> bool {
        old == new || HolderPositions::<T>::decode_len(new).unwrap_or(0) == 0
    }

    /// Both holders' position lists, as measured.
    fn coldkey_swap_admission_weight() -> Weight {
        <T as Config>::WeightInfo::coldkey_swap_destination_ok()
    }

    fn on_coldkey_swap(
        old: &T::AccountId,
        new: &T::AccountId,
    ) -> Result<Weight, DestinationHoldsLendingPositions> {
        Self::rekey_positions(old, new)
    }

    /// The admission check and the measured re-key of the most positions the old key can
    /// hold, `MaxPositionsPerHolder`, all of the side that costs more to move.
    fn coldkey_swap_weight() -> Weight {
        Self::coldkey_swap_admission_weight()
            .saturating_add(Self::rekey_weight(T::MaxPositionsPerHolder::get()))
    }

    fn on_dissolve(netuid: NetUid, counted_alpha: u128) -> (Weight, u128) {
        let done = Self::dissolve_positions(netuid, counted_alpha);
        (Self::dissolution_weight(&done), done.returned_alpha)
    }

    /// Seeds [`crate::ShortSettlePrice`] / [`crate::ShortSettleAlpha`] for the subnet that
    /// just finished `start_call`. Leaves an existing valid snapshot alone.
    fn on_trading_start(netuid: NetUid) -> Weight {
        let wrote = Self::seed_settle_averages(netuid);
        // Existence checks of both settle maps, SubnetAlphaIn, optional ShortSlowPrice /
        // SubnetMovingPrice / spot, and up to two writes.
        T::DbWeight::get().reads_writes(5, if wrote { 2 } else { 0 })
    }

    /// One read of the holder's list of positions, at most `MaxPositionsPerHolder`
    /// entries, and one read for each position on it. A holder with no position costs the
    /// one read.
    fn uses_staking_hotkey(coldkey: &T::AccountId, hotkey: &T::AccountId) -> bool {
        HolderPositions::<T>::get(coldkey)
            .into_iter()
            .any(|(side, netuid)| match side {
                Side::Short => ShortRootCollateral::<T>::get(netuid, coldkey)
                    .is_some_and(|lock| lock.hotkey == *hotkey),
                Side::Long => LongPositions::<T>::get(netuid, coldkey)
                    .is_some_and(|pos| pos.hotkey == *hotkey),
                Side::BuyLong => BuyLongPositions::<T>::get(netuid, coldkey)
                    .is_some_and(|pos| pos.hotkey == *hotkey),
            })
    }

    fn uses_staking_hotkey_weight() -> Weight {
        T::DbWeight::get().reads(u64::from(T::MaxPositionsPerHolder::get()).saturating_add(1))
    }

    fn alpha_held_per_subnet() -> (BTreeMap<NetUid, u128>, u64) {
        let mut held = BTreeMap::<NetUid, u128>::new();
        let mut reads = 2u64;
        for (netuid, _, pos) in LongPositions::<T>::iter().chain(BuyLongPositions::<T>::iter()) {
            reads = reads.saturating_add(1);
            let entry = held.entry(netuid).or_default();
            *entry = entry
                .saturating_add(u128::from(pos.collateral))
                .saturating_add(u128::from(pos.lifted_alpha));
        }
        (held, reads)
    }

    /// One read of [`RootStakeLockedTotal`].
    fn root_stake_locked(coldkey: &T::AccountId, hotkey: &T::AccountId) -> u64 {
        RootStakeLockedTotal::<T>::get(coldkey, hotkey)
    }

    /// The coldkey's entries of [`RootStakeLockedTotal`]: one per hotkey its shorts lock
    /// stake on, so at most `MaxPositionsPerHolder`.
    fn total_root_stake_locked(coldkey: &T::AccountId) -> u64 {
        RootStakeLockedTotal::<T>::iter_prefix_values(coldkey)
            .fold(0u64, |total, locked| total.saturating_add(locked))
    }

    fn on_hotkey_swap(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
    ) {
        Self::swap_root_collateral_hotkey(coldkey, old_hotkey, new_hotkey);
    }
}
