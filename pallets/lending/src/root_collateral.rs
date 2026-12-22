//! Root stake as the collateral of a short (`open_short_with_root_stake`).
//!
//! The collateral `C` of such a short is not TAO in custody: it is `C` of the holder's root
//! stake on one hotkey, locked in place ([`ShortRootCollateral`]). The stake stays staked
//! and keeps earning root dividends; dividends above the lock are free. The unstake, move,
//! transfer and lock guards of `pallet_subtensor` read the per-`(coldkey, hotkey)` sum of
//! the locks ([`RootStakeLockedTotal`]) through `LendingInterface`, as they read miner
//! collateral, so the locked part cannot leave the position. Custody holds `P + L` alone.
//!
//! Interest is drawn from the locked stake and burned, one for one (root alpha is TAO).
//! An end moves into custody only the part of the lock its payment needs and releases the
//! rest as free stake. A default moves all of it. A coldkey swap re-keys the lock with the
//! short, and a hotkey swap that moves the stake moves the lock with it.
//!
//! The lock is `C`: every operation keeps `locked == pos.collateral`. If the stake under a
//! lock ever falls below it, the lock is written down to the stake and `C` with it, as a
//! custody that lost dust is written down ([`Pallet::follow_custody`]). The row is removed
//! when the lock reaches zero; a short with `C = 0` holds the same `P + L` in custody
//! either way.

use frame_support::{dispatch::DispatchResult, ensure, weights::Weight};
use frame_system::pallet_prelude::BlockNumberFor;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use crate::{
    ColdkeyRootStakeLockedTotal, Config, Error, Event, HolderPositions, Pallet,
    RootStakeLockedTotal, ShortRootCollateral,
    types::{Position, ShortRootLock, Side},
};

type Subtensor<T> = pallet_subtensor::Pallet<T>;

impl<T: Config> Pallet<T> {
    /// The root-stake lock of the short of `who` on `netuid`, if it has one.
    #[must_use]
    pub fn root_lock(netuid: NetUid, who: &T::AccountId) -> Option<ShortRootLock<T::AccountId>> {
        ShortRootCollateral::<T>::get(netuid, who)
    }

    /// Whether the collateral of the short of `who` on `netuid` is locked root stake.
    #[must_use]
    pub fn is_root_backed(netuid: NetUid, who: &T::AccountId) -> bool {
        ShortRootCollateral::<T>::contains_key(netuid, who)
    }

    /// Locks `amount` of the root stake of `who` on `hotkey` as the collateral of its new
    /// short on `netuid`. Caller must already have run
    /// [`pallet_subtensor::Pallet::lending_ensure_root_stake_covers`] (once, before commit)
    /// so the stake covers `amount`; this path does not walk the coldkey's staking-hotkey
    /// list again.
    pub(crate) fn lock_root_collateral(
        netuid: NetUid,
        who: &T::AccountId,
        hotkey: &T::AccountId,
        amount: u64,
    ) -> DispatchResult {
        let total = RootStakeLockedTotal::<T>::get(who, hotkey)
            .checked_add(amount)
            .ok_or(Error::<T>::Overflow)?;
        ensure!(
            !ShortRootCollateral::<T>::contains_key(netuid, who),
            Error::<T>::PositionExists
        );
        RootStakeLockedTotal::<T>::insert(who, hotkey, total);
        ColdkeyRootStakeLockedTotal::<T>::mutate(who, |sum| {
            *sum = sum.saturating_add(amount);
        });
        ShortRootCollateral::<T>::insert(
            netuid,
            who,
            ShortRootLock {
                hotkey: hotkey.clone(),
                locked: amount,
            },
        );
        Self::inc_holder_hotkey_use(who, hotkey);
        Self::deposit_event(Event::ShortRootCollateralLocked {
            who: who.clone(),
            netuid,
            hotkey: hotkey.clone(),
            locked: amount,
        });
        Ok(())
    }

