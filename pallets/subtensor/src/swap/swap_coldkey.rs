use codec::{Decode, Encode, MaxEncodedLen};
use frame_support::pallet_prelude::{Blake2_128Concat, OptionQuery};
use frame_support::storage::{TransactionOutcome, with_transaction};
use frame_support::traits::Currency;
use frame_support::weights::Weight;

use super::*;
use crate::migrations::migrate_alpha_v2::retired::Alpha;
use crate::staking::stake_utils::HotkeyAlphaSharePoolDataOperations;
use crate::subnets::leasing::LeaseId;
use crate::weights::WeightInfo;
use share_pool::{SafeFloat, SharePoolDataOperations};
use sp_core::Get;
use sp_runtime::{Saturating, traits::Hash};
use sp_std::collections::btree_set::BTreeSet;
use subtensor_runtime_common::TaoBalance;

#[derive(Clone, Copy, Decode, Default, Encode, MaxEncodedLen)]
pub(crate) struct ColdkeySwapAnnouncementPolicy {
    pub import_source_policies: bool,
    preserve_destination_flags: bool,
    retain_lock_terms: bool,
}

// Marks announcements admitted under the current rules while leaving the
// published V2 snapshot and commitment format compatible with older clients.
#[frame_support::storage_alias]
type ColdkeySwapPolicySnapshotV492<T: Config> = StorageMap<
    Pallet<T>,
    Blake2_128Concat,
    <T as frame_system::Config>::AccountId,
    ColdkeySwapAnnouncementPolicy,
    OptionQuery,
>;

// Active only between withdrawal and settlement. A native extrinsic can
// dispatch an EVM call, so each fee handler has its own slot.
#[frame_support::storage_alias]
type ColdkeySwapFeeRefundTarget<T: Config> = StorageMap<
    Pallet<T>,
    Blake2_128Concat,
    bool,
    <T as frame_system::Config>::AccountId,
    OptionQuery,
>;

/// Stake work a coldkey swap moves: `StakingHotkeys` / basket-credit entries visited
/// (combined across source and destination), positions moved from the source,
/// destination lock rows scanned/purged, network-registration queue work (total entries
/// scanned plus owned rows rewritten), and gamma deposits moved from the source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColdkeySwapWork {
    pub hotkeys: u32,
    pub positions: u32,
    /// Lending positions re-keyed from the source. Independent of stake positions.
    pub lending_positions: u32,
    pub pending_registrations: u32,
    /// Destination `Lock` rows scanned at admission (and purged when exhausted
    /// during execute). Independent of source stake positions.
    pub dest_locks: u32,
    /// Total `NetworkRegistrationQueue` entries visited (not only owned rows).
    pub registration_queue_scan: u32,
    /// Gamma deposits moved from the source.
    pub gamma_deposits: u32,
    /// Gamma deposits the destination holds to merge with: none in a swap to the same coldkey.
    pub destination_gamma_deposits: u32,
    /// Destination holds TAO or a gamma balance: funds, not account state.
    pub destination_has_funds: bool,
    /// Destination has non-balance state that makes the swap a merge.
    pub destination_has_non_balance_policy_protection: bool,
    /// Destination presence prevents importing source policies.
    pub destination_rejects_unsolicited_policy_import: bool,
    /// Destination owns at least one active subnet.
    pub destination_owns_subnet: bool,
    /// DB reads performed by the fresh-destination lease scan.
    pub consent_lease_reads: u32,
    /// Subnets owned by `old_coldkey` whose per-owner rate limits are migrated.
    pub owned_subnets: u16,
}

/// How execution applies the destination state and the V2 announcement snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColdkeySwapPolicyImportMode {
    /// A direct swap checks the current destination. Balance protects reward
    /// preferences only, not the source's active lock terms.
    Direct,
    /// Check the current destination. Balance protects reward and lock preferences only.
    CurrentDestination,
    /// The destination already had presence at announcement; never import.
    Reject,
    /// TAO at announcement protects preferences, with separate active lock terms.
    RejectPreferencesOnly { retain_lock_terms: bool },
    /// A live reservation binds eligibility for retaining active lock terms.
    RejectWithReservation { retain_lock_terms: bool },
    /// Honor the lock admission for announcements made before the v492 rules.
    PreV492V2 {
        import_source_policies: bool,
        reservation_live: bool,
    },
    /// The original blank-destination reservation is still live, so ignore only
    /// unsolicited balance while enforcing every non-balance protection.
    IgnoreDestinationBalance,
}

impl ColdkeySwapPolicyImportMode {
    fn preserve_destination_flags(self, work: &ColdkeySwapWork) -> bool {
        matches!(self, Self::Reject | Self::RejectWithReservation { .. })
            || work.destination_has_non_balance_policy_protection
    }
}

impl<T: Config> Pallet<T> {
    /// Weight of a coldkey swap over `base` (the benchmarked fixed part): one `transfer_stake`
    /// per position moved plus the per-hotkey bookkeeping reads (watermark, unlock age,
    /// root stake) for every admitted hotkey in the combined source∪destination set.
    fn coldkey_swap_weight(base: Weight, work: ColdkeySwapWork, subnets: u16) -> Weight {
        let tracking = subnets != 0 && FlowStartBlock::<T>::exists();
        base.saturating_add(Self::hotkey_owner_policy_weight())
            // Flow collection checks on admission, execution and weight projection.
            .saturating_add(T::DbWeight::get().reads(4))
            // Successor checks, reversal preferences, consent lookup, lease probe, and lock consent.
            .saturating_add(T::DbWeight::get().reads_writes(22, 2))
            .saturating_add(
                <T as crate::pallet::Config>::WeightInfo::transfer_stake()
                    .saturating_mul(u64::from(work.positions)),
            )
            .saturating_add(T::DbWeight::get().reads(u64::from(work.hotkeys).saturating_mul(3)))
            // Live reservation check (maps + TTL) and dissolution snapshots at admission and execution.
            .saturating_add(T::DbWeight::get().reads(5))
            // Destination lock path per exhausted row (Skeptic fid:bcf7b5a5):
            // admission walk, execute re-check in `swap_coldkey_locks`, and purge
            // scan each read Lock + SubnetOwnerHotkey + DecayingLock (3×3); cleanup
            // then Lock+LockingColdkeys removes plus `reduce_aggregate_lock`
            // (`read_conviction_model_for_hotkey` ≈7 reads, up to 4 aggregate writes).
            .saturating_add(T::DbWeight::get().reads_writes(
                u64::from(work.dest_locks).saturating_mul(16),
                u64::from(work.dest_locks).saturating_mul(6),
            ))
            // Queue value read, per-entry visit cost, then get+insert per owned
            // pending registration and one queue rewrite.
            .saturating_add(
                T::DbWeight::get().reads(u64::from(work.registration_queue_scan).saturating_add(1)),
            )
            .saturating_add(T::DbWeight::get().reads_writes(
                u64::from(work.pending_registrations),
                u64::from(work.pending_registrations).saturating_add(1),
            ))
            // Per gamma deposit moved: its rewrite plus its share of both coldkeys' indexes.
            .saturating_add(
                T::DbWeight::get()
                    .reads_writes(2, 3)
                    .saturating_mul(u64::from(work.gamma_deposits)),
            )
            // Per subnet: admission gamma/owner scans, then balance merge and deposit index.
            .saturating_add(
                T::DbWeight::get()
                    // Flow presence at admission and execution.
                    .reads_writes(if tracking { 10 } else { 8 }, 2)
                    .saturating_mul(u64::from(subnets)),
            )
            // Fresh-destination lease scan reads when destination consent check runs.
            .saturating_add(T::DbWeight::get().reads(u64::from(work.consent_lease_reads)))
            // Per owned subnet: migrate `OWNER_SUBNET_RATE_LIMITS` cooldown stamps (up to 10r/10w).
            .saturating_add(
                T::DbWeight::get()
                    .reads_writes(10, 10)
                    .saturating_mul(u64::from(work.owned_subnets)),
            )
            // Only populated subnets require a full position transfer.
            .saturating_add(
                crate::weights::flow_exit(T::DbWeight::get()).saturating_mul(u64::from(
                    if tracking {
                        work.positions.min(u32::from(subnets))
                    } else {
                        0
                    },
                )),
            )
    }

    /// The largest swap one call admits, used as the pre-dispatch envelope. The subnet walk
    /// is paid out of it, so the declaration does not grow with the subnet count.
    fn coldkey_swap_max_work() -> ColdkeySwapWork {
        ColdkeySwapWork {
            hotkeys: crate::MAX_COLDKEY_SWAP_HOTKEYS,
            positions: crate::MAX_COLDKEY_SWAP_POSITIONS,
            lending_positions: 0,
            pending_registrations: crate::MAX_COLDKEY_SWAP_PENDING_REGISTRATIONS,
            dest_locks: crate::MAX_COLDKEY_SWAP_DEST_LOCKS,
            registration_queue_scan: crate::MAX_COLDKEY_SWAP_REGISTRATION_QUEUE_SCAN,
            gamma_deposits: crate::MAX_COLDKEY_SWAP_GAMMA_DEPOSITS,
            destination_gamma_deposits: crate::MAX_COLDKEY_SWAP_GAMMA_DEPOSITS,
            destination_has_funds: true,
            destination_has_non_balance_policy_protection: true,
            destination_rejects_unsolicited_policy_import: true,
            destination_owns_subnet: false,
            consent_lease_reads: 0,
            owned_subnets: 0,
        }
    }

    /// Weight of destination-authorized reservation release (dual-map cleanup).
    pub fn release_own_coldkey_swap_destination_reservation_weight() -> Weight {
        <T as crate::pallet::Config>::WeightInfo::release_own_coldkey_swap_destination_reservation()
    }

