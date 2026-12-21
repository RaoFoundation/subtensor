//! What `pallet_subtensor` asks of lending (`pallet_subtensor::LendingInterface`): the re-key
//! of positions at a coldkey swap, the settlement of a dissolved subnet's positions, and
//! seeding dissolve-settle averages when a subnet starts trading.

use alloc::collections::BTreeMap;
use frame_support::{pallet_prelude::Weight, traits::Get};
use pallet_subtensor::{DestinationHoldsLendingPositions, LendingInterface};
use subtensor_runtime_common::NetUid;

use crate::{
    BuyLongLockedCollateral, BuyLongPositions, ColdkeyRootStakeLockedTotal, Config, Event,
    HolderHotkeyUseCount, HolderPositions, LongPositions, Pallet, Positions, RootStakeLockedTotal,
    WeightInfo, types::Side,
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
                    Self::dec_holder_hotkey_use(old, &pos.hotkey);
                    Self::inc_holder_hotkey_use(new, &pos.hotkey);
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
                    Self::dec_holder_hotkey_use(old, &pos.hotkey);
                    Self::inc_holder_hotkey_use(new, &pos.hotkey);
                    BuyLongPositions::<T>::insert(netuid, new, pos);
                    if let Some(locked) = BuyLongLockedCollateral::<T>::take(netuid, old) {
                        BuyLongLockedCollateral::<T>::insert(netuid, new, locked);
                    }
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
        Ok(Self::rekey_weight(moved).saturating_add(Self::rekey_collateral_weight(moved)))
    }

    /// The destination-check formula was generated with the old 32-entry holder list. Increase
    /// its proof to FRAME's current storage bound. Reconciliation reads that list after re-keying,
    /// so its second read adds only the proof beyond the re-key's destination-list read.
    /// No generated execution-time formula is extrapolated beyond its measured range.
    fn coldkey_swap_proof_correction() -> u64 {
        use frame_support::{StorageHasher as _, traits::StorageInfoTrait as _};

        let current_holder_proof = u64::from(
            HolderPositions::<T>::storage_info()
                .first()
                .and_then(|info| info.max_size)
                .unwrap_or(u32::MAX),
        );
        let old_holder_proof = u64::try_from(
            frame_support::Blake2_128Concat::max_len::<T::AccountId>()
                .saturating_add(4usize.saturating_mul(32).saturating_add(2)),
        )
        .unwrap_or(u64::MAX);
        current_holder_proof.saturating_sub(old_holder_proof)
    }

    fn holder_positions_proof() -> u64 {
        use frame_support::traits::StorageInfoTrait as _;

        HolderPositions::<T>::storage_info()
            .first()
            .and_then(|info| info.max_size)
            .map_or(u64::MAX, |size| {
                // FRAME's generated MaxEncodedLen envelope adds 2475 bytes of trie overhead.
                u64::from(size).saturating_add(2475)
            })
    }

    /// Reconciliation reads each side-table entry and, for a locked buy-long, its position
    /// and the source/destination conviction models. The side row, two aggregate buckets,
    /// and the locking-coldkey index can each be written. These are DB bounds on new work,
    /// not invented benchmark measurements.
    fn reconciliation_weight(positions: u32) -> Weight {
        T::DbWeight::get()
            .reads_writes(
                u64::from(positions).saturating_mul(9).saturating_add(1),
                u64::from(positions).saturating_mul(5),
            )
            .saturating_add(Weight::from_parts(
                0,
                Self::holder_positions_proof()
                    .saturating_add(Self::locked_collateral_proof())
                    .saturating_add(
                        Self::migrated_lock_proof()
                            .saturating_add(Self::buy_long_proof())
                            .saturating_add(Self::decay_policy_proof())
                            .saturating_mul(u64::from(positions)),
                    ),
            ))
    }

    /// The measured weight of the re-key of `moved` positions. Its optional locked-collateral
    /// row is accounted separately because it is also needed for the real execution result.
    /// The generated formulas were measured through 32.
    fn rekey_weight(moved: u32) -> Weight {
        <T as Config>::WeightInfo::rekey_positions(moved)
            .max(<T as Config>::WeightInfo::rekey_long_positions(moved))
    }

    fn locked_collateral_proof() -> u64 {
        use codec::MaxEncodedLen as _;
        use frame_support::StorageHasher as _;

        u64::try_from(
            frame_support::Identity::max_len::<NetUid>()
                .saturating_add(frame_support::Blake2_128Concat::max_len::<T::AccountId>())
                .saturating_add(
                    <(T::AccountId, pallet_subtensor::staking::lock::LockState)>::max_encoded_len(),
                )
                .saturating_add(2475),
        )
        .unwrap_or(u64::MAX)
    }

    fn migrated_lock_proof() -> u64 {
        use codec::MaxEncodedLen as _;
        use frame_support::StorageHasher as _;

        u64::try_from(
            frame_support::Blake2_128Concat::max_len::<T::AccountId>()
                .saturating_mul(2)
                .saturating_add(frame_support::Identity::max_len::<NetUid>())
                .saturating_add(pallet_subtensor::staking::lock::LockState::max_encoded_len())
                .saturating_add(2475),
        )
        .unwrap_or(u64::MAX)
    }

    fn buy_long_proof() -> u64 {
        use frame_support::{StorageHasher as _, traits::StorageInfoTrait as _};

        BuyLongPositions::<T>::storage_info()
            .first()
            .and_then(|info| info.max_size)
            .map_or(u64::MAX, |size| {
                u64::from(size)
                    .saturating_add(
                        u64::try_from(frame_support::Identity::max_len::<NetUid>().saturating_add(
                            frame_support::Blake2_128Concat::max_len::<T::AccountId>(),
                        ))
                        .unwrap_or(u64::MAX),
                    )
                    .saturating_add(2475)
            })
    }

    fn decay_policy_proof() -> u64 {
        use codec::MaxEncodedLen as _;
        use frame_support::StorageHasher as _;

        let account_key = frame_support::Blake2_128Concat::max_len::<T::AccountId>();
        let netuid_key = frame_support::Identity::max_len::<NetUid>();
        u64::try_from(
            // UnlockRate, MaturityRate, SubnetOwnerHotkey, and DecayingLock.
            2usize
                .saturating_mul(u64::max_encoded_len().saturating_add(2475))
                .saturating_add(
                    netuid_key
                        .saturating_add(T::AccountId::max_encoded_len())
                        .saturating_add(2475),
                )
                .saturating_add(
                    account_key
                        .saturating_add(netuid_key)
                        .saturating_add(bool::max_encoded_len())
                        .saturating_add(2475),
                ),
        )
        .unwrap_or(u64::MAX)
    }

    fn root_hotkey_swap_weight_for_shorts(shorts: u64) -> Weight {
        use codec::MaxEncodedLen as _;
        use frame_support::StorageHasher as _;
        let account_key = frame_support::Blake2_128Concat::max_len::<T::AccountId>();
        let netuid_key = frame_support::Identity::max_len::<NetUid>();
        let root_pair_proof = u64::try_from(
            account_key
                .saturating_mul(2)
                .saturating_add(u64::max_encoded_len())
                .saturating_add(2475),
        )
        .unwrap_or(u64::MAX);
        let collateral_proof = u64::try_from(
            netuid_key
                .saturating_add(account_key)
                .saturating_add(crate::types::ShortRootLock::<T::AccountId>::max_encoded_len())
                .saturating_add(2475),
        )
        .unwrap_or(u64::MAX);
        T::DbWeight::get()
            .reads_writes(shorts.saturating_add(4), shorts.saturating_add(2))
            .saturating_add(Weight::from_parts(
                0,
                Self::holder_positions_proof()
                    .saturating_add(root_pair_proof)
                    .saturating_add(collateral_proof.saturating_mul(shorts)),
            ))
    }

    /// Weight of the optional collateral row moved with each of `positions` buy-longs.
    fn rekey_collateral_weight(positions: u32) -> Weight {
        T::DbWeight::get()
            .reads_writes(u64::from(positions).saturating_mul(2), u64::from(positions))
            .saturating_add(Weight::from_parts(
                0,
                Self::locked_collateral_proof().saturating_mul(u64::from(positions)),
            ))
    }
}