    /// Takes `by` out of `(who, hotkey)` in [`RootStakeLockedTotal`] and
    /// [`ColdkeyRootStakeLockedTotal`].
    fn lower_root_total(who: &T::AccountId, hotkey: &T::AccountId, by: u64) {
        if by == 0 {
            return;
        }
        RootStakeLockedTotal::<T>::mutate_exists(who, hotkey, |total| {
            let left = total.unwrap_or(0).saturating_sub(by);
            *total = (left > 0).then_some(left);
        });
        ColdkeyRootStakeLockedTotal::<T>::mutate_exists(who, |total| {
            let left = total.unwrap_or(0).saturating_sub(by);
            *total = (left > 0).then_some(left);
        });
    }

    /// Lowers the lock of the short of `who` on `netuid` by `by` and stores it, or removes
    /// it when nothing is left locked. A removed lock no longer keeps its hotkey on the
    /// holder's list of staking hotkeys.
    fn lower_root_lock(
        netuid: NetUid,
        who: &T::AccountId,
        lock: &mut ShortRootLock<T::AccountId>,
        by: u64,
    ) {
        let by = by.min(lock.locked);
        lock.locked = lock.locked.saturating_sub(by);
        Self::lower_root_total(who, &lock.hotkey, by);
        if lock.locked == 0 {
            ShortRootCollateral::<T>::remove(netuid, who);
            Self::dec_holder_hotkey_use(who, &lock.hotkey);
            Subtensor::<T>::lending_release_staking_hotkey(who, &lock.hotkey);
        } else {
            ShortRootCollateral::<T>::insert(netuid, who, lock.clone());
        }
    }

    /// Writes the lock of the short of `who` on `netuid` down to the stake that backs it,
    /// then sets the short's `C` to the lock. Stake under a lock cannot leave by a holder's
    /// operation; if it is short anyway, the locks of the pair together exceed the pair's
    /// stake and this short absorbs the shortfall. A short with no lock is left alone.
    pub(crate) fn follow_root_stake(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &mut Position<BlockNumberFor<T>>,
    ) {
        let Some(mut lock) = Self::root_lock(netuid, who) else {
            return;
        };
        let stake = Subtensor::<T>::get_stake_for_hotkey_and_coldkey_on_subnet(
            &lock.hotkey,
            who,
            NetUid::ROOT,
        )
        .to_u64();
        let shortfall = RootStakeLockedTotal::<T>::get(who, &lock.hotkey).saturating_sub(stake);
        if shortfall > 0 {
            Self::lower_root_lock(netuid, who, &mut lock, shortfall);
        }
        pos.collateral = lock.locked;
    }

    /// Pays `amount` rao of interest of the short of `who` on `netuid`, which
    /// [`Position::accrue_to`] has already taken out of `C`, by drawing it from the locked
    /// root stake and burning it. What the stake cannot pay goes back to `accrual.due`, and
    /// `C` follows the lock. Returns `(burned, flush_weight)`. It cannot fail.
    pub(crate) fn burn_root_interest(
        netuid: NetUid,
        who: &T::AccountId,
        pos: &mut Position<BlockNumberFor<T>>,
        amount: u64,
    ) -> (u64, Weight) {
        let Some(mut lock) = Self::root_lock(netuid, who) else {
            return (0, Weight::zero());
        };
        let (drawn, flush_weight) = Subtensor::<T>::lending_draw_root_stake_for_burn(
            who,
            &lock.hotkey,
            AlphaBalance::from(amount.min(lock.locked)),
        );
        let drawn = drawn.to_u64();
        Self::lower_root_lock(netuid, who, &mut lock, drawn);
        Self::deposit_drawn(netuid, who, &lock.hotkey, drawn);
        pos.accrual.due = pos.accrual.due.saturating_add(amount.saturating_sub(drawn));
        Self::follow_root_stake(netuid, who, pos);
        if !Self::is_root_backed(netuid, who) {
            pos.collateral = 0;
        }
        (drawn, flush_weight)
    }