    /// Extra DB work clear/reset pay for releasing a destination reservation.
    pub fn coldkey_swap_reservation_release_weight() -> Weight {
        T::DbWeight::get()
            .reads(2)
            .saturating_add(T::DbWeight::get().writes(2))
    }

    /// Whether `announcer`'s reservation is still within its bounded lifetime.
    ///
    /// Live while the announcement exists and
    /// `now <= when + ColdkeySwapReannouncementDelay`. Past that window the
    /// destination can be claimed again (prevents indefinite squatting).
    fn coldkey_swap_reservation_is_live(announcer: &T::AccountId) -> bool {
        let Some((when, _)) = ColdkeySwapAnnouncements::<T>::get(announcer) else {
            return false;
        };
        let now = <frame_system::Pallet<T>>::block_number();
        let ttl = ColdkeySwapReannouncementDelay::<T>::get();
        now <= when.saturating_add(ttl)
    }

    /// Drop a stale or orphaned reservation on `dest`, returning whether a live
    /// reservation by someone other than `by` still blocks it.
    fn purge_stale_coldkey_swap_destination_reservation(
        dest: &T::AccountId,
        by: Option<&T::AccountId>,
    ) -> bool {
        let Some(announcer) = ColdkeySwapDestinationReservations::<T>::get(dest) else {
            return false;
        };
        if Self::coldkey_swap_reservation_is_live(&announcer) {
            return match by {
                None => true,
                Some(who) => *who != announcer,
            };
        }
        // Stale / orphaned: free both maps.
        ColdkeySwapDestinationReservations::<T>::remove(dest);
        if ColdkeySwapReservedDestination::<T>::get(&announcer).as_ref() == Some(dest) {
            ColdkeySwapReservedDestination::<T>::remove(&announcer);
        }
        false
    }

    /// Refuse if `account` is currently reserved as a coldkey-swap destination.
    ///
    /// Used by hotkey registration / ownership paths so a revealed announce dest
    /// cannot be claimed as a hotkey (via `create_account` or `swap_hotkey`),
    /// and by cross-coldkey stake transitions so third parties cannot grow the
    /// destination's associations / locks during the delay.
    pub fn ensure_account_not_reserved_as_coldkey_swap_destination(
        account: &T::AccountId,
    ) -> Result<(), Error<T>> {
        if Self::purge_stale_coldkey_swap_destination_reservation(account, None) {
            return Err(Error::<T>::ColdkeySwapDestinationReserved);
        }
        Ok(())
    }

    /// Refuse if `dest` is already reserved by a different announcer.
    pub(crate) fn ensure_coldkey_swap_destination_reservable(
        announcer: &T::AccountId,
        dest: &T::AccountId,
    ) -> Result<(), Error<T>> {
        if Self::purge_stale_coldkey_swap_destination_reservation(dest, Some(announcer)) {
            return Err(Error::<T>::ColdkeySwapDestinationReserved);
        }
        Ok(())
    }

    /// Drop the destination reservation held by `announcer`, if any.
    pub(crate) fn release_coldkey_swap_destination_reservation(announcer: &T::AccountId) {
        if let Some(dest) = ColdkeySwapReservedDestination::<T>::take(announcer)
            && ColdkeySwapDestinationReservations::<T>::get(&dest).as_ref() == Some(announcer)
        {
            ColdkeySwapDestinationReservations::<T>::remove(&dest);
        }
    }

    /// Destination-authorized release: the reserved account itself can free the
    /// reservation so exclusive holds cannot squat someone else's coldkey forever.
    pub fn do_release_own_coldkey_swap_destination_reservation(
        dest: &T::AccountId,
    ) -> Result<(), Error<T>> {
        let Some(announcer) = ColdkeySwapDestinationReservations::<T>::get(dest) else {
            return Err(Error::<T>::ColdkeySwapDestinationReservationNotFound);
        };
        // Only the reserved destination may authorize this release.
        ensure!(
            ColdkeySwapReservedDestination::<T>::get(&announcer).as_ref() == Some(dest),
            Error::<T>::ColdkeySwapDestinationReservationNotFound
        );
        Self::release_coldkey_swap_destination_reservation(&announcer);
        Ok(())
    }

    pub fn begin_coldkey_swap_fee_refund(payer: &T::AccountId, evm: bool) {
        ColdkeySwapFeeRefundTarget::<T>::insert(evm, payer);
    }

    pub fn take_coldkey_swap_fee_refund_target(evm: bool) -> Option<T::AccountId> {
        ColdkeySwapFeeRefundTarget::<T>::take(evm)
    }

    fn move_coldkey_swap_fee_refund(old_coldkey: &T::AccountId, new_coldkey: &T::AccountId) {
        for evm in [false, true] {
            ColdkeySwapFeeRefundTarget::<T>::mutate_exists(evm, |target| {
                if target.as_ref() == Some(old_coldkey) {
                    *target = Some(new_coldkey.clone());
                }
            });
        }
    }

    /// Weight budget left for lending after all non-lending work in a coldkey-swap call.
    fn coldkey_swap_lending_budget(base: Weight, extra: Weight, announced: bool) -> Weight {
        let fixed = Self::coldkey_swap_weight(base, Self::coldkey_swap_max_work(), 0)
            .saturating_add(extra)
            .saturating_add(T::Lending::coldkey_swap_transaction_extension_weight(
                announced,
            ));
        T::BlockWeights::get()
            .get(frame_support::dispatch::DispatchClass::Normal)
            .max_extrinsic
            .unwrap_or_else(Weight::zero)
            .saturating_sub(fixed)
    }

    /// Pre-dispatch weight of `swap_coldkey`, refunded to the actual work post-dispatch.
    pub fn swap_coldkey_declared_weight() -> Weight {
        Self::coldkey_swap_weight(
            <T as crate::pallet::Config>::WeightInfo::swap_coldkey(),
            Self::coldkey_swap_max_work(),
            0,
        )
        .saturating_add(T::Lending::coldkey_swap_weight(
            Self::coldkey_swap_lending_budget(
                <T as crate::pallet::Config>::WeightInfo::swap_coldkey(),
                T::DbWeight::get().writes(2),
                false,
            ),
        ))
        .saturating_add(T::DbWeight::get().writes(2))
    }

    /// Post-dispatch weight of `swap_coldkey`.
    pub fn swap_coldkey_actual_weight(work: ColdkeySwapWork) -> Weight {
        Self::coldkey_swap_weight(
            <T as crate::pallet::Config>::WeightInfo::swap_coldkey(),
            work,
            TotalNetworks::<T>::get(),
        )
        .saturating_add(T::Lending::coldkey_swap_actual_weight(
            work.lending_positions,
        ))
        .saturating_add(T::DbWeight::get().writes(2))
    }

    /// Pre-dispatch weight of `swap_coldkey_announced`, refunded post-dispatch.
    pub fn swap_coldkey_announced_declared_weight() -> Weight {
        Self::coldkey_swap_weight(
            <T as crate::pallet::Config>::WeightInfo::swap_coldkey_announced(),
            Self::coldkey_swap_max_work(),
            0,
        )
        .saturating_add(T::Lending::coldkey_swap_weight(
            Self::coldkey_swap_lending_budget(
                <T as crate::pallet::Config>::WeightInfo::swap_coldkey_announced(),
                T::DbWeight::get().reads_writes(5, 3),
                true,
            ),
        ))
        // V2 commitment recovery reads the announcement-time policy, lock terms and live
        // reservation.
        .saturating_add(T::DbWeight::get().reads(5))
        // Successful execution removes the announcement and both V2 snapshot rows.
        .saturating_add(T::DbWeight::get().writes(3))
    }

    /// Post-dispatch weight of `swap_coldkey_announced`.
    pub fn swap_coldkey_announced_actual_weight(work: ColdkeySwapWork) -> Weight {
        Self::coldkey_swap_weight(
            <T as crate::pallet::Config>::WeightInfo::swap_coldkey_announced(),
            work,
            TotalNetworks::<T>::get(),
        )
        .saturating_add(T::Lending::coldkey_swap_actual_weight(
            work.lending_positions,
        ))
        .saturating_add(T::DbWeight::get().writes(3))
    }