impl<T: Config> LendingInterface<T::AccountId> for Pallet<T> {
    /// A destination that holds any open lending position is refused, whatever the source
    /// holds. A swap of a coldkey to itself moves nothing and is admitted.
    fn coldkey_swap_destination_ok(old: &T::AccountId, new: &T::AccountId) -> bool {
        old == new || HolderPositions::<T>::decode_len(new).unwrap_or(0) == 0
    }

    /// Both holders' position lists. Reconciliation is charged by the actual source count.
    fn coldkey_swap_admission_weight() -> Weight {
        <T as Config>::WeightInfo::coldkey_swap_destination_ok()
            .saturating_add(Weight::from_parts(0, Self::coldkey_swap_proof_correction()))
    }

    fn on_coldkey_swap(
        old: &T::AccountId,
        new: &T::AccountId,
    ) -> Result<Weight, DestinationHoldsLendingPositions> {
        Self::rekey_positions(old, new)
    }

    fn on_coldkey_locks_migrated(
        old: &T::AccountId,
        new: &T::AccountId,
        policies: &BTreeMap<NetUid, (bool, bool)>,
    ) {
        for (side, netuid) in HolderPositions::<T>::get(new) {
            if side != Side::BuyLong {
                continue;
            }
            if Self::is_dissolving(netuid) {
                if let Some((source, lock)) = BuyLongLockedCollateral::<T>::get(netuid, new) {
                    pallet_subtensor::Pallet::<T>::add_locking_coldkey(&source, netuid, new);
                    if !pallet_subtensor::Lock::<T>::contains_key((old, netuid, &source)) {
                        pallet_subtensor::Pallet::<T>::maybe_remove_locking_coldkey(
                            &source, netuid, old,
                        );
                    }
                    // Preserve or re-bucket the aggregate policy so Phase 2.1 `on_dissolve`
                    // debits the same aggregate bucket that holds this buy-long's mass.
                    let source_perpetual =
                        pallet_subtensor::Pallet::<T>::is_perpetual_lock(old, netuid);
                    let dest_explicit = pallet_subtensor::DecayingLock::<T>::get(new, netuid);
                    if dest_explicit.is_none() && source_perpetual {
                        pallet_subtensor::DecayingLock::<T>::insert(new, netuid, false);
                    } else if dest_explicit.is_some_and(|decaying| decaying == source_perpetual) {
                        let dest_perpetual =
                            pallet_subtensor::Pallet::<T>::is_perpetual_lock(new, netuid);
                        let moved = pallet_subtensor::Pallet::<T>::lending_lock_after_migration(
                            new,
                            netuid,
                            &source,
                            &source,
                            &lock,
                            None,
                            Some(source_perpetual),
                            Some(dest_perpetual),
                            Some(source_perpetual),
                            true,
                        );
                        if let Some(moved) = moved {
                            BuyLongLockedCollateral::<T>::insert(netuid, new, (source, moved));
                        } else {
                            Self::remove_buy_long_locked_collateral(netuid, new, &source);
                        }
                    }
                }
                continue;
            }
            let Some((source, lock)) = BuyLongLockedCollateral::<T>::take(netuid, new) else {
                continue;
            };
            let Some(pos) = BuyLongPositions::<T>::get(netuid, new) else {
                BuyLongLockedCollateral::<T>::insert(netuid, new, (source, lock));
                continue;
            };
            pallet_subtensor::Pallet::<T>::add_locking_coldkey(&pos.hotkey, netuid, new);
            pallet_subtensor::Pallet::<T>::maybe_remove_locking_coldkey(&source, netuid, old);
            let moved = pallet_subtensor::Pallet::<T>::lending_lock_after_migration(
                new,
                netuid,
                &source,
                &pos.hotkey,
                &lock,
                None,
                Some(policies.get(&netuid).is_some_and(|policy| policy.0)),
                Some(policies.get(&netuid).is_some_and(|policy| policy.1)),
                Some(policies.get(&netuid).is_some_and(|policy| policy.0)),
                true,
            );
            if let Some(moved) = moved {
                BuyLongLockedCollateral::<T>::insert(netuid, new, (pos.hotkey.clone(), moved));
            }
        }
    }