    /// Moves up to `amount` rao of the locked root stake of the short of `who` on `netuid`
    /// into `custody`, for an end that pays from custody. The lock falls by what moved; the
    /// caller's books count that TAO in custody from here. Returns `(moved, flush_weight)`.
    /// It cannot fail.
    pub(crate) fn materialize_root_collateral(
        netuid: NetUid,
        who: &T::AccountId,
        custody: &T::AccountId,
        amount: u64,
    ) -> (u64, Weight) {
        let Some(mut lock) = Self::root_lock(netuid, who) else {
            return (0, Weight::zero());
        };
        let amount = amount.min(lock.locked);
        if amount == 0 {
            return (0, Weight::zero());
        }
        let (drawn, flush_weight) = Subtensor::<T>::lending_draw_root_stake_to_account(
            who,
            &lock.hotkey,
            custody,
            AlphaBalance::from(amount),
        );
        let drawn = drawn.to_u64();
        Self::lower_root_lock(netuid, who, &mut lock, drawn);
        Self::deposit_drawn(netuid, who, &lock.hotkey, drawn);
        (drawn, flush_weight)
    }

    /// Removes the lock of a short that ended: what is still locked becomes free stake of
    /// the holder again. A short with no lock is left alone.
    pub(crate) fn release_root_collateral(netuid: NetUid, who: &T::AccountId) {
        let Some(lock) = ShortRootCollateral::<T>::take(netuid, who) else {
            return;
        };
        Self::lower_root_total(who, &lock.hotkey, lock.locked);
        Self::dec_holder_hotkey_use(who, &lock.hotkey);
        Subtensor::<T>::lending_release_staking_hotkey(who, &lock.hotkey);
        if lock.locked > 0 {
            Self::deposit_event(Event::ShortRootCollateralReleased {
                who: who.clone(),
                netuid,
                hotkey: lock.hotkey,
                released: lock.locked,
            });
        }
    }

    /// Moves the lock of the short on `netuid` from `old` to `new` at a coldkey swap. The
    /// swap moves the stake under it to `new` on the same hotkey.
    pub(crate) fn rekey_root_collateral(netuid: NetUid, old: &T::AccountId, new: &T::AccountId) {
        let Some(lock) = ShortRootCollateral::<T>::take(netuid, old) else {
            return;
        };
        Self::lower_root_total(old, &lock.hotkey, lock.locked);
        Self::dec_holder_hotkey_use(old, &lock.hotkey);
        RootStakeLockedTotal::<T>::mutate(new, &lock.hotkey, |total| {
            *total = total.saturating_add(lock.locked);
        });
        ColdkeyRootStakeLockedTotal::<T>::mutate(new, |total| {
            *total = total.saturating_add(lock.locked);
        });
        Self::inc_holder_hotkey_use(new, &lock.hotkey);
        ShortRootCollateral::<T>::insert(netuid, new, lock);
    }

    /// Moves every lock of `coldkey` on `old_hotkey` to `new_hotkey`: a hotkey swap moved
    /// the root stake under them. One read when `coldkey` locks nothing on `old_hotkey`.
    pub(crate) fn swap_root_collateral_hotkey(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
    ) {
        if old_hotkey == new_hotkey {
            return;
        }
        let moved = RootStakeLockedTotal::<T>::take(coldkey, old_hotkey);
        if moved == 0 {
            return;
        }
        RootStakeLockedTotal::<T>::mutate(coldkey, new_hotkey, |total| {
            *total = total.saturating_add(moved);
        });
        for (side, netuid) in HolderPositions::<T>::get(coldkey) {
            if side != Side::Short {
                continue;
            }
            let mut moved_hotkey = false;
            ShortRootCollateral::<T>::mutate(netuid, coldkey, |lock| {
                if let Some(lock) = lock
                    && lock.hotkey == *old_hotkey
                {
                    lock.hotkey = new_hotkey.clone();
                    moved_hotkey = true;
                }
            });
            if moved_hotkey {
                Self::move_holder_hotkey_use(coldkey, old_hotkey, new_hotkey);
            }
        }
    }

    fn deposit_drawn(netuid: NetUid, who: &T::AccountId, hotkey: &T::AccountId, drawn: u64) {
        if drawn > 0 {
            Self::deposit_event(Event::ShortRootCollateralDrawn {
                who: who.clone(),
                netuid,
                hotkey: hotkey.clone(),
                drawn,
            });
        }
    }
}