    /// Stake positions the swap has to move, plus the combined hotkey set of source and
    /// destination. Positions only leave the source; hotkeys count the union so a merge
    /// into an already-used coldkey cannot under-price bookkeeping or exceed the list cap.
    ///
    /// Stops one entry past each admission limit so oversized accounts fail closed
    /// without scanning unbounded storage during announce/execute prechecks.
    pub fn coldkey_swap_work(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> ColdkeySwapWork {
        Self::coldkey_swap_work_with_subnets(old_coldkey, new_coldkey).0
    }

    /// Count swap work plus owned subnets and destination gamma presence in a single
    /// subnet scan once hotkey and position caps fit.
    fn coldkey_swap_work_with_subnets(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> (ColdkeySwapWork, Vec<NetUid>, bool) {
        let hotkey_limit = crate::MAX_COLDKEY_SWAP_HOTKEYS.saturating_add(1) as usize;
        let position_limit = crate::MAX_COLDKEY_SWAP_POSITIONS.saturating_add(1);

        // Scan each side up to the full sentinel independently so overlapping
        // associations cannot shrink the discovery budget and under-count the union.
        let old_hotkeys = Self::coldkey_swap_hotkeys_bounded(old_coldkey, hotkey_limit);
        if old_hotkeys.len() >= hotkey_limit {
            return (
                ColdkeySwapWork {
                    hotkeys: hotkey_limit as u32,
                    ..Default::default()
                },
                Vec::new(),
                false,
            );
        }
        let mut combined = old_hotkeys.clone();
        if old_coldkey != new_coldkey {
            let new_hotkeys = Self::coldkey_swap_hotkeys_bounded(new_coldkey, hotkey_limit);
            if new_hotkeys.len() >= hotkey_limit {
                return (
                    ColdkeySwapWork {
                        hotkeys: hotkey_limit as u32,
                        ..Default::default()
                    },
                    Vec::new(),
                    false,
                );
            }
            for hotkey in new_hotkeys {
                combined.insert(hotkey);
                if combined.len() >= hotkey_limit {
                    return (
                        ColdkeySwapWork {
                            hotkeys: hotkey_limit as u32,
                            ..Default::default()
                        },
                        Vec::new(),
                        false,
                    );
                }
            }
        }

        let mut work = ColdkeySwapWork {
            hotkeys: combined.len() as u32,
            ..Default::default()
        };

        for hotkey in &old_hotkeys {
            if T::LegacyAlphaCompatibility::get() {
                let mut seen = BTreeSet::new();
                for (netuid, share) in Alpha::<T>::iter_prefix((hotkey, old_coldkey)) {
                    if share == substrate_fixed::types::U64F64::from_num(0) || !seen.insert(netuid)
                    {
                        continue;
                    }
                    work.positions = work.positions.saturating_add(1);
                    if work.positions >= position_limit {
                        return (work, Vec::new(), false);
                    }
                }
                for (netuid, share) in AlphaV2::<T>::iter_prefix((hotkey, old_coldkey)) {
                    if share.is_zero() || !seen.insert(netuid) {
                        continue;
                    }
                    work.positions = work.positions.saturating_add(1);
                    if work.positions >= position_limit {
                        return (work, Vec::new(), false);
                    }
                }
                continue;
            }
            // Production runtimes walk AlphaV2 directly.
            for (_, share) in AlphaV2::<T>::iter_prefix((hotkey, old_coldkey)) {
                if share.is_zero() {
                    continue;
                }
                work.positions = work.positions.saturating_add(1);
                if work.positions >= position_limit {
                    return (work, Vec::new(), false);
                }
            }
        }
        let mut owned_subnets = Vec::new();
        let mut dest_has_gamma_balance = false;
        for netuid in Self::get_all_subnet_netuids() {
            if !dest_has_gamma_balance && !GammaBalances::<T>::get(netuid, new_coldkey).is_zero() {
                dest_has_gamma_balance = true;
            }
            let owner = SubnetOwner::<T>::get(netuid);
            if owner == *old_coldkey {
                owned_subnets.push(netuid);
                work.owned_subnets = work.owned_subnets.saturating_add(1);
            }
            if owner == *new_coldkey {
                work.destination_owns_subnet = true;
            }
        }
        (work, owned_subnets, dest_has_gamma_balance)
    }

    /// Include claim-only root-swap credits without appending them to the staking list.
    fn coldkey_swap_hotkeys(coldkey: &T::AccountId) -> BTreeSet<T::AccountId> {
        Self::coldkey_swap_hotkeys_bounded(
            coldkey,
            crate::MAX_COLDKEY_SWAP_HOTKEYS.saturating_add(1) as usize,
        )
    }

    /// Bounded hotkey discovery for admission / transfer walks.
    fn coldkey_swap_hotkeys_bounded(
        coldkey: &T::AccountId,
        limit: usize,
    ) -> BTreeSet<T::AccountId> {
        if limit == 0 {
            return BTreeSet::new();
        }
        let mut hotkeys: BTreeSet<_> = StakingHotkeys::<T>::get(coldkey)
            .into_iter()
            .take(limit)
            .collect();
        if hotkeys.len() >= limit {
            return hotkeys;
        }
        let remaining = limit.saturating_sub(hotkeys.len());
        hotkeys.extend(HotkeySwapBasketCredits::<T>::iter_key_prefix(coldkey).take(remaining));
        hotkeys
    }

    /// Whether `coldkey` already holds coldkey-keyed economic associations that make
    /// a swap into it a merge for staking / lock-transfer purposes.
    pub(crate) fn coldkey_already_in_use(coldkey: &T::AccountId) -> bool {
        !StakingHotkeys::<T>::get(coldkey).is_empty()
            || HotkeySwapBasketCredits::<T>::iter_key_prefix(coldkey)
                .next()
                .is_some()
            || !OwnedHotkeys::<T>::get(coldkey).is_empty()
    }

    /// A retired original key can have an outgoing successor without a root row.
    fn coldkey_has_established_lineage(coldkey: &T::AccountId) -> bool {
        ColdkeyRoot::<T>::contains_key(coldkey) || ColdkeySuccessor::<T>::contains_key(coldkey)
    }

    /// Protect existing non-balance state from unsolicited policy imports.
    /// A destination in the current tip's lineage can be a rename target if it has
    /// no other state or preferences of its own.
    fn coldkey_has_non_balance_policy_protection_with_gamma(
        coldkey: &T::AccountId,
        has_gamma_deposits: bool,
        source: Option<&T::AccountId>,
    ) -> bool {
        Self::coldkey_has_configured_account_flags(coldkey)
            || Self::coldkey_has_non_lineage_presence(coldkey, has_gamma_deposits)
            || (Self::coldkey_has_established_lineage(coldkey)
                && source.is_none_or(|source| {
                    ColdkeySuccessor::<T>::contains_key(source)
                        || !Self::same_coldkey_lineage(source, coldkey)
                        || DecayingLock::<T>::iter_key_prefix(coldkey).next().is_some()
                        || AutoStakeDestination::<T>::iter_key_prefix(coldkey)
                            .next()
                            .is_some()
                }))
    }

    fn coldkey_has_non_proxy_presence(coldkey: &T::AccountId, has_gamma_deposits: bool) -> bool {
        Self::coldkey_already_in_use(coldkey)
            || IdentitiesV2::<T>::contains_key(coldkey)
            || has_gamma_deposits
    }

    fn coldkey_has_non_lineage_presence(coldkey: &T::AccountId, has_gamma_deposits: bool) -> bool {
        Self::coldkey_has_non_proxy_presence(coldkey, has_gamma_deposits)
            || T::ProxyInterface::has_delegator_proxies(coldkey)
    }

    #[cfg(test)]
    fn coldkey_has_non_balance_policy_protection(coldkey: &T::AccountId) -> bool {
        Self::coldkey_has_non_balance_policy_protection_with_gamma(
            coldkey,
            Self::coldkey_gamma_deposit_count(coldkey) != 0,
            None,
        )
    }

    /// Destination already has funds, proxy grants, flags, lineage, or staking
    /// associations — so a source-only swap must not import the source's
    /// auto-stake policy without destination authorization (Skeptic
    /// fid:93e26a58, fid:a2c90852, fid:c135ad77). Blank rename targets return
    /// false.
    ///
    /// Balance uses total account funds (`Inspect::balance`), including
    /// reserved/held deposits — not reducible/transferable only. A pending
    /// multisig (or similar) deposit with zero free balance is still prior
    /// presence. A gamma balance on any subnet counts as funds too.
    #[cfg(test)]
    pub(crate) fn coldkey_rejects_unsolicited_policy_import(coldkey: &T::AccountId) -> bool {
        Self::coldkey_has_non_balance_policy_protection(coldkey)
            || !Self::coldkey_total_balance(coldkey).is_zero()
            || Self::coldkey_has_gamma_balance(coldkey)
    }

    fn coldkey_can_retain_active_lock_terms(
        destination: &T::AccountId,
        flags: u128,
        has_gamma_deposits: bool,
    ) -> bool {
        flags & !crate::ACCOUNT_FLAGS_ACCEPT_LOCKED_ALPHA == 0
            && !Self::coldkey_has_established_lineage(destination)
            && !Self::coldkey_has_non_lineage_presence(destination, has_gamma_deposits)
    }

    /// Record a cleartext announcement, its destination policy and reservation the way
    /// `announce_coldkey_swap_v2` did before announcements closed, without the fee.
    #[cfg(test)]
    pub(crate) fn seed_coldkey_swap_v2_announcement(
        announcer: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> Result<(), Error<T>> {
        let (work, _) = Self::check_coldkey_swap_destination(announcer, new_coldkey, false)
            .map_err(|(_, error)| error)?;
        let policy = ColdkeySwapAnnouncementPolicy {
            import_source_policies: !work.destination_rejects_unsolicited_policy_import,
            preserve_destination_flags: work.destination_has_non_balance_policy_protection,
            retain_lock_terms: Self::coldkey_can_retain_active_lock_terms(
                new_coldkey,
                AccountFlags::<T>::get(new_coldkey),
                work.destination_gamma_deposits != 0,
            ),
        };
        Self::release_coldkey_swap_destination_reservation(announcer);
        ColdkeySwapDestinationReservations::<T>::insert(new_coldkey, announcer.clone());
        ColdkeySwapReservedDestination::<T>::insert(announcer, new_coldkey.clone());
        let when = <frame_system::Pallet<T>>::block_number()
            .saturating_add(ColdkeySwapAnnouncementDelay::<T>::get());
        ColdkeySwapAnnouncements::<T>::insert(
            announcer,
            (
                when,
                Self::coldkey_swap_v2_announcement_hash(new_coldkey, policy.import_source_policies),
            ),
        );
        Self::set_coldkey_swap_v2_policy_snapshot(announcer, Some(policy));
        Ok(())
    }

    /// Store or clear both parts of the V2 announcement's destination policy.
    pub(crate) fn set_coldkey_swap_v2_policy_snapshot(
        announcer: &T::AccountId,
        policy: Option<ColdkeySwapAnnouncementPolicy>,
    ) {
        ColdkeySwapV2PolicySnapshots::<T>::set(
            announcer,
            policy.map(|policy| policy.import_source_policies),
        );
        ColdkeySwapPolicySnapshotV492::<T>::set(announcer, policy);
    }

    /// V2 commits to whether the destination was blank when it was announced.
    ///
    /// Binding the stored snapshot into the announcement hash prevents balance
    /// transfers during the delay from changing the source auto-stake policy
    /// outcome or a legacy caller from selecting V2 semantics.
    pub(crate) fn coldkey_swap_v2_announcement_hash(
        new_coldkey: &T::AccountId,
        import_source_policies: bool,
    ) -> T::Hash {
        T::Hashing::hash_of(&(
            b"coldkey-swap-v2-policy",
            new_coldkey,
            import_source_policies,
        ))
    }

    /// Recover and authenticate a V2 announcement's policy snapshot. Legacy
    /// callers may submit arbitrary hashes, so the dedicated V2 storage marker
    /// must exist before a matching tuple hash grants snapshot semantics.
    ///
    /// A `true` snapshot only permits ignoring unsolicited balance added while
    /// this exact destination reservation remains live. After release or expiry,
    /// it falls back to the complete current destination-presence check. A
    /// committed `false` remains a rejection even if the destination is later
    /// cleared. The original commitment rejected preference imports only.
    pub(crate) fn coldkey_swap_v2_policy_snapshot(
        announcer: &T::AccountId,
        new_coldkey: &T::AccountId,
        announcement_hash: &T::Hash,
        when: frame_system::pallet_prelude::BlockNumberFor<T>,
    ) -> Option<ColdkeySwapPolicyImportMode> {
        let import_source_policies = ColdkeySwapV2PolicySnapshots::<T>::get(announcer)?;
        if Self::coldkey_swap_v2_announcement_hash(new_coldkey, import_source_policies)
            != *announcement_hash
        {
            return None;
        }
        let now = <frame_system::Pallet<T>>::block_number();
        let ttl = ColdkeySwapReannouncementDelay::<T>::get();
        let reservation_live = now <= when.saturating_add(ttl)
            && ColdkeySwapReservedDestination::<T>::get(announcer).as_ref() == Some(new_coldkey)
            && ColdkeySwapDestinationReservations::<T>::get(new_coldkey).as_ref()
                == Some(announcer);
        Some(
            match (
                ColdkeySwapPolicySnapshotV492::<T>::get(announcer),
                import_source_policies,
                reservation_live,
            ) {
                (None, _, _) => ColdkeySwapPolicyImportMode::PreV492V2 {
                    import_source_policies,
                    reservation_live,
                },
                (Some(policy), false, _) if !policy.preserve_destination_flags => {
                    ColdkeySwapPolicyImportMode::RejectPreferencesOnly {
                        retain_lock_terms: reservation_live && policy.retain_lock_terms,
                    }
                }
                (Some(policy), false, true) => ColdkeySwapPolicyImportMode::RejectWithReservation {
                    retain_lock_terms: policy.retain_lock_terms,
                },
                (Some(_), false, false) => ColdkeySwapPolicyImportMode::Reject,
                (Some(_), true, true) => ColdkeySwapPolicyImportMode::IgnoreDestinationBalance,
                (Some(_), true, false) => ColdkeySwapPolicyImportMode::CurrentDestination,
            },
        )
    }

    /// Free + reserved TAO on `coldkey`. Distinct from
    /// [`Self::get_coldkey_balance`] (reducible only) and from
    /// `Inspect::balance` (free only).
    fn coldkey_total_balance(coldkey: &T::AccountId) -> TaoBalance {
        <T as Config>::Currency::total_balance(coldkey)
    }

    /// Destination has explicitly configured `AccountFlags` that must be
    /// preserved on merge even without staking associations.
    fn coldkey_has_configured_account_flags(coldkey: &T::AccountId) -> bool {
        AccountFlags::<T>::contains_key(coldkey)
    }

    /// Count owned pending network-registration rows and total queue entries
    /// visited for `coldkey`.
    ///
    /// Stops one past the owned-row cap **or** the total-queue scan cap so
    /// work cannot grow with unrelated accounts' registrations. Returns
    /// `(owned, queue_entries_scanned)`.
    ///
    /// Uses [`StorageValue::decode_len`] before `get()` so an oversized queue
    /// fails closed without SCALE-decoding every entry (Auditor fid:185b04ac).
    fn coldkey_pending_registrations_bounded(coldkey: &T::AccountId) -> (u32, u32) {
        let owned_limit = crate::MAX_COLDKEY_SWAP_PENDING_REGISTRATIONS.saturating_add(1);
        let scan_limit = crate::MAX_COLDKEY_SWAP_REGISTRATION_QUEUE_SCAN.saturating_add(1);
        // Length prefix only — do not allocate/decode the Vec when oversize.
        let encoded_len = NetworkRegistrationQueue::<T>::decode_len().unwrap_or(0) as u32;
        if encoded_len >= scan_limit {
            return (0, scan_limit);
        }
        let mut owned = 0u32;
        let mut scanned = 0u32;
        for info in NetworkRegistrationQueue::<T>::get() {
            scanned = scanned.saturating_add(1);
            if scanned >= scan_limit {
                // Sentinel: either the queue itself is oversize, or we stopped
                // before finishing — both fail closed at admission.
                return (owned, scanned);
            }
            if info.coldkey != *coldkey {
                continue;
            }
            owned = owned.saturating_add(1);
            if owned >= owned_limit {
                return (owned, scanned);
            }
        }
        (owned, scanned)
    }

    /// Destination checks for executing a swap.
    ///
    /// Still rejects: destination is the beta escrow system account; destination is itself
    /// a hotkey; destination has an active lock; combined work exceeds the one-call bound;
    /// destination that rejects staking-hotkey growth while the source would introduce new
    /// hotkeys. Destination may already hold stake, owned hotkeys, basket credits, identity,
    /// or subnet ownership — those merge when the opt-outs allow.
    ///
    /// On failure, also returns the weight of the admission / opt-out scans already
    /// performed so dispatchers charge that work instead of refunding it.
    fn check_coldkey_swap_destination(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
        require_destination_consent: bool,
    ) -> Result<(ColdkeySwapWork, Vec<NetUid>), (Weight, Error<T>)> {
        let precheck = || Self::coldkey_swap_failed_weight(None, false);
        if !T::HotkeyOwnerPolicy::allows_coldkey_swap(old_coldkey, new_coldkey) {
            return Err((precheck(), Error::<T>::HotkeyOwnerPolicyViolation));
        }
        // Reservation lookup (maps + TTL) charged on every admission path.
        let reservation_weight = T::DbWeight::get().reads(3);
        Self::ensure_beta_basket_seed_idle().map_err(|e| (precheck(), e))?;
        // Protocol/pallet accounts (beta escrow, limit-orders custody, lending/crowdloan
        // accounts, subnet pots) must never be coldkey-swap destinations.
        //
        // An account of the hub of the rails has no key. A swap into it would hand it the
        // source's hotkeys, stake, subnets and leases, and nobody could ever act on them.
        // What those hotkeys and subnets earn is staked for their owner with no check, so
        // it would add hotkeys to the list that every unstake of a vault reads
        // (`account_rejects_staking_hotkey_growth`). The check of the list further down
        // sees only the hotkeys that the source stakes at, not those that it owns.
        //
        // The accounts of the tUSD/TAO pool have no key either. The swap moves the source's
        // tUSD and pool shares to the destination (`LendingInterface::on_coldkey_swap`):
        // in the pool's own accounts nobody could ever take them out, and the bins that
        // the shares hold would stay listed for good.
        if Self::is_system_account(new_coldkey) {
            return Err((precheck(), Error::<T>::CannotUseSystemAccount));
        }
        if Self::hotkey_account_exists(new_coldkey) {
            return Err((precheck(), Error::<T>::NewColdKeyIsHotkey));
        }
        // Execute must honor a live V2 reservation: only the reserving announcer
        // may proceed. A competing legacy hash announce must not be able to merge
        // stake/locks into the reserved destination and grief the victim with
        // ActiveLockExists (Skeptic fid:fb099e4c).
        Self::ensure_coldkey_swap_destination_reservable(old_coldkey, new_coldkey)
            .map_err(|e| (precheck().saturating_add(reservation_weight), e))?;
        // Lending: a destination that holds any open lending position is refused here,
        // read-only, when the swap is requested with its destination in clear
        // (`announce_coldkey_swap_v2`) and when it is carried out (`swap_coldkey_announced`,
        // `swap_coldkey`). The legacy announcement names its destination by a hash, so its
        // refusal comes when it is carried out.
        if !T::Lending::coldkey_swap_destination_ok(old_coldkey, new_coldkey) {
            return Err((
                precheck()
                    .saturating_add(reservation_weight)
                    .saturating_add(T::Lending::coldkey_swap_admission_weight()),
                Error::<T>::ColdkeySwapDestinationHasLendingPositions,
            ));
        }
        // Blocking locks on the destination (locked mass or residual conviction
        // above dust) cannot be merged safely with source locks, and the check
        // must stay read-only w.r.t. the destination — the caller can name any
        // coldkey here. Bound the walk to the execute weight envelope. Fully
        // exhausted dust rows are purged later inside `swap_coldkey_locks` only.
        // Retain the scanned count on every path so later admission failures
        // still charge this work.
        let dest_locks = match Self::ensure_no_active_locks_for_swap(new_coldkey) {
            Ok(scanned) => scanned,
            Err(error) => {
                let scanned = ColdkeySwapWork {
                    dest_locks: crate::MAX_COLDKEY_SWAP_DEST_LOCKS.saturating_add(1),
                    ..Default::default()
                };
                return Err((
                    Self::coldkey_swap_failed_weight(Some(scanned), false),
                    error,
                ));
            }
        };

        let tracking = FlowStartBlock::<T>::exists();
        // Per subnet: the subnet list and both coldkeys' index lengths, then the subnet list
        // with the destination's gamma balance and subnet ownership.
        let gamma_reads = |per_subnet: u64| {
            T::DbWeight::get().reads(
                1u64.saturating_add(
                    u64::from(TotalNetworks::<T>::get())
                        .saturating_mul(per_subnet.saturating_add(u64::from(tracking))),
                ),
            )
        };
        if dest_locks > crate::MAX_COLDKEY_SWAP_DEST_LOCKS {
            let scanned = ColdkeySwapWork {
                dest_locks,
                ..Default::default()
            };
            return Err((
                Self::coldkey_swap_failed_weight(Some(scanned), false),
                Error::<T>::ColdkeySwapTooHeavy,
            ));
        }
        let (gamma_deposits, destination_gamma_deposits, gamma_deposits_fit, flows) =
            Self::coldkey_swap_gamma_and_flow(old_coldkey, new_coldkey, tracking);
        if flows > crate::MAX_COLDKEY_SWAP_POSITIONS
            // Counting the destination's deposits too keeps every coldkey within one swap.
            || gamma_deposits.saturating_add(destination_gamma_deposits)
                > crate::MAX_COLDKEY_SWAP_GAMMA_DEPOSITS
        {
            let scanned = ColdkeySwapWork {
                dest_locks,
                positions: flows,
                gamma_deposits,
                destination_gamma_deposits,
                ..Default::default()
            };
            return Err((
                Self::coldkey_swap_failed_weight(Some(scanned), false)
                    .saturating_add(gamma_reads(3)),
                Error::<T>::ColdkeySwapTooHeavy,
            ));
        }
        if !gamma_deposits_fit {
            let scanned = ColdkeySwapWork {
                dest_locks,
                positions: flows,
                gamma_deposits,
                destination_gamma_deposits,
                ..Default::default()
            };
            return Err((
                Self::coldkey_swap_failed_weight(Some(scanned), false)
                    .saturating_add(gamma_reads(3)),
                Error::<T>::TooManyGammaDeposits,
            ));
        }

        // Bound the combined work first so opt-out walks never scan past the
        // admission envelope (even when the destination already contains every
        // source association and would not early-return).
        let (mut work, owned_subnets, dest_has_gamma_balance) =
            Self::coldkey_swap_work_with_subnets(old_coldkey, new_coldkey);
        work.lending_positions = T::Lending::coldkey_swap_positions(old_coldkey, new_coldkey);
        work.dest_locks = dest_locks;
        // Bound both kinds of work even if collateral left no live share row.
        work.positions = work.positions.max(flows);
        work.gamma_deposits = gamma_deposits;
        work.destination_gamma_deposits = destination_gamma_deposits;
        if work.hotkeys > crate::MAX_COLDKEY_SWAP_HOTKEYS
            || work.positions > crate::MAX_COLDKEY_SWAP_POSITIONS
        {
            // Retain this scan — do not re-walk storage for the failure weight.
            // The subnet walk inside `coldkey_swap_work_with_subnets` was skipped.
            return Err((
                Self::coldkey_swap_failed_weight(Some(work), false).saturating_add(gamma_reads(3)),
                Error::<T>::ColdkeySwapTooHeavy,
            ));
        }
        work.destination_has_funds =
            !Self::coldkey_total_balance(new_coldkey).is_zero() || dest_has_gamma_balance;
        work.destination_has_non_balance_policy_protection =
            Self::coldkey_has_non_balance_policy_protection_with_gamma(
                new_coldkey,
                work.destination_gamma_deposits != 0,
                Some(old_coldkey),
            );
        work.destination_rejects_unsolicited_policy_import =
            work.destination_has_non_balance_policy_protection || work.destination_has_funds;

        let (owned_regs, queue_scan) = Self::coldkey_pending_registrations_bounded(old_coldkey);
        work.pending_registrations = owned_regs;
        work.registration_queue_scan = queue_scan;
        if work.pending_registrations > crate::MAX_COLDKEY_SWAP_PENDING_REGISTRATIONS
            || work.registration_queue_scan > crate::MAX_COLDKEY_SWAP_REGISTRATION_QUEUE_SCAN
            // Keep lending inside its own fitted, measured envelope: unused weight from a
            // light non-lending swap must not make an oversized atomic re-key admissible.
            || T::Lending::coldkey_swap_actual_weight(work.lending_positions).ref_time()
                > T::Lending::coldkey_swap_weight(Self::coldkey_swap_lending_budget(
                    <T as crate::pallet::Config>::WeightInfo::swap_coldkey(),
                    T::DbWeight::get().writes(2),
                    false,
                ))
                .ref_time()
            || !Self::swap_coldkey_actual_weight(work).all_lte(Self::swap_coldkey_declared_weight())
        {
            return Err((
                Self::coldkey_swap_failed_weight(Some(work), false).saturating_add(gamma_reads(6)),
                Error::<T>::ColdkeySwapTooHeavy,
            ));
        }

        let mut opt_out_weight = Weight::zero();
        if Self::account_rejects_staking_hotkey_growth(new_coldkey) {
            let hotkey_limit = crate::MAX_COLDKEY_SWAP_HOTKEYS.saturating_add(1) as usize;
            let dest_staking: BTreeSet<_> = StakingHotkeys::<T>::get(new_coldkey)
                .into_iter()
                .take(hotkey_limit)
                .collect();
            opt_out_weight = T::DbWeight::get()
                .reads(u64::from(work.hotkeys).saturating_add(1).saturating_mul(2));
            for hotkey in Self::coldkey_swap_hotkeys_bounded(old_coldkey, hotkey_limit) {
                if dest_staking.contains(&hotkey) {
                    continue;
                }
                if HotkeySwapBasketCredits::<T>::contains_key(new_coldkey, &hotkey) {
                    continue;
                }
                return Err((
                    Self::coldkey_swap_failed_weight(Some(work), true)
                        .saturating_add(opt_out_weight),
                    Error::<T>::AccountRejectsStakingHotkeyGrowth,
                ));
            }
        }

        if require_destination_consent {
            Self::ensure_destination_consent(
                old_coldkey,
                new_coldkey,
                &mut work,
                gamma_reads(6),
                opt_out_weight,
            )?;
        }

        Ok((work, owned_subnets))
    }

    /// Fresh, unused destinations (and sponsor-registered blank hashed accounts) allow
    /// 1-call swaps without pre-approval. Any already-existing destination (funded account,
    /// deployed contract, or account with Subtensor state/subnet/lease ownership) requires
    /// explicit destination consent unless the source already holds an immediate Any proxy
    /// (or a delayed Any proxy on an otherwise blank pure proxy).
    fn ensure_destination_consent(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
        work: &mut ColdkeySwapWork,
        gamma_scan_weight: Weight,
        opt_out_weight: Weight,
    ) -> Result<(), (Weight, Error<T>)> {
        if old_coldkey == new_coldkey {
            return Ok(());
        }
        let allowed_from = ColdkeySwapAllowedFrom::<T>::get(new_coldkey);
        if allowed_from.as_ref() == Some(old_coldkey) {
            return Ok(());
        }
        let any_proxy = T::ProxyInterface::any_proxy_is_immediate(new_coldkey, old_coldkey);
        if any_proxy == Some(true)
            && !ColdkeySwapAnnouncements::<T>::contains_key(new_coldkey)
            && !ColdkeySwapDisputes::<T>::contains_key(new_coldkey)
        {
            return Ok(());
        }
        let system_in_use = (frame_system::Pallet::<T>::account_exists(new_coldkey)
            || !frame_system::Pallet::<T>::account_nonce(new_coldkey).is_zero())
            && !T::HotkeyOwnerPolicy::is_blank_hashed_registration(new_coldkey, old_coldkey);
        let subtensor_in_use = if any_proxy == Some(false) {
            work.destination_has_funds
                || Self::coldkey_has_configured_account_flags(new_coldkey)
                || Self::coldkey_has_non_proxy_presence(
                    new_coldkey,
                    work.destination_gamma_deposits != 0,
                )
                || Self::coldkey_has_established_lineage(new_coldkey)
        } else {
            work.destination_rejects_unsolicited_policy_import
        };
        let mut destination_in_use = system_in_use
            || work.destination_owns_subnet
            || T::HotkeyOwnerPolicy::has_external_account_state(new_coldkey)
            || subtensor_in_use
            || allowed_from.is_some()
            || ColdkeySwapAnnouncements::<T>::contains_key(new_coldkey)
            || ColdkeySwapDisputes::<T>::contains_key(new_coldkey)
            || ColdkeySwapReservedDestination::<T>::contains_key(new_coldkey)
            || Self::coldkey_pending_registrations_bounded(new_coldkey).0 > 0
            || DecayingLock::<T>::iter_prefix(new_coldkey).next().is_some()
            || AutoStakeDestination::<T>::iter_prefix(new_coldkey)
                .next()
                .is_some();
        if !destination_in_use {
            let mut lease_reads = 0u32;
            for (_, lease_id) in SubnetUidToLeaseId::<T>::iter() {
                lease_reads = lease_reads.saturating_add(4);
                if SubnetLeaseShares::<T>::contains_key(lease_id, new_coldkey)
                    || SubnetLeaseUnpaidDividends::<T>::contains_key(lease_id, new_coldkey)
                    || SubnetLeases::<T>::get(lease_id)
                        .is_some_and(|lease| lease.beneficiary == *new_coldkey)
                {
                    destination_in_use = true;
                    break;
                }
            }
            work.consent_lease_reads = work.consent_lease_reads.saturating_add(lease_reads);
        }
        let fail_weight = || {
            Self::coldkey_swap_failed_weight(Some(*work), false)
                .saturating_add(gamma_scan_weight)
                .saturating_add(opt_out_weight)
                .saturating_add(T::DbWeight::get().reads(10))
        };
        if destination_in_use {
            return Err((fail_weight(), Error::<T>::ColdkeySwapDestinationNotAllowed));
        }
        if !Self::swap_coldkey_actual_weight(*work).all_lte(Self::swap_coldkey_declared_weight()) {
            return Err((fail_weight(), Error::<T>::ColdkeySwapTooHeavy));
        }
        Ok(())
    }

    /// Grant or revoke permission for `source_coldkey` to merge into `destination_coldkey`
    /// via `swap_coldkey`. One-shot: consumed atomically when the swap commits.
    pub fn do_allow_coldkey_swap_from(
        destination_coldkey: &T::AccountId,
        source_coldkey: Option<T::AccountId>,
    ) -> DispatchResult {
        if let Some(ref source) = source_coldkey {
            ensure!(
                source != destination_coldkey,
                Error::<T>::NewColdKeyIsSameWithOld
            );
            ColdkeySwapAllowedFrom::<T>::insert(destination_coldkey, source);
        } else {
            ColdkeySwapAllowedFrom::<T>::remove(destination_coldkey);
        }
        Self::deposit_event(Event::ColdkeySwapAllowedFromSet {
            destination_coldkey: destination_coldkey.clone(),
            source_coldkey,
        });
        Ok(())
    }

    /// Transfer all assets, stakes, subnet ownerships, and hotkey associations from `old_coldkey` to
    /// to `new_coldkey`. Returns the stake work moved so the dispatch can report its weight.
    pub fn do_swap_coldkey(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> Result<ColdkeySwapWork, DispatchError> {
        Self::do_swap_coldkey_tracked(old_coldkey, new_coldkey).map_err(|(_, err)| err)
    }

    /// Weight of the stake work a failed coldkey swap did, on top of the benchmarked base
    /// the dispatch adds: nothing but the pre-check reads when refused before the scan,
    /// the admission scan (hotkeys, positions, dest locks, registration queue) when
    /// refused before commit, and the admitted work when a later step rolled it back.
    fn coldkey_swap_failed_weight(work: Option<ColdkeySwapWork>, admitted: bool) -> Weight {
        let precheck = T::DbWeight::get()
            .reads(4)
            .saturating_add(Self::hotkey_owner_policy_weight());
        match work {
            None => precheck,
            // Non-admitted failures still performed dest-lock and/or queue scans —
            // charge those axes so repeated execute attempts cannot
            // refund the recorded work (Skeptic fid:0ea40e68). Dest admission
            // reads Lock + SubnetOwnerHotkey + DecayingLock per row.
            Some(work) if !admitted => precheck
                .saturating_add(
                    T::DbWeight::get().reads(
                        u64::from(work.hotkeys)
                            .saturating_add(u64::from(work.positions))
                            .saturating_add(u64::from(work.dest_locks).saturating_mul(3))
                            .saturating_add(u64::from(work.registration_queue_scan))
                            .saturating_add(u64::from(work.consent_lease_reads))
                            .saturating_add(2),
                    ),
                )
                .saturating_add(T::Lending::coldkey_swap_source_weight()),
            Some(work) => precheck.saturating_add(Self::coldkey_swap_weight(
                Weight::zero(),
                work,
                TotalNetworks::<T>::get(),
            )),
        }
    }

    /// [`Self::do_swap_coldkey`] that, on failure, also returns the weight of the work
    /// done (without the call's benchmarked base) so the dispatcher charges that instead
    /// of the declared envelope of `MAX_COLDKEY_SWAP_POSITIONS` stake transfers.
    pub fn do_swap_coldkey_tracked(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> Result<ColdkeySwapWork, (Weight, DispatchError)> {
        let (work, owned_subnets) =
            Self::check_coldkey_swap_destination(old_coldkey, new_coldkey, true)
                .map_err(|(done, error)| (done, DispatchError::from(error)))?;

        Self::execute_swap_coldkey(
            old_coldkey,
            new_coldkey,
            work,
            &owned_subnets,
            ColdkeySwapPolicyImportMode::Direct,
            true,
        )
        .map_err(|error| (Self::coldkey_swap_failed_weight(Some(work), true), error))
    }

    /// Announced V2 swaps pass the destination-presence snapshot recorded at
    /// announcement. Legacy swaps pass `CurrentDestination` and evaluate the
    /// destination at execution.
    pub(crate) fn do_announced_coldkey_swap(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
        policy_import_mode: ColdkeySwapPolicyImportMode,
        is_v2: bool,
    ) -> Result<ColdkeySwapWork, (Weight, DispatchError)> {
        let (work, owned_subnets) =
            Self::check_coldkey_swap_destination(old_coldkey, new_coldkey, false)
                .map_err(|(done, error)| (done, DispatchError::from(error)))?;

        Self::execute_swap_coldkey(
            old_coldkey,
            new_coldkey,
            work,
            &owned_subnets,
            policy_import_mode,
            is_v2
                && !matches!(
                    policy_import_mode,
                    ColdkeySwapPolicyImportMode::PreV492V2 { .. }
                ),
        )
        .map_err(|error| (Self::coldkey_swap_failed_weight(Some(work), true), error))
    }

    /// The transactional body of a coldkey swap whose `work` was admitted.
    fn execute_swap_coldkey(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
        work: ColdkeySwapWork,
        owned_subnets: &[NetUid],
        policy_import_mode: ColdkeySwapPolicyImportMode,
        reject_conflicting_lock_modes: bool,
    ) -> Result<ColdkeySwapWork, DispatchError> {
        // A self-swap moves nothing; running the merge body against one account
        // would drop state that the helpers take before re-checking the destination.
        if old_coldkey == new_coldkey {
            Self::deposit_event(Event::ColdkeySwapped {
                old_coldkey: old_coldkey.clone(),
                new_coldkey: new_coldkey.clone(),
            });
            return Ok(work);
        }
        with_transaction(|| {
            let result = (|| -> DispatchResult {
                // Decide which destination policies to preserve before moving any state.
                let saved_dest_flags = AccountFlags::<T>::get(new_coldkey);
                let saved_source_flags = AccountFlags::<T>::get(old_coldkey);
                // Snapshot before any balance/stake moves: source-only swaps must
                // not import auto-stake onto a destination that already has funds,
                // grants, flags, lineage, or staking associations (Skeptic
                // fid:93e26a58 / fid:a2c90852). Only a blank rename target imports
                // the source policy.
                let import_source_preferences = match policy_import_mode {
                    ColdkeySwapPolicyImportMode::Reject
                    | ColdkeySwapPolicyImportMode::RejectPreferencesOnly { .. }
                    | ColdkeySwapPolicyImportMode::RejectWithReservation { .. }
                    | ColdkeySwapPolicyImportMode::PreV492V2 {
                        import_source_policies: false,
                        ..
                    } => false,
                    ColdkeySwapPolicyImportMode::IgnoreDestinationBalance
                    | ColdkeySwapPolicyImportMode::PreV492V2 {
                        reservation_live: true,
                        ..
                    } => !work.destination_has_non_balance_policy_protection,
                    ColdkeySwapPolicyImportMode::Direct
                    | ColdkeySwapPolicyImportMode::CurrentDestination
                    | ColdkeySwapPolicyImportMode::PreV492V2 { .. } => {
                        !work.destination_rejects_unsolicited_policy_import
                    }
                };
                // Funds alone, TAO or gamma, do not establish Subtensor account state. A
                // transfer during the delay must not prevent lock migration or clear source flags.
                let preserve_destination_flags =
                    policy_import_mode.preserve_destination_flags(&work);
                // Preserve the position's active terms independently of payment flags.
                let retain_active_lock_terms = match policy_import_mode {
                    ColdkeySwapPolicyImportMode::RejectPreferencesOnly { retain_lock_terms }
                    | ColdkeySwapPolicyImportMode::RejectWithReservation { retain_lock_terms } => {
                        retain_lock_terms
                    }
                    ColdkeySwapPolicyImportMode::Direct
                    | ColdkeySwapPolicyImportMode::PreV492V2 {
                        reservation_live: true,
                        ..
                    } => true,
                    _ => !work.destination_has_funds,
                } && Self::coldkey_can_retain_active_lock_terms(
                    new_coldkey,
                    saved_dest_flags,
                    work.destination_gamma_deposits != 0,
                );
                // A reverse rename inside an already-established lineage may repoint its tip.
                // Existing state must otherwise prevent an unsolicited source from asserting
                // shared identity with the destination.
                let record_lineage = !preserve_destination_flags
                    || Self::same_coldkey_lineage(old_coldkey, new_coldkey);

                // The destination keeps its identity. The source row is always cleared.
                if let Some(identity) = IdentitiesV2::<T>::take(old_coldkey)
                    && !IdentitiesV2::<T>::contains_key(new_coldkey)
                {
                    IdentitiesV2::<T>::insert(new_coldkey.clone(), identity);
                }

                // Lease rows outlive `NetworksAdded` while a dissolved subnet awaits cleanup,
                // so discover them through the lease index rather than the active-subnet list.
                for (_, lease_id) in SubnetUidToLeaseId::<T>::iter() {
                    Self::transfer_coldkey_lease(lease_id, old_coldkey, new_coldkey)?;
                }

                // Move stake by the coldkey's actual positions (not every subnet × every
                // hotkey), then owned subnets and the per-subnet auto-stake, collateral and gamma
                // state.
                Self::transfer_coldkey_positions(old_coldkey, new_coldkey)?;
                for &netuid in owned_subnets {
                    Self::transfer_subnet_ownership(netuid, old_coldkey, new_coldkey);
                }
                for netuid in Self::get_all_subnet_netuids() {
                    Self::transfer_auto_stake_destination(
                        netuid,
                        old_coldkey,
                        new_coldkey,
                        import_source_preferences,
                    );
                    // Stake has moved; migrate the bond so unstake guards stay attached.
                    Self::transfer_coldkey_miner_collateral(netuid, old_coldkey, new_coldkey)?;
                    Self::transfer_coldkey_gamma_deposits(netuid, old_coldkey, new_coldkey)?;
                    Self::transfer_last_hotkey_swap_on_netuid(netuid, old_coldkey, new_coldkey);
                }
                Self::transfer_pending_network_registrations(old_coldkey, new_coldkey)?;
                Self::transfer_coldkey_rate_limits(old_coldkey, new_coldkey);
                Self::transfer_staking_hotkeys(old_coldkey, new_coldkey);
                Self::transfer_hotkeys_ownership(old_coldkey, new_coldkey)?;

                // Migrate locks BEFORE lending re-keys its side-table locks so
                // `buy_long_lock_netuids` and `buy_long_uses_hotkey` still find `old_coldkey`.
                // Reconciliation below then sees every position under its destination key.
                let policies = Self::migrate_coldkey_locks(
                    old_coldkey,
                    new_coldkey,
                    import_source_preferences,
                    retain_active_lock_terms,
                    reject_conflicting_lock_modes,
                )?;
                // Lending: every position of `old_coldkey`, with its interest schedule, its
                // expiry entry and its custody, follows it to `new_coldkey`. If `new_coldkey`
                // holds any open lending position, the hook moves nothing and fails, and this
                // transaction rolls the whole swap back: nothing moves. Its weight is the
                // bound the dispatch declares (`T::Lending::coldkey_swap_weight`).
                T::Lending::on_coldkey_swap(old_coldkey, new_coldkey)
                    .map_err(|_| Error::<T>::ColdkeySwapDestinationHasLendingPositions)?;
                T::Lending::on_coldkey_locks_migrated(old_coldkey, new_coldkey, &policies);

                // Clear source; restore the winning flags (dest when preserved).
                AccountFlags::<T>::remove(old_coldkey);
                let final_flags = if preserve_destination_flags {
                    saved_dest_flags
                } else {
                    saved_source_flags
                };
                if final_flags != 0 {
                    AccountFlags::<T>::insert(new_coldkey, final_flags);
                } else {
                    AccountFlags::<T>::remove(new_coldkey);
                }

                // Consume destination consent and drop any stale allowance on the retired source.
                ColdkeySwapAllowedFrom::<T>::remove(new_coldkey);
                ColdkeySwapAllowedFrom::<T>::remove(old_coldkey);

                // Proxy grants, announcements, and RealPaysFee stay keyed by the old
                // coldkey: a source-only swap never moves delegation authority.
                Self::transfer_all_tao_and_kill(old_coldkey, new_coldkey)?;
                Self::move_coldkey_swap_fee_refund(old_coldkey, new_coldkey);

                // Recording extends the current lineage onto a fresh key or reverses a rename.
                if record_lineage {
                    Self::record_coldkey_swap_lineage(old_coldkey, new_coldkey);
                }

                Self::deposit_event(Event::ColdkeySwapped {
                    old_coldkey: old_coldkey.clone(),
                    new_coldkey: new_coldkey.clone(),
                });
                Ok(())
            })();

            match result {
                Ok(()) => TransactionOutcome::Commit(Ok(work)),
                Err(e) => TransactionOutcome::Rollback(Err(e)),
            }
        })
    }

    /// Move lease entitlements alongside the subnet's other coldkey-owned state.
    /// Called inside the swap transaction so proxy failures roll back the swap.
    fn transfer_coldkey_lease(
        lease_id: LeaseId,
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> DispatchResult {
        if SubnetLeaseShares::<T>::contains_key(lease_id, old_coldkey) {
            let share = SubnetLeaseShares::<T>::take(lease_id, old_coldkey);
            SubnetLeaseShares::<T>::try_mutate(lease_id, new_coldkey, |destination| {
                *destination = destination
                    .checked_add(share)
                    .ok_or(sp_runtime::ArithmeticError::Overflow)?;
                Ok::<(), DispatchError>(())
            })?;
        }
        if SubnetLeaseUnpaidDividends::<T>::contains_key(lease_id, old_coldkey) {
            let unpaid = SubnetLeaseUnpaidDividends::<T>::take(lease_id, old_coldkey);
            SubnetLeaseUnpaidDividends::<T>::try_mutate(lease_id, new_coldkey, |destination| {
                let sum = u64::from(*destination)
                    .checked_add(u64::from(unpaid))
                    .ok_or(sp_runtime::ArithmeticError::Overflow)?;
                *destination = AlphaBalance::from(sum);
                Ok::<(), DispatchError>(())
            })?;
        }

        let mut lease = SubnetLeases::<T>::get(lease_id).ok_or(Error::<T>::LeaseDoesNotExist)?;
        if lease.beneficiary != *old_coldkey || old_coldkey == new_coldkey {
            return Ok(());
        }

        // A lease already handed over (terminated with deferred dividends still owed) has
        // no beneficiary proxy any more; only the record's beneficiary follows the coldkey.
        let handed_over = Self::lease_has_terminated(lease_id, &lease);
        if !handed_over {
            T::ProxyInterface::remove_lease_beneficiary_proxy(&lease.coldkey, old_coldkey)?;
            T::ProxyInterface::add_lease_beneficiary_proxy(&lease.coldkey, new_coldkey)?;
        }
        lease.beneficiary = new_coldkey.clone();
        SubnetLeases::<T>::insert(lease_id, lease);
        Ok(())
    }

    /// Charges the swap cost from the coldkey's account and recycles the tokens.
    pub fn charge_swap_cost(coldkey: &T::AccountId, swap_cost: TaoBalance) -> DispatchResult {
        Self::recycle_or_burn_tao(coldkey, swap_cost)
            .map_err(|_| Error::<T>::NotEnoughBalanceToPaySwapColdKey)?;
        Ok(())
    }

    /// Transfer ownership and per-owner subnet cooldown stamps of a subnet already
    /// verified to be owned by `old_coldkey`.
    fn transfer_subnet_ownership(
        netuid: NetUid,
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) {
        SubnetOwner::<T>::insert(netuid, new_coldkey.clone());
        for tx in TransactionType::OWNER_SUBNET_RATE_LIMITS {
            let tx_type: u16 = tx.into();
            let old_block = TransactionKeyLastBlock::<T>::take((old_coldkey, netuid, tx_type));
            if old_block != 0 {
                let new_block = TransactionKeyLastBlock::<T>::get((new_coldkey, netuid, tx_type));
                TransactionKeyLastBlock::<T>::insert(
                    (new_coldkey, netuid, tx_type),
                    old_block.max(new_block),
                );
            }
        }
    }

    /// Transfer the auto stake destination from the old coldkey to the new coldkey if it is set.
    ///
    /// Destination wins when it already has an explicit setting. On an unsolicited
    /// merge into a destination that already has prior presence
    /// (`import_source_policy == false`), an unset destination keeps its default
    /// reward route — the source setting is dropped, not imported (Skeptic
    /// fid:5f22d507 / fid:a2c90852). Blank rename targets still carry the source
    /// policy forward.
    fn transfer_auto_stake_destination(
        netuid: NetUid,
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
        import_source_policy: bool,
    ) {
        let Some(old_auto_stake_hotkey) = AutoStakeDestination::<T>::take(old_coldkey, netuid)
        else {
            return;
        };

        // Drop the source from the reverse index regardless of who keeps the setting.
        AutoStakeDestinationColdkeys::<T>::mutate(&old_auto_stake_hotkey, netuid, |v| {
            v.retain(|c| *c != *old_coldkey);
        });

        if AutoStakeDestination::<T>::contains_key(new_coldkey, netuid) {
            // Destination already configured — leave it alone.
            return;
        }
        if !import_source_policy {
            // Merge into used dest with unset/default policy: do not import.
            return;
        }

        AutoStakeDestination::<T>::insert(new_coldkey, netuid, old_auto_stake_hotkey.clone());
        AutoStakeDestinationColdkeys::<T>::mutate(old_auto_stake_hotkey, netuid, |v| {
            v.retain(|c| *c != *new_coldkey);
            v.push(new_coldkey.clone());
        });
    }

    /// Preserve the later of the two hotkey-swap cooldown stamps so a merge cannot
    /// reset the destination's recovery window (and the source stamp is not orphaned).
    fn transfer_last_hotkey_swap_on_netuid(
        netuid: NetUid,
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) {
        if !LastHotkeySwapOnNetuid::<T>::contains_key(netuid, old_coldkey) {
            return;
        }
        let old_block = LastHotkeySwapOnNetuid::<T>::take(netuid, old_coldkey);
        let new_block = LastHotkeySwapOnNetuid::<T>::get(netuid, new_coldkey);
        LastHotkeySwapOnNetuid::<T>::insert(netuid, new_coldkey, old_block.max(new_block));
    }

    /// Rewrite pending network-registration queue / escrow rows so a queued subnet
    /// is not owned by a drained coldkey after the swap.
    ///
    /// Escrow is updated only through queue `lock_id`s (one get+insert per owned
    /// row). Never walks the global escrow map — that cost grows with unrelated
    /// accounts' registrations and sits outside the swap weight envelope.
    ///
    /// Fails closed when the total queue exceeds
    /// [`crate::MAX_COLDKEY_SWAP_REGISTRATION_QUEUE_SCAN`] (admission already
    /// enforces this; re-check so execute cannot silently under-charge).
    fn transfer_pending_network_registrations(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> DispatchResult {
        if old_coldkey == new_coldkey {
            return Ok(());
        }
        // Refuse before `try_mutate` loads/decodes the Vec when the length
        // prefix alone already exceeds the scan cap (Auditor fid:185b04ac).
        let encoded_len = NetworkRegistrationQueue::<T>::decode_len().unwrap_or(0) as u32;
        ensure!(
            encoded_len <= crate::MAX_COLDKEY_SWAP_REGISTRATION_QUEUE_SCAN,
            Error::<T>::ColdkeySwapTooHeavy
        );
        NetworkRegistrationQueue::<T>::try_mutate(|queue| -> DispatchResult {
            ensure!(
                (queue.len() as u32) <= crate::MAX_COLDKEY_SWAP_REGISTRATION_QUEUE_SCAN,
                Error::<T>::ColdkeySwapTooHeavy
            );
            for info in queue.iter_mut() {
                if info.coldkey != *old_coldkey {
                    continue;
                }
                if let Some((_, amount)) = NetworkRegistrationEscrow::<T>::get(info.lock_id) {
                    NetworkRegistrationEscrow::<T>::insert(
                        info.lock_id,
                        (new_coldkey.clone(), amount),
                    );
                }
                info.coldkey = new_coldkey.clone();
            }
            Ok(())
        })
    }

    /// Move per-coldkey rate-limit clocks to the destination, keeping the later stamp
    /// so a merge cannot bypass a limit the destination already accrued.
    fn transfer_coldkey_rate_limits(old_coldkey: &T::AccountId, new_coldkey: &T::AccountId) {
        if old_coldkey == new_coldkey {
            return;
        }
        let keys = [
            RateLimitKey::LastTxBlock(old_coldkey.clone()),
            RateLimitKey::LastTxBlockChildKeyTake(old_coldkey.clone()),
            RateLimitKey::LastTxBlockDelegateTake(old_coldkey.clone()),
        ];
        let dest_keys = [
            RateLimitKey::LastTxBlock(new_coldkey.clone()),
            RateLimitKey::LastTxBlockChildKeyTake(new_coldkey.clone()),
            RateLimitKey::LastTxBlockDelegateTake(new_coldkey.clone()),
        ];
        for (old_key, new_key) in keys.into_iter().zip(dest_keys.into_iter()) {
            if !LastRateLimitedBlock::<T>::contains_key(&old_key) {
                continue;
            }
            let old_block = LastRateLimitedBlock::<T>::take(&old_key);
            let new_block = LastRateLimitedBlock::<T>::get(&new_key);
            LastRateLimitedBlock::<T>::insert(new_key, old_block.max(new_block));
        }
    }

    /// Move every stake position of `old_coldkey` to `new_coldkey`, one `(hotkey, netuid)`
    /// row at a time. Walking the coldkey's own rows (instead of every subnet for every
    /// hotkey) keeps the work proportional to what actually moves. Root bookkeeping —
    /// basket watermark and unlock age — is moved for every staking hotkey, stake or not:
    /// the signed watermark can be negative with zero stake (claim-then-unstake) and must
    /// follow the coldkey rather than be orphaned on the dead key.
    ///
    /// When the destination already holds a position on the same `(hotkey, netuid)`,
    /// `increase_stake_*` sums shares; `transfer_basket_claimed_for_new_coldkey` sums
    /// watermarks (anti double-claim, see GHSA-2026-010).
    fn transfer_coldkey_positions(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> DispatchResult {
        let mut new_staking_hotkeys = StakingHotkeys::<T>::get(new_coldkey);
        let mut added_staking_hotkey = false;
        for hotkey in Self::coldkey_swap_hotkeys(old_coldkey) {
            let netuids: BTreeSet<NetUid> = Self::alpha_iter_prefix((&hotkey, old_coldkey))
                .map(|(netuid, _)| netuid)
                .collect();
            let mut moved_any = false;
            let mut root_floor_delta: u64 = 0;
            for netuid in netuids {
                // Move the member's exact share directly inside the same `(hotkey, netuid)`
                // share pool so pool denominator and total alpha stay invariant without the
                // 1-rao floor loss of `decrease_stake` + `increase_stake`.
                let mut ops = HotkeyAlphaSharePoolDataOperations::<T>::new(hotkey.clone(), netuid);
                let share = ops.get_share(old_coldkey);
                if share.is_zero() || ops.get_denominator().is_zero() {
                    ops.set_share(old_coldkey, SafeFloat::zero());
                    continue;
                }
                let root_before = netuid.is_root().then(|| {
                    Self::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, old_coldkey, netuid)
                        .to_u64()
                        .saturating_add(
                            Self::get_stake_for_hotkey_and_coldkey_on_subnet(
                                &hotkey,
                                new_coldkey,
                                netuid,
                            )
                            .to_u64(),
                        )
                });
                ops.set_share(old_coldkey, SafeFloat::zero());
                let dest_share = ops.get_share(new_coldkey);
                let merged = dest_share
                    .add(&share)
                    .ok_or(sp_runtime::ArithmeticError::Overflow)?;
                ops.set_share(new_coldkey, merged);
                if let Some(before) = root_before {
                    let after = Self::get_stake_for_hotkey_and_coldkey_on_subnet(
                        &hotkey,
                        new_coldkey,
                        netuid,
                    )
                    .to_u64();
                    root_floor_delta =
                        root_floor_delta.saturating_add(after.saturating_sub(before));
                }
                moved_any = true;
            }
            if moved_any && !new_staking_hotkeys.contains(&hotkey) {
                new_staking_hotkeys.push(hotkey.clone());
                added_staking_hotkey = true;
            }

            Self::transfer_basket_claimed_for_new_coldkey(&hotkey, old_coldkey, new_coldkey)?;
            // Merging fractional root shares can round floor(s_old + s_new) up by +1 rao
            // relative to floor(s_old) + floor(s_new); rebase watermarks so Σ owed stays bounded.
            if root_floor_delta > 0 {
                Self::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                    &hotkey,
                    new_coldkey,
                    root_floor_delta,
                )?;
            }
            Self::migrate_root_stake_age(old_coldkey, &hotkey, new_coldkey, &hotkey);
            if !Self::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, new_coldkey, NetUid::ROOT)
                .is_zero()
            {
                Self::maybe_add_coldkey_index(new_coldkey);
            }
        }
        if added_staking_hotkey {
            StakingHotkeys::<T>::insert(new_coldkey, new_staking_hotkeys);
        }

        // All root stake has left the old coldkey; drop its auto-claim index entry.
        Self::maybe_remove_coldkey_index(old_coldkey);
        Ok(())
    }

    /// Transfer staking hotkeys from the old coldkey to the new coldkey (union).
    /// Drop claim-only basket credits for any hotkey now present in the staking list.
    fn transfer_staking_hotkeys(old_coldkey: &T::AccountId, new_coldkey: &T::AccountId) {
        let old_staking_hotkeys: Vec<T::AccountId> = StakingHotkeys::<T>::get(old_coldkey);
        let mut new_staking_hotkeys: Vec<T::AccountId> = StakingHotkeys::<T>::get(new_coldkey);
        for hotkey in old_staking_hotkeys {
            if !new_staking_hotkeys.contains(&hotkey) {
                new_staking_hotkeys.push(hotkey);
            }
        }

        StakingHotkeys::<T>::remove(old_coldkey);
        if new_staking_hotkeys.is_empty() {
            StakingHotkeys::<T>::remove(new_coldkey);
        } else {
            StakingHotkeys::<T>::insert(new_coldkey, new_staking_hotkeys.clone());
        }

        // Credits are claim-only associations for hotkeys NOT on StakingHotkeys.
        // After the union, drop any credit that is now redundant.
        for hotkey in &new_staking_hotkeys {
            HotkeySwapBasketCredits::<T>::remove(new_coldkey, hotkey);
            HotkeySwapBasketCredits::<T>::remove(old_coldkey, hotkey);
        }
        // Move any remaining source-only credits onto the destination.
        let leftover_credits: Vec<T::AccountId> =
            HotkeySwapBasketCredits::<T>::iter_key_prefix(old_coldkey).collect();
        for hotkey in leftover_credits {
            HotkeySwapBasketCredits::<T>::remove(old_coldkey, &hotkey);
            HotkeySwapBasketCredits::<T>::insert(new_coldkey, hotkey, ());
        }
    }

    /// Transfer the ownership of the hotkeys owned by the old coldkey to the new coldkey.
    fn transfer_hotkeys_ownership(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> DispatchResult {
        let old_owned_hotkeys: Vec<T::AccountId> = OwnedHotkeys::<T>::get(old_coldkey);
        let mut new_owned_hotkeys: Vec<T::AccountId> = OwnedHotkeys::<T>::get(new_coldkey);
        for owned_hotkey in old_owned_hotkeys.iter() {
            // Preserve the shared setter's existing system-account exclusion.
            ensure!(
                !Self::is_system_account(owned_hotkey),
                Error::<T>::CannotUseSystemAccount
            );
            // The coldkey-swap policy was checked before entering this
            // transaction. Its contract preserves every existing owner policy,
            // avoiding a new registry lookup for each hotkey in this loop.
            Owner::<T>::insert(owned_hotkey, new_coldkey);
            // Add the owned hotkey to the new set of owned hotkeys.
            if !new_owned_hotkeys.contains(owned_hotkey) {
                new_owned_hotkeys.push(owned_hotkey.clone());
            }
        }
        OwnedHotkeys::<T>::remove(old_coldkey);
        OwnedHotkeys::<T>::insert(new_coldkey, new_owned_hotkeys);
        Ok(())
    }
}