    /// Fit the largest whole-position re-key into the caller's ref-time budget, capped at the
    /// range of the existing measurements. The whole call separately checks its proof envelope;
    /// otherwise the fixed proof reserve would reduce the measured-position cap to zero in mocks
    /// with a small block-proof budget.
    fn coldkey_swap_weight(budget: Weight) -> Weight {
        let empty = Self::coldkey_swap_actual_weight(0);
        if empty.ref_time() > budget.ref_time() {
            // An empty residual budget cannot erase the measured-position cap: the whole call
            // still checks its total ref-time and proof envelope before any mutation.
            return Self::coldkey_swap_actual_weight(
                T::MaxPositionsPerHolder::get().min(crate::MAX_COLDKEY_SWAP_REKEY_POSITIONS),
            );
        }
        let mut low = 0;
        let mut high = T::MaxPositionsPerHolder::get().min(crate::MAX_COLDKEY_SWAP_REKEY_POSITIONS);
        while low < high {
            let middle = low.saturating_add(high).saturating_add(1) / 2;
            if Self::coldkey_swap_actual_weight(middle).ref_time() <= budget.ref_time() {
                low = middle;
            } else {
                high = middle.saturating_sub(1);
            }
        }
        Self::coldkey_swap_actual_weight(low)
    }

    fn coldkey_swap_source_weight() -> Weight {
        T::DbWeight::get().reads(1)
    }

    fn coldkey_swap_actual_weight(positions: u32) -> Weight {
        Self::coldkey_swap_admission_weight()
            .saturating_add(Self::coldkey_swap_source_weight())
            .saturating_add(Self::reconciliation_weight(positions))
            .saturating_add(if positions == 0 {
                Weight::zero()
            } else {
                Self::rekey_weight(positions)
                    .saturating_add(Self::rekey_collateral_weight(positions))
            })
    }

    fn coldkey_swap_positions(old: &T::AccountId, new: &T::AccountId) -> u32 {
        if old == new {
            0
        } else {
            HolderPositions::<T>::decode_len(old).unwrap_or(0) as u32
        }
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

    /// O(1) lookup of whether any live position of `coldkey` references `hotkey`.
    fn uses_staking_hotkey(coldkey: &T::AccountId, hotkey: &T::AccountId) -> bool {
        HolderHotkeyUseCount::<T>::get(coldkey, hotkey) > 0
    }

    fn has_non_moving_hotkey_use(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        moving_netuid: Option<NetUid>,
    ) -> bool {
        let total = HolderHotkeyUseCount::<T>::get(coldkey, hotkey);
        if total == 0 {
            return false;
        }
        match moving_netuid {
            Some(netuid) if !netuid.is_root() => {
                // On a non-root single-subnet swap, only a locked buy-long on `netuid`
                // moves to `new_hotkey`. Any long, unlocked buy-long, other-subnet
                // buy-long, or root-collateral short remains on `hotkey`.
                let moving = u32::from(
                    BuyLongLockedCollateral::<T>::get(netuid, coldkey)
                        .is_some_and(|(source, _)| source == *hotkey),
                );
                total > moving
            }
            Some(_) => {
                // Root-only swap moves root-collateral shorts; any long or buy-long stays.
                if RootStakeLockedTotal::<T>::get(coldkey, hotkey) == 0 {
                    return true;
                }
                let moving_shorts = HolderPositions::<T>::get(coldkey)
                    .into_iter()
                    .filter(|(side, n)| {
                        *side == Side::Short
                            && crate::ShortRootCollateral::<T>::get(*n, coldkey)
                                .is_some_and(|lock| lock.hotkey == *hotkey)
                    })
                    .count() as u32;
                total > moving_shorts
            }
            None => {
                // All-subnet swap moves root-collateral shorts and locked buy-longs, but
                // never moves `LongPositions` or unlocked `BuyLongPositions`.
                HolderPositions::<T>::get(coldkey)
                    .into_iter()
                    .any(|(side, n)| match side {
                        Side::Short => false,
                        Side::Long => LongPositions::<T>::get(n, coldkey)
                            .is_some_and(|pos| pos.hotkey == *hotkey),
                        Side::BuyLong => {
                            BuyLongPositions::<T>::get(n, coldkey)
                                .is_some_and(|pos| pos.hotkey == *hotkey)
                                && (Self::is_dissolving(n)
                                    || BuyLongLockedCollateral::<T>::get(n, coldkey)
                                        .is_none_or(|(source, _)| source != *hotkey))
                        }
                    })
            }
        }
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

    /// O(1) lookup of total root stake locked across all hotkeys for `coldkey`.
    fn total_root_stake_locked(coldkey: &T::AccountId) -> u64 {
        ColdkeyRootStakeLockedTotal::<T>::get(coldkey)
    }

    fn lock_move_weight_bound() -> Weight {
        T::DbWeight::get()
            .reads_writes(9, 5)
            .saturating_add(Weight::from_parts(
                0,
                Self::buy_long_proof()
                    .saturating_mul(2)
                    .saturating_add(Self::locked_collateral_proof().saturating_mul(2))
                    .saturating_add(Self::migrated_lock_proof())
                    .saturating_add(Self::decay_policy_proof()),
            ))
    }

    /// DB reads, writes, and proof consumed by moving a conviction lock's buy-long state.
    /// Short-root collateral is deliberately not part of this callback: moving a lock does
    /// not move the root stake under a short.
    fn lock_move_weight(coldkey: &T::AccountId, netuid: NetUid) -> Weight {
        let has_position = BuyLongPositions::<T>::contains_key(netuid, coldkey);
        let locked = BuyLongLockedCollateral::<T>::contains_key(netuid, coldkey);
        T::DbWeight::get()
            .reads_writes(
                2u64.saturating_add(if locked { 7 } else { 0 }),
                if locked { 5 } else { u64::from(has_position) },
            )
            .saturating_add(Weight::from_parts(
                0,
                Self::buy_long_proof().saturating_mul(2),
            ))
            .saturating_add(if locked {
                Weight::from_parts(
                    0,
                    Self::locked_collateral_proof()
                        .saturating_mul(2)
                        .saturating_add(Self::migrated_lock_proof())
                        .saturating_add(Self::decay_policy_proof()),
                )
            } else {
                Weight::zero()
            })
    }

    /// Move every short's root collateral after a root stake move. Reads the root pair and
    /// the bounded holder list, then updates each of the wallet's actual short positions.
    /// The root pair can be absent when the wallet has no shorts, but the reads still occur.
    fn move_side_buy_long_lock(
        coldkey: &T::AccountId,
        netuid: NetUid,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        preserve_conviction: bool,
    ) -> bool {
        let Some((source, lock)) = BuyLongLockedCollateral::<T>::take(netuid, coldkey) else {
            return false;
        };
        if source != *old_hotkey {
            BuyLongLockedCollateral::<T>::insert(netuid, coldkey, (source, lock));
            return false;
        }
        if let Some(mut pos) = BuyLongPositions::<T>::get(netuid, coldkey)
            && pos.hotkey == *old_hotkey
        {
            pos.hotkey = new_hotkey.clone();
            BuyLongPositions::<T>::insert(netuid, coldkey, pos);
            Self::move_holder_hotkey_use(coldkey, old_hotkey, new_hotkey);
            if old_hotkey != new_hotkey {
                pallet_subtensor::StakingHotkeys::<T>::mutate(coldkey, |hotkeys| {
                    if !hotkeys.contains(new_hotkey) {
                        hotkeys.push(new_hotkey.clone());
                    }
                });
                pallet_subtensor::Pallet::<T>::lending_release_staking_hotkey(coldkey, old_hotkey);
            }
        }
        let moved = pallet_subtensor::Pallet::<T>::lending_lock_after_migration(
            coldkey,
            netuid,
            old_hotkey,
            new_hotkey,
            &lock,
            None,
            None,
            Some(pallet_subtensor::Pallet::<T>::is_perpetual_lock(
                coldkey, netuid,
            )),
            None,
            preserve_conviction,
        );
        let survived = moved.is_some();
        if let Some(moved) = moved {
            BuyLongLockedCollateral::<T>::insert(netuid, coldkey, (new_hotkey.clone(), moved));
        }
        survived
    }

    fn buy_long_uses_hotkey(coldkey: &T::AccountId, netuid: NetUid, hotkey: &T::AccountId) -> bool {
        BuyLongPositions::<T>::get(netuid, coldkey).is_some_and(|pos| pos.hotkey == *hotkey)
    }

    fn on_lock_policy_change(coldkey: &T::AccountId, netuid: NetUid, hotkey: &T::AccountId) {
        let Some((source, lock)) = BuyLongLockedCollateral::<T>::get(netuid, coldkey) else {
            return;
        };
        if source != *hotkey {
            return;
        }
        let rolled =
            pallet_subtensor::Pallet::<T>::lending_roll_lock(coldkey, netuid, hotkey, lock);
        if rolled.is_zero() {
            Self::remove_buy_long_locked_collateral(netuid, coldkey, &source);
        } else {
            BuyLongLockedCollateral::<T>::insert(netuid, coldkey, (source, rolled));
        }
    }

    fn on_source_lock_policy_change(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        source_owner_lock: bool,
    ) {
        let Some((source, lock)) = BuyLongLockedCollateral::<T>::get(netuid, coldkey) else {
            return;
        };
        if source != *hotkey {
            return;
        }
        let rolled = pallet_subtensor::Pallet::<T>::lending_roll_lock_with_owner_status(
            coldkey,
            netuid,
            lock,
            source_owner_lock,
        );
        if rolled.is_zero() {
            Self::remove_buy_long_locked_collateral(netuid, coldkey, &source);
        } else {
            BuyLongLockedCollateral::<T>::insert(netuid, coldkey, (source, rolled));
        }
    }

    fn root_hotkey_swap_weight(coldkey: &T::AccountId, old_hotkey: &T::AccountId) -> Weight {
        use codec::MaxEncodedLen as _;
        use frame_support::StorageHasher as _;
        let account_key = frame_support::Blake2_128Concat::max_len::<T::AccountId>();
        let root_pair_proof = u64::try_from(
            account_key
                .saturating_mul(2)
                .saturating_add(u64::max_encoded_len())
                .saturating_add(2475),
        )
        .unwrap_or(u64::MAX);
        // Short-circuit immediately when no root stake is locked on (coldkey, old_hotkey):
        // `swap_root_collateral_hotkey` does 1 read of `RootStakeLockedTotal` and returns.
        if RootStakeLockedTotal::<T>::get(coldkey, old_hotkey) == 0 {
            return T::DbWeight::get()
                .reads(1)
                .saturating_add(Weight::from_parts(0, root_pair_proof));
        }
        let held = HolderPositions::<T>::get(coldkey);
        let shorts = u64::try_from(held.iter().filter(|(side, _)| *side == Side::Short).count())
            .unwrap_or(u64::MAX);
        Self::root_hotkey_swap_weight_for_shorts(shorts)
    }

    fn root_hotkey_swap_bound() -> Weight {
        Self::root_hotkey_swap_weight_for_shorts(u64::from(T::MaxPositionsPerHolder::get()))
    }

    fn on_root_stake_hotkey_swap(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
    ) {
        Self::swap_root_collateral_hotkey(coldkey, old_hotkey, new_hotkey);
    }

    fn on_lock_move(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: NetUid,
    ) {
        if let Some(mut pos) = BuyLongPositions::<T>::get(netuid, coldkey)
            && pos.hotkey == *old_hotkey
        {
            pos.hotkey = new_hotkey.clone();
            BuyLongPositions::<T>::insert(netuid, coldkey, pos);
            Self::move_holder_hotkey_use(coldkey, old_hotkey, new_hotkey);
            if old_hotkey != new_hotkey {
                // Release `old_hotkey` first when no stake or remaining lending position
                // keeps it, so adding `new_hotkey` does not grow `StakingHotkeys` for
                // buy-long-only holders at the hotkey limit or with growth-rejection set.
                pallet_subtensor::Pallet::<T>::lending_release_staking_hotkey(coldkey, old_hotkey);
                pallet_subtensor::StakingHotkeys::<T>::mutate(coldkey, |hotkeys| {
                    if !hotkeys.contains(new_hotkey) {
                        hotkeys.push(new_hotkey.clone());
                    }
                });
            }
        }
        if let Some((source, lock)) = BuyLongLockedCollateral::<T>::get(netuid, coldkey)
            && source == *old_hotkey
        {
            // A whole-hotkey aggregate migration carries this contribution. Advance its
            // timestamp before an owner-policy change can re-roll old history. Explicit
            // lock moves use `move_side_buy_long_lock` instead.
            let rolled =
                pallet_subtensor::Pallet::<T>::lending_roll_lock(coldkey, netuid, old_hotkey, lock);
            if rolled.is_zero() {
                Self::remove_buy_long_locked_collateral(netuid, coldkey, &source);
            } else {
                let dest_rolled = pallet_subtensor::Pallet::<T>::lending_roll_lock(
                    coldkey, netuid, new_hotkey, rolled,
                );
                BuyLongLockedCollateral::<T>::insert(
                    netuid,
                    coldkey,
                    (new_hotkey.clone(), dest_rolled),
                );
            }
        }
    }

    fn on_lock_change(coldkey: &T::AccountId, netuid: NetUid, hotkey: &T::AccountId) {
        let Some((source, lock)) = BuyLongLockedCollateral::<T>::get(netuid, coldkey) else {
            return;
        };
        if source != *hotkey {
            return;
        }
        let lock = pallet_subtensor::Pallet::<T>::lending_roll_lock(coldkey, netuid, hotkey, lock);
        if lock.is_zero() {
            Self::remove_buy_long_locked_collateral(netuid, coldkey, &source);
        } else {
            BuyLongLockedCollateral::<T>::insert(netuid, coldkey, (source, lock));
        }
    }

    fn buy_long_lock_hotkey(coldkey: &T::AccountId, netuid: NetUid) -> Option<T::AccountId> {
        BuyLongLockedCollateral::<T>::get(netuid, coldkey).map(|(hotkey, _)| hotkey)
    }

    fn buy_long_lock_netuids(coldkey: &T::AccountId) -> alloc::collections::BTreeSet<NetUid> {
        HolderPositions::<T>::get(coldkey)
            .into_iter()
            .filter(|(side, _)| *side == Side::BuyLong)
            .filter_map(|(_, netuid)| {
                BuyLongLockedCollateral::<T>::contains_key(netuid, coldkey).then_some(netuid)
            })
            .collect()
    }

    fn rolled_buy_long_lock(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
    ) -> pallet_subtensor::staking::lock::LockState {
        BuyLongLockedCollateral::<T>::get(netuid, coldkey).map_or_else(
            || pallet_subtensor::staking::lock::LockState {
                locked_mass: 0u64.into(),
                conviction: substrate_fixed::types::U64F64::from_num(0),
                last_update: 0,
            },
            |(_, lock)| {
                pallet_subtensor::Pallet::<T>::lending_roll_lock(coldkey, netuid, hotkey, lock)
            },
        )
    }

    fn on_perpetual_lock_change(
        coldkey: &T::AccountId,
        netuid: NetUid,
        _old_perpetual: bool,
        _new_perpetual: bool,
    ) -> Option<(T::AccountId, pallet_subtensor::staking::lock::LockState)> {
        let (source, lock) = BuyLongLockedCollateral::<T>::get(netuid, coldkey)?;
        let rolled = pallet_subtensor::Pallet::<T>::lending_rebucket_buy_long_lock(
            coldkey, netuid, &source, lock,
        );
        if rolled.is_zero() {
            Self::remove_buy_long_locked_collateral(netuid, coldkey, &source);
            None
        } else {
            BuyLongLockedCollateral::<T>::insert(netuid, coldkey, (source.clone(), rolled.clone()));
            Some((source, rolled))
        }
    }
}
