use super::*;
use frame_support::storage::{TransactionOutcome, with_transaction};
use frame_support::weights::Weight;
use share_pool::SafeFloat;
use sp_core::Get;
use sp_std::collections::btree_map::BTreeMap;
use sp_std::collections::btree_set::BTreeSet;
use subtensor_runtime_common::{MechId, NetUid, Token};

struct PreparedHotkeyStake<AccountId> {
    positions: Vec<(AccountId, NetUid, SafeFloat)>,
    coldkeys_by_netuid: BTreeMap<NetUid, Vec<AccountId>>,
    moved_netuids: BTreeSet<NetUid>,
}

impl<T: Config> Pallet<T> {
    /// Use the generated all-subnet stake-moving benchmark for every v2 path
    /// that scans and moves stake. Preserve the previous lightweight weight for
    /// the single-subnet `keep_stake` path, which does not scan stake prefixes.
    /// Root-touching swaps also reserve weight for migrating `BasketClaimed`,
    /// pending-deposit, and liquidity-flow rows.
    /// Keep the shared `swap_hotkey` envelope: the generated `swap_hotkey_v2`
    /// value still prices the former 4,096-subnet benchmark and exceeds a block.
    /// Its updated subnet-split benchmark needs reference measurements before
    /// that generated value can be used for dispatch.
    pub fn swap_hotkey_v2_dispatch_weight(
        old_hotkey: &T::AccountId,
        netuid: &Option<NetUid>,
        keep_stake: bool,
    ) -> Weight {
        let base = if netuid.is_none() || !keep_stake {
            <<T as crate::pallet::Config>::WeightInfo as crate::weights::WeightInfo>::swap_hotkey()
        } else {
            // +1 read / +4 writes vs the pre-lineage keep_stake path: root lookup,
            // LastHotkeySwap, successor clear+insert, root insert; +1 read / +2 writes for the
            // service move; +8 reads / +4 writes for the gamma deposit move.
            Weight::from_parts(275_300_000, 0)
                .saturating_add(T::DbWeight::get().reads(62_u64))
                .saturating_add(T::DbWeight::get().writes(45_u64))
        };
        base.saturating_add(Self::basket_claimed_swap_weight(
            old_hotkey, netuid, keep_stake,
        ))
        .saturating_add(Self::lending_lock_hotkey_swap_weight_bound())
        .saturating_add(Self::lending_root_hotkey_swap_weight_bound(
            netuid, keep_stake,
        ))
        .saturating_add(Self::hotkey_owner_policy_weight().saturating_mul(2))
    }

    /// Maximum basket rows a single root-touching stake-moving hotkey swap will move.
    /// Enforced post-auth (before mutation) so `#[pallet::weight]` stays storage-free
    /// and never runs pre-auth prefix scans or bricks root validators on `keep_stake = true`.
    pub const MAX_SWAP_HOTKEY_BASKET_ROWS: u64 = 2_048;

    /// Storage-free worst-case bound for moving short-root collateral on a root-touching
    /// hotkey swap. Enforced across all moving root stakers before mutation; actual
    /// post-dispatch weight refunds via `root_hotkey_swap_weight`.
    pub fn lending_root_hotkey_swap_weight_bound(
        netuid: &Option<NetUid>,
        keep_stake: bool,
    ) -> Weight {
        if keep_stake || netuid.is_some_and(|n| !n.is_root()) {
            return Weight::zero();
        }
        T::Lending::root_hotkey_swap_bound()
    }

    /// Storage-free pre-dispatch weight for moving basket rows on a root-touching
    /// stake-moving hotkey swap. Zero when `keep_stake` is true or root is not touched.
    pub fn basket_claimed_swap_weight(
        _old_hotkey: &T::AccountId,
        netuid: &Option<NetUid>,
        keep_stake: bool,
    ) -> Weight {
        if keep_stake {
            return Weight::zero();
        }
        let touches_root = match netuid {
            None => true,
            Some(n) => *n == NetUid::ROOT,
        };
        if !touches_root {
            return Weight::zero();
        }
        let rows = Self::MAX_SWAP_HOTKEY_BASKET_ROWS;
        // Per migrated claimant row: drain + insert watermark, HotkeySwapBasketCredits::take +
        // insert, StakingHotkeys lookup, and old-hotkey StakingHotkeys cleanup. The +7 read slack
        // covers empty prefix scans.
        T::DbWeight::get().reads_writes(
            rows.saturating_mul(5).saturating_add(7),
            rows.saturating_mul(5),
        )
    }

    /// Post-auth, pre-mutation admission check for root-touching stake-moving hotkey swaps:
    /// enforces the aggregate root-lending weight bound across moving root stakers that
    /// actually hold locked root-short collateral (`root_stake_locked > 0`). Ordinary
    /// zero-short root stakers and `BasketClaimed` rows are not rejected here; their
    /// actual work is metered post-dispatch.
    fn ensure_root_swap_within_bounds(
        old_hotkey: &T::AccountId,
        prepared_stake: Option<&PreparedHotkeyStake<T::AccountId>>,
        retained: &BTreeSet<T::AccountId>,
        weight: &mut Weight,
    ) -> DispatchResult {
        let root_bound = T::Lending::root_hotkey_swap_bound();
        let root_coldkeys = prepared_stake
            .and_then(|p| p.coldkeys_by_netuid.get(&NetUid::ROOT))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut total_lending = Weight::zero();
        for ck in root_coldkeys {
            if retained.contains(ck) {
                continue;
            }
            if T::Lending::root_stake_locked(ck, old_hotkey) == 0 {
                continue;
            }
            let w = T::Lending::root_hotkey_swap_weight(ck, old_hotkey);
            total_lending.saturating_accrue(w);
            if total_lending.ref_time() > root_bound.ref_time()
                || total_lending.proof_size() > root_bound.proof_size()
            {
                weight.saturating_accrue(total_lending);
                return Err(sp_runtime::DispatchError::Other("HotkeySwapTooHeavy"));
            }
        }
        Ok(())
    }

    /// Weight a single-subnet swap refused by [`Self::check_swap_hotkey`] is charged: a
    /// fixed set of single reads priced at twenty plus owner-policy weight. Nothing is
    /// written before pre-checks pass, so a refused swap does not pay the benchmarked
    /// stake-moving envelope.
    pub fn swap_hotkey_precheck_weight(
        _old_hotkey: &T::AccountId,
        _netuid: &Option<NetUid>,
    ) -> Weight {
        T::DbWeight::get()
            .reads(20)
            .saturating_add(Self::hotkey_owner_policy_weight().saturating_mul(2))
    }

    /// Read and merge the old hotkey's V1/V2 stake rows once. V2 keeps the
    /// existing precedence over a duplicate legacy row.
    fn prepare_hotkey_stake(old_hotkey: &T::AccountId) -> PreparedHotkeyStake<T::AccountId> {
        let positions: Vec<(T::AccountId, NetUid, SafeFloat)> =
            Self::alpha_iter_single_prefix(old_hotkey).collect();
        let mut coldkeys_by_netuid: BTreeMap<NetUid, Vec<T::AccountId>> = BTreeMap::new();
        let mut moved_netuids = BTreeSet::new();

        for (coldkey, netuid, alpha) in &positions {
            coldkeys_by_netuid
                .entry(*netuid)
                .or_default()
                .push(coldkey.clone());
            if !alpha.is_zero() {
                moved_netuids.insert(*netuid);
            }
        }

        PreparedHotkeyStake {
            positions,
            coldkeys_by_netuid,
            moved_netuids,
        }
    }

    /// Subnets on which this operation will move nonzero alpha.
    fn moved_stake_netuids(
        prepared_stake: Option<&PreparedHotkeyStake<T::AccountId>>,
        requested_netuid: Option<NetUid>,
    ) -> Vec<NetUid> {
        prepared_stake
            .into_iter()
            .flat_map(|prepared| prepared.moved_netuids.iter().copied())
            .filter(|netuid| requested_netuid.is_none_or(|requested| requested == *netuid))
            .collect()
    }

    /// Swaps the hotkey of a coldkey account.
    ///
    /// # Arguments
    ///
    /// * `origin`: The origin of the transaction, and also the coldkey account.
    /// * `old_hotkey`: The old hotkey to be swapped.
    /// * `new_hotkey`: The new hotkey to replace the old one.
    /// * `netuid`: The hotkey swap in a subnet or all subnets.
    /// * `keep_stake`: If `true`, stake remains on the old hotkey and the rest metadata
    ///
    /// # Returns
    ///
    /// * `DispatchResultWithPostInfo`: The result of the dispatch.
    ///
    /// # Errors
    ///
    /// * `NonAssociatedColdKey`: If the coldkey does not own the old hotkey.
    /// * `NewHotKeyIsSameWithOld`: If the new hotkey is the same as the old hotkey.
    /// * `HotKeyAlreadyRegisteredInSubNet`: If the new hotkey is already registered in the subnet.
    /// * `NewHotKeyNotCleanForRootSwap`: If the swap touches root and the new hotkey
    ///   has an outstanding basket fund (`BasketRate`/`BasketShares`), residual legacy
    ///   claim state, or non-zero root stake.
    /// * `NotEnoughBalanceToPaySwapHotKey`: If there is not enough balance to pay for the swap.
    pub fn do_swap_hotkey(
        origin: OriginFor<T>,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: Option<NetUid>,
        keep_stake: bool,
    ) -> DispatchResultWithPostInfo {
        // // 1. Ensure the origin is signed and get the coldkey
        let coldkey = ensure_signed(origin)?;

        // 2-8. Read-only pre-checks. A single-subnet swap refused here is charged those
        // reads, not the benchmarked stake-moving envelope. An all-subnet swap's checks walk
        // the subnet list and the new hotkey's membership prefix, neither bounded by a
        // stored count, so their meter is not provably complete: that refusal keeps the
        // declaration.
        let weight = Self::check_swap_hotkey(&coldkey, old_hotkey, new_hotkey, netuid, keep_stake)
            .map_err(|error| match netuid {
                Some(_) => Self::fail_with_weight(
                    error,
                    Self::swap_hotkey_precheck_weight(old_hotkey, &netuid),
                ),
                None => error.into(),
            })?;

        Self::execute_swap_hotkey(&coldkey, old_hotkey, new_hotkey, netuid, keep_stake, weight)
    }

    /// The read-only preconditions of a hotkey swap: subnet existence, ownership of both
    /// keys, distinct keys, the `keep_stake` collateral rule, the new hotkey's registration
    /// and (on a root-touching swap) its clean root state. Returns the reads accrued so far.
    fn check_swap_hotkey(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: Option<NetUid>,
        keep_stake: bool,
    ) -> Result<Weight, DispatchError> {
        let coldkey = coldkey.clone();
        Self::ensure_hotkey_owner_policy(&coldkey, old_hotkey)?;
        Self::ensure_hotkey_owner_policy(&coldkey, new_hotkey)?;
        if let Some(netuid) = netuid {
            ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);
        }

        // 2. Ensure the coldkey owns the old hotkey
        ensure!(
            Self::coldkey_owns_hotkey(&coldkey, old_hotkey),
            Error::<T>::NonAssociatedColdKey
        );

        // 3. Initialize the weight for this operation. The coldkey/old_hotkey
        // ownership check above reads Owner twice.
        let mut weight = T::DbWeight::get()
            .reads(2)
            .saturating_add(Self::hotkey_owner_policy_weight().saturating_mul(2));

        // 4. Refuse claiming a system account, coldkey-swap-reserved destination, or active
        // third-party coldkey as the new hotkey; if it already exists, ensure the coldkey owns it.
        ensure!(
            !Self::is_system_account(new_hotkey),
            Error::<T>::CannotUseSystemAccount
        );
        weight.saturating_accrue(T::DbWeight::get().reads(1));
        if Self::hotkey_account_exists(new_hotkey) {
            weight.saturating_accrue(T::DbWeight::get().reads(2));
            ensure!(
                Self::coldkey_owns_hotkey(&coldkey, new_hotkey),
                Error::<T>::NonAssociatedColdKey
            );
        } else {
            weight.saturating_accrue(T::DbWeight::get().reads(1));
        }
        weight.saturating_accrue(T::DbWeight::get().reads(6));
        Self::ensure_account_not_reserved_as_coldkey_swap_destination(new_hotkey)?;
        Self::ensure_hotkey_claimable(&coldkey, new_hotkey)?;

        // 5. Ensure the new hotkey is different from the old one
        ensure!(old_hotkey != new_hotkey, Error::<T>::NewHotKeyIsSameWithOld);

        // 5.1 Bonded actors may rename (`keep_stake=false` migrates collateral
        // with the UID; lineage maps track the alias). `keep_stake` would leave
        // the lock on the old hotkey while the UID moves — reject that split.
        // The same split for a short's root-stake collateral: stake (and its
        // lending lock) would stay on the old hotkey while the identity moves.
        if keep_stake {
            ensure!(
                !Self::has_miner_collateral(old_hotkey, &coldkey, netuid),
                Error::<T>::KeepStakeBlockedByCollateral
            );
            ensure!(
                T::Lending::root_stake_locked(&coldkey, old_hotkey) == 0,
                Error::<T>::KeepStakeBlockedByCollateral
            );
            weight.saturating_accrue(match netuid {
                Some(_) => T::DbWeight::get().reads(2),
                None => T::DbWeight::get()
                    .reads(Self::get_all_subnet_netuids().len().saturating_mul(1) as u64)
                    .saturating_add(T::DbWeight::get().reads(1)),
            });
        }

        match netuid {
            // 8. Ensure the hotkey is not registered on the network before, if netuid is provided
            Some(netuid) => {
                ensure!(
                    !Self::is_hotkey_registered_on_specific_network(new_hotkey, netuid),
                    Error::<T>::HotKeyAlreadyRegisteredInSubNet
                );
            }
            // 8.1 Ensure the new hotkey is not already registered on any network, only if netuid is none
            None => {
                ensure!(
                    !Self::is_hotkey_registered_on_any_network(new_hotkey),
                    Error::<T>::HotKeyAlreadyRegisteredInSubNet
                );
            }
        }

        // 8.2 If the swap touches the root subnet, require that new_hotkey is clean
        // on root (no outstanding claimable rate and no existing root stake). Merging
        // a non-empty rate-book would either violate total conservation or misallocate
        // dividends across coldkeys that never staked on old_hotkey.
        let touches_root = match netuid {
            None => true,
            Some(n) => n == NetUid::ROOT,
        };
        if touches_root {
            // The multi-block seed keeps `RootClaimable`/`RootClaimed` and any
            // `HotkeyConvertState` keyed to the old hotkey until that hotkey finishes
            // converting. Moving root stake/basket mid-migration would value those
            // leftovers against zero stake under the retired key.
            Self::ensure_beta_basket_seed_idle()?;
            ensure!(
                Self::hotkey_is_clean_on_root(new_hotkey),
                Error::<T>::NewHotKeyNotCleanForRootSwap
            );
        }
        Ok(weight)
    }

    /// Whether `hotkey` holds no root stake, basket fund or claim state of its own.
    pub(crate) fn hotkey_is_clean_on_root(hotkey: &T::AccountId) -> bool {
        !BasketRate::<T>::contains_key(hotkey)
            && DeferredBasketRates::<T>::iter_prefix(hotkey).next().is_none()
            && DeferredBasketDebts::<T>::iter_prefix(hotkey).next().is_none()
            && DeferredBasketConversions::<T>::iter_prefix((hotkey,)).next().is_none()
            && !DeferredBasketCashRate::<T>::contains_key(hotkey)
            && !DeferredBasketCashReserve::<T>::contains_key(hotkey)
            && DeferredBasketCashClaimed::<T>::iter_prefix(hotkey).next().is_none()
            && BasketShares::<T>::get(hotkey) == 0
            && Self::get_stake_for_hotkey_on_subnet(hotkey, NetUid::ROOT).is_zero()
            // Legacy claim state (drained by `migrate_seed_beta_basket`) must also be
            // clean: a residual watermark would be seeded into the basket fund and
            // inflate the merged claim total (GHSA-2026-010).
            && RootClaimable::<T>::get(hotkey).is_empty()
            && RootClaimed::<T>::iter_prefix((NetUid::ROOT, hotkey))
                .next()
                .is_none()
    }

    /// The stake scan and the transactional body of a hotkey swap, after
    /// [`Self::check_swap_hotkey`] passed. `weight` is what the pre-checks accrued.
    fn execute_swap_hotkey(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: Option<NetUid>,
        keep_stake: bool,
        mut weight: Weight,
    ) -> DispatchResultWithPostInfo {
        let coldkey = coldkey.clone();
        let block: u64 = Self::get_current_block_as_u64();
        // Read and group stake once before any hotkey-swap mutation. Execution
        // reuses this snapshot instead of rescanning both prefixes per subnet. The scan
        // has no admission cap, so it is charged at its real length (one read per
        // position) to anything that fails after it.
        let prepared_stake = if keep_stake {
            None
        } else {
            let prepared = Self::prepare_hotkey_stake(old_hotkey);
            weight.saturating_accrue(T::DbWeight::get().reads(prepared.positions.len() as u64));
            Some(prepared)
        };
        let mut moved_stake_netuids = Self::moved_stake_netuids(prepared_stake.as_ref(), netuid);
        if netuid.is_none() {
            // The all-subnets mutation only visits live networks. Stake awaiting subnet
            // dissolution settlement is not moved by this call and must not open or trip
            // a destination-position cooldown.
            let candidate_count = moved_stake_netuids.len() as u64;
            moved_stake_netuids.retain(|moved_netuid| Self::if_subnet_exist(*moved_netuid));
            weight.saturating_accrue(T::DbWeight::get().reads(candidate_count));
        }

        // A hotkey swap that moved alpha into this position opens a recovery window in
        // which delegators can withdraw from a stable destination. Key this guard by the
        // destination hotkey, not its owner, so a coldkey swap cannot reset it.
        for moved_netuid in &moved_stake_netuids {
            let cooldown_until = StakeMoveCooldownUntil::<T>::get(*moved_netuid, old_hotkey);
            weight.saturating_accrue(T::DbWeight::get().reads(1));
            if block < cooldown_until {
                let error = Error::<T>::HotKeySwapOnSubnetIntervalNotPassed;
                return Err(match netuid {
                    Some(_) => Self::fail_with_weight(
                        error,
                        weight
                            .saturating_add(Self::swap_hotkey_precheck_weight(old_hotkey, &netuid)),
                    ),
                    None => error.into(),
                });
            }
        }

        // Preflight collateral-index capacity before charging or writing so a
        // full-cap / unindexed legacy row cannot fail mid-swap. The mutation
        // body below is also transactional for any other fallible path.
        if !keep_stake {
            weight.saturating_accrue(match netuid {
                Some(_) => T::DbWeight::get().reads(2),
                None => T::DbWeight::get()
                    .reads(Self::get_all_subnet_netuids().len().saturating_mul(2) as u64),
            });
            // A single-subnet refusal here is charged additively: the pre-check figure
            // (which covers the reads the pre-checks do not meter) plus everything accrued
            // since — the position scan and the collateral reads. Evaluated on failure
            // only: it rescans the basket rows. An all-subnet refusal keeps the declaration
            // (see `do_swap_hotkey`).
            Self::ensure_hotkey_collateral_swappable(old_hotkey, new_hotkey, &coldkey, netuid)
                .map_err(|error| match netuid {
                    Some(_) => Self::fail_with_weight(
                        error,
                        weight
                            .saturating_add(Self::swap_hotkey_precheck_weight(old_hotkey, &netuid)),
                    ),
                    None => error.into(),
                })?;
        }

        // Only the signing validator's own split can refuse a swap. Delegators
        // that cannot admit a new list entry are handled independently below.
        if let Some(netuid) = netuid
            && !keep_stake
            && (prepared_stake.as_ref().is_some_and(|p| {
                p.positions
                    .iter()
                    .any(|(ck, n, a)| ck == &coldkey && *n == netuid && !a.is_zero())
            }) || AutoStakeDestination::<T>::get(&coldkey, netuid).as_ref() == Some(old_hotkey))
        {
            ensure!(
                Self::hotkey_swap_stake_can_follow(
                    &coldkey, old_hotkey, new_hotkey, netuid, &coldkey
                ),
                Error::<T>::TooManyStakingHotkeys
            );
        }

        // All fee charges and storage mutations run in one storage transaction
        // so a late failure (including collateral index) rolls back ownership,
        // membership, UID, fee, and other writes together.
        //
        // A failure inside the transaction keeps the declared weight on every path: the
        // body's meter is partial (it walks `NetworksAdded` more than it charges), so the
        // envelope is the only honest figure there — as it is for the stake-moving
        // success path.
        with_transaction(|| {
            let result = (|| -> DispatchResultWithPostInfo {
                if !keep_stake && netuid.is_none_or(|n| n.is_root()) {
                    // The destination has no root claimant base (the clean-root
                    // precheck). Recycle stale unowned dust before moving an
                    // already-snapshotted alpha ledger onto that key.
                    let (destination_flush, _, destination_ready) =
                        Self::flush_basket_deposits_for_hotkey(new_hotkey);
                    weight.saturating_accrue(Self::basket_flush_weight(destination_flush));
                    ensure!(destination_ready, Error::<T>::BasketDepositPending);
                    // Close dissolved origins before moving the fund's scan key;
                    // otherwise a rename could move behind the cleanup cursor.
                    let (flush, _, ready) = Self::flush_basket_deposits_for_hotkey(old_hotkey);
                    weight.saturating_accrue(Self::basket_flush_weight(flush));
                    ensure!(ready, Error::<T>::BasketDepositPending);
                    Self::snapshot_deferred_dividends(old_hotkey)?;
                    // Convert any basket holdings on subnets currently queued for dissolution
                    // before renaming `BasketShares`, so the rename cannot move behind the
                    // `DissolveCleanupQueue` cursor and strand stakers' dissolved-subnet funds.
                    let escrow = Self::get_beta_escrow_account_id();
                    let dissolving_queue = DissolveCleanupQueue::<T>::get();
                    weight.saturating_accrue(T::DbWeight::get().reads(1));
                    for dissolving_netuid in dissolving_queue {
                        weight.saturating_accrue(T::DbWeight::get().reads_writes(32, 20));
                        if DeferredBasketRates::<T>::contains_key(old_hotkey, dissolving_netuid) {
                            let pending =
                                PendingBasketDeposits::<T>::get(old_hotkey, dissolving_netuid);
                            Self::dissolve_deferred_dividend(
                                old_hotkey,
                                dissolving_netuid,
                                pending,
                            )?;
                        }
                        if !Self::get_stake_for_hotkey_and_coldkey_on_subnet(
                            old_hotkey,
                            &escrow,
                            dissolving_netuid,
                        )
                        .is_zero()
                        {
                            ensure!(
                                Self::convert_basket_holding_to_root(
                                    old_hotkey,
                                    &escrow,
                                    dissolving_netuid,
                                ),
                                Error::<T>::BasketDepositPending
                            );
                        }
                        Self::clear_basket_sell_cap_for_fund(old_hotkey, dissolving_netuid);
                    }
                }
                // Merge take cooldown stamps via `max` so swapping a fresh hotkey onto an
                // existing hotkey can never wipe the destination's active cooldown.
                let last_tx_block_delegate_take = Self::get_last_tx_block_delegate_take(old_hotkey)
                    .max(Self::get_last_tx_block_delegate_take(new_hotkey));
                if last_tx_block_delegate_take != 0 {
                    Self::set_last_tx_block_delegate_take(new_hotkey, last_tx_block_delegate_take);
                }
                weight.saturating_accrue(T::DbWeight::get().reads_writes(2, 1));

                let last_tx_block_child_key_take =
                    Self::get_last_tx_block_childkey_take(old_hotkey)
                        .max(Self::get_last_tx_block_childkey_take(new_hotkey));
                if last_tx_block_child_key_take != 0 {
                    Self::set_last_tx_block_childkey(new_hotkey, last_tx_block_child_key_take);
                }
                weight.saturating_accrue(T::DbWeight::get().reads_writes(2, 1));

                // Per-subnet path after common checks.
                if let Some(netuid) = netuid {
                    return Self::swap_hotkey_on_subnet(
                        &coldkey,
                        old_hotkey,
                        new_hotkey,
                        netuid,
                        weight,
                        keep_stake,
                        prepared_stake.as_ref(),
                    );
                }

                // All-subnets path: enforce per-subnet hotkey-swap cooldown.
                // The all-subnets swap moves the identity on every subnet the old
                // hotkey actively participates in, so it must respect (and record)
                // `LastHotkeySwapOnNetuid` for each of those subnets.
                //
                // "Participates in" is membership OR being a parent (has childkeys).
                // Residual collateral is NOT cooldown-gated — it only needs a
                // lineage record after the swap.
                //
                // We deliberately do NOT gate on the *child* side (`ParentKeys`):
                // being someone's child is set by the parent via `do_set_children`
                // WITHOUT the child's consent, so a third party could otherwise add
                // a victim's hotkey as a child on an arbitrary subnet and impose
                // swap-cooldowns on it — a griefing vector.
                let hotkey_swap_interval = T::HotkeySwapOnSubnetInterval::get();
                let all_netuids = Self::get_all_subnet_netuids();
                weight.saturating_accrue(
                    T::DbWeight::get().reads(
                        (all_netuids.len() as u64)
                            .saturating_mul(4)
                            .saturating_add(1),
                    ),
                );
                let mut cooldown_netuids: Vec<NetUid> = Vec::new();
                let mut residual_collateral_netuids: Vec<NetUid> = Vec::new();
                for netuid in all_netuids {
                    let is_owned_sn_owner_hotkey = SubnetOwner::<T>::get(netuid) == coldkey
                        && SubnetOwnerHotkey::<T>::try_get(netuid).ok().as_ref()
                            == Some(old_hotkey);
                    let in_cooldown = IsNetworkMember::<T>::get(old_hotkey, netuid)
                        || !ChildKeys::<T>::get(old_hotkey, netuid).is_empty()
                        || is_owned_sn_owner_hotkey;
                    if in_cooldown {
                        cooldown_netuids.push(netuid);
                    } else {
                        weight.saturating_accrue(T::DbWeight::get().reads(1));
                        if MinerCollateral::<T>::contains_key((netuid, old_hotkey, &coldkey)) {
                            residual_collateral_netuids.push(netuid);
                        }
                    }
                }
                for netuid in cooldown_netuids.iter() {
                    let last_hotkey_swap_block =
                        LastHotkeySwapOnNetuid::<T>::get(*netuid, &coldkey);
                    // Only enforce the cooldown when a prior swap was recorded.
                    // A first swap (no recorded timestamp) must not be gated by
                    // chain age.
                    if last_hotkey_swap_block != 0 {
                        ensure!(
                            last_hotkey_swap_block.saturating_add(hotkey_swap_interval) < block,
                            Error::<T>::HotKeySwapOnSubnetIntervalNotPassed
                        );
                    }
                    weight.saturating_accrue(T::DbWeight::get().reads(1));
                }

                let swap_cost = Self::get_key_swap_cost();
                log::debug!("Swap cost: {swap_cost:?}");
                ensure!(
                    Self::can_remove_balance_from_coldkey_account(&coldkey, swap_cost.into()),
                    Error::<T>::NotEnoughBalanceToPaySwapHotKey
                );
                weight.saturating_accrue(T::DbWeight::get().reads_writes(3, 0));

                let retained_all = if keep_stake {
                    BTreeSet::new()
                } else {
                    Self::retained_swap_stakers_all_subnets(
                        old_hotkey,
                        new_hotkey,
                        &coldkey,
                        prepared_stake.as_ref(),
                    )
                };

                if !keep_stake {
                    Self::ensure_root_swap_within_bounds(
                        old_hotkey,
                        prepared_stake.as_ref(),
                        &retained_all,
                        &mut weight,
                    )?;
                }

                Self::recycle_or_burn_tao(&coldkey, swap_cost.into())?;
                weight.saturating_accrue(T::DbWeight::get().reads_writes(0, 2));

                Self::perform_hotkey_swap_on_all_subnets_prepared(
                    old_hotkey,
                    new_hotkey,
                    &coldkey,
                    &mut weight,
                    keep_stake,
                    prepared_stake.as_ref(),
                    &retained_all,
                )?;

                let stake_move_cooldown_until =
                    block.saturating_add(T::HotkeySwapOnSubnetInterval::get());
                for netuid in &moved_stake_netuids {
                    StakeMoveCooldownUntil::<T>::insert(
                        *netuid,
                        new_hotkey,
                        stake_move_cooldown_until,
                    );
                    weight.saturating_accrue(T::DbWeight::get().writes(1));
                }

                for netuid in cooldown_netuids.iter() {
                    Self::record_hotkey_swap_on_netuid(
                        *netuid,
                        &coldkey,
                        old_hotkey,
                        new_hotkey,
                        block,
                        &mut weight,
                    );
                }
                for netuid in residual_collateral_netuids.iter() {
                    Self::record_hotkey_swap_lineage(*netuid, old_hotkey, new_hotkey);
                    weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 3));
                }

                // Child relations followed the hotkey; a `keep_stake` swap leaves the new
                // hotkey without the stake that qualified them, and the old hotkey may have
                // dropped below the threshold too.
                Self::queue_childkey_threshold_check(new_hotkey);
                Self::queue_childkey_threshold_check(old_hotkey);

                Self::deposit_event(Event::HotkeySwapped {
                    coldkey,
                    old_hotkey: old_hotkey.clone(),
                    new_hotkey: new_hotkey.clone(),
                });

                if !keep_stake {
                    return Ok(None.into());
                }
                let declared = Self::swap_hotkey_v2_dispatch_weight(old_hotkey, &None, keep_stake);
                let actual = Weight::from_parts(
                    weight.ref_time().min(declared.ref_time()),
                    weight.proof_size().min(declared.proof_size()),
                );
                Ok(Some(actual).into())
            })();

            match result {
                Ok(info) => TransactionOutcome::Commit(Ok(info)),
                Err(e) => TransactionOutcome::Rollback(Err(e)),
            }
        })
    }

    /// Performs the hotkey swap operation, transferring all associated data and state from the old hotkey to the new hotkey.
    ///
    /// This function executes a series of steps to ensure a complete transfer of all relevant information:
    /// 1. Swaps the owner of the hotkey.
    /// 2. Updates the list of owned hotkeys for the coldkey.
    /// 3. Transfers the total hotkey stake.
    /// 4. Moves all stake-related data for the interval.
    /// 5. Updates the last transaction block for the new hotkey.
    /// 6. Transfers the delegate take information.
    /// 7. Updates delegate information.
    /// 8. For each subnet:
    ///    - Updates network membership status.
    ///    - Transfers UID and key information.
    ///    - Moves Prometheus data.
    ///    - Updates axon information.
    ///    - Transfers weight commits.
    ///    - Updates loaded emission data.
    /// 9. Transfers all stake information, including updating staking hotkeys for each coldkey.
    ///
    /// Throughout the process, the function accumulates the computational weight of operations performed.
    ///
    /// # Arguments
    /// * `old_hotkey`: The AccountId of the current hotkey to be replaced.
    /// * `new_hotkey`: The AccountId of the new hotkey to replace the old one.
    /// * `coldkey`: The AccountId of the coldkey that owns both hotkeys.
    /// * `weight`: A mutable reference to the Weight, updated as operations are performed.
    ///
    /// # Returns
    /// * `DispatchResult`: Ok(()) if the swap was successful, or an error if any operation failed.
    ///
    /// # Note
    /// This function performs extensive storage reads and writes, which can be computationally expensive.
    /// The accumulated weight should be carefully considered in the context of block limits.
    pub fn perform_hotkey_swap_on_all_subnets(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        weight: &mut Weight,
        keep_stake: bool,
    ) -> DispatchResult {
        Self::ensure_hotkey_owner_policy(coldkey, old_hotkey)?;
        Self::ensure_hotkey_owner_policy(coldkey, new_hotkey)?;
        weight.saturating_accrue(Self::hotkey_owner_policy_weight().saturating_mul(2));
        let prepared_stake = if keep_stake {
            None
        } else {
            Some(Self::prepare_hotkey_stake(old_hotkey))
        };

        let retained_all = if keep_stake {
            BTreeSet::new()
        } else {
            Self::retained_swap_stakers_all_subnets(
                old_hotkey,
                new_hotkey,
                coldkey,
                prepared_stake.as_ref(),
            )
        };

        Self::perform_hotkey_swap_on_all_subnets_prepared(
            old_hotkey,
            new_hotkey,
            coldkey,
            weight,
            keep_stake,
            prepared_stake.as_ref(),
            &retained_all,
        )
    }

    fn perform_hotkey_swap_on_all_subnets_prepared(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        weight: &mut Weight,
        keep_stake: bool,
        prepared_stake: Option<&PreparedHotkeyStake<T::AccountId>>,
        retained: &BTreeSet<T::AccountId>,
    ) -> DispatchResult {
        // 2. Swap the stake locks
        let (reads, writes, lending) = Self::swap_hotkey_locks_except_with_keep_stake(
            old_hotkey, new_hotkey, retained, keep_stake,
        );
        weight.saturating_accrue(T::DbWeight::get().reads_writes(reads, writes));
        weight.saturating_accrue(lending);

        let all_netuids = Self::get_all_subnet_netuids();
        let active_netuids: BTreeSet<NetUid> = all_netuids.iter().copied().collect();
        let retain_old_owner = keep_stake
            || !retained.is_empty()
            || prepared_stake.is_some_and(|p| {
                p.moved_netuids
                    .iter()
                    .any(|n| !active_netuids.contains(n) || Self::lending_is_dissolving(*n))
            })
            || DissolveCleanupQueue::<T>::get().into_iter().any(|n| {
                LockingColdkeys::<T>::iter_key_prefix((n, old_hotkey))
                    .next()
                    .is_some()
            })
            || NetworkRegistrationQueue::<T>::get()
                .iter()
                .any(|info| info.hotkey == *old_hotkey);

        // 3. Swap owner.
        // Owner( hotkey ) -> coldkey -- the coldkey that owns the hotkey.
        // Retained or unmoved stake/locks still need the old hotkey's account and owner.
        if !retain_old_owner {
            Owner::<T>::remove(old_hotkey);
        }
        Owner::<T>::insert(new_hotkey, coldkey);
        weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 1));

        // 4. Swap OwnedHotkeys.
        // OwnedHotkeys( coldkey ) -> Vec<hotkey> -- the hotkeys that the coldkey owns.
        let mut hotkeys = OwnedHotkeys::<T>::get(coldkey);
        // Add the new key if needed.
        if !hotkeys.contains(new_hotkey) {
            hotkeys.push(new_hotkey.clone());
        }

        // 5. Retire the old key only when all of its stake and locks moved too.
        if !retain_old_owner {
            hotkeys.retain(|hk| *hk != *old_hotkey);
        }
        OwnedHotkeys::<T>::insert(coldkey, hotkeys);

        weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 1));

        // 6. execute the hotkey swap on all subnets
        let mut auto_stake_subnets =
            (!keep_stake).then(|| Self::auto_stake_subnets_for_hotkey(old_hotkey));
        for netuid in all_netuids {
            let stake_coldkeys = prepared_stake
                .and_then(|prepared| prepared.coldkeys_by_netuid.get(&netuid))
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            Self::perform_hotkey_swap_on_one_subnet_prepared(
                old_hotkey,
                new_hotkey,
                weight,
                netuid,
                keep_stake,
                stake_coldkeys,
                retained,
                true,
                &mut auto_stake_subnets,
            )?;
        }

        // 7. Swap LastTxBlock
        // LastTxBlock( hotkey ) --> u64 -- the last transaction block for the hotkey.
        Self::remove_last_tx_block(old_hotkey);
        weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));

        // 8-9. Keep old hotkey's take cooldowns whenever stake remains on it.
        if !retain_old_owner {
            Self::remove_last_tx_block_delegate_take(old_hotkey);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));

            Self::remove_last_tx_block_childkey(old_hotkey);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        }

        // 10. Swap delegates.
        // When `keep_stake` is true, stake remains on `old_hotkey` so leave its delegate take
        // intact. When moving stake while retaining some stakers on `old_hotkey`, copy the take
        // to `new_hotkey` without resetting `old_hotkey` to `DefaultDelegateTake`. If
        // `new_hotkey` already has an explicit take, keep the lower take so swapping onto an
        // existing hotkey can never raise take instantaneously for its stakers.
        if !keep_stake && Delegates::<T>::contains_key(old_hotkey) {
            let old_delegate_take = Delegates::<T>::get(old_hotkey);
            if !retain_old_owner {
                Delegates::<T>::remove(old_hotkey);
            }
            let merged_take = if Delegates::<T>::contains_key(new_hotkey) {
                old_delegate_take.min(Delegates::<T>::get(new_hotkey))
            } else {
                old_delegate_take
            };
            Delegates::<T>::insert(new_hotkey, merged_take);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(3, 2));
        }

        // 11. Alphas already update in perform_hotkey_swap_on_one_subnet
        // Update the StakingHotkeys for the case where hotkey staked by multiple coldkeys.
        if let Some(prepared_stake) = prepared_stake {
            for (coldkey, netuid, alpha_share) in &prepared_stake.positions {
                // Swap StakingHotkeys only for stake that actually moved. Retained holders
                // and dissolving/unlisted subnets keep their stake on `old_hotkey`.
                if alpha_share.is_zero()
                    || retained.contains(coldkey)
                    || !active_netuids.contains(netuid)
                    || Self::lending_is_dissolving(*netuid)
                {
                    continue;
                }
                let mut staking_hotkeys = StakingHotkeys::<T>::get(coldkey);
                weight.saturating_accrue(T::DbWeight::get().reads(1));
                if staking_hotkeys.contains(old_hotkey) {
                    // Keep `old_hotkey` listed while any lending position, remaining
                    // (e.g. dissolving-subnet) stake, or auto-stake destination uses it.
                    let keep_old = T::Lending::uses_staking_hotkey(coldkey, old_hotkey)
                        || Self::alpha_iter_prefix((old_hotkey, coldkey))
                            .any(|(_, s)| !s.is_zero())
                        || AutoStakeDestination::<T>::iter_prefix(coldkey)
                            .any(|(_, target)| target == *old_hotkey);
                    weight.saturating_accrue(T::DbWeight::get().reads(1));
                    staking_hotkeys
                        .retain(|hk| (*hk != *old_hotkey || keep_old) && *hk != *new_hotkey);
                    if !staking_hotkeys.contains(new_hotkey) {
                        staking_hotkeys.push(new_hotkey.clone());
                    }
                    StakingHotkeys::<T>::insert(coldkey, staking_hotkeys);
                    weight.saturating_accrue(T::DbWeight::get().writes(1));
                }
            }
        }

        // Return successful after swapping all the relevant terms.
        Ok(())
    }

    #[allow(unused)]
    fn swap_hotkey_on_subnet(
        coldkey: &T::AccountId,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: NetUid,
        init_weight: Weight,
        keep_stake: bool,
        prepared_stake: Option<&PreparedHotkeyStake<T::AccountId>>,
    ) -> DispatchResultWithPostInfo {
        // 1. Ensure coldkey not swap hotkey too frequently on this subnet.
        // Mirror the all-subnets path: only enforce when a prior swap was recorded.
        // A first swap (default 0) must not be gated by chain age / interval size —
        // otherwise young clones and fresh coldkeys fail with
        // `HotKeySwapOnSubnetIntervalNotPassed` whenever `interval >= block`.
        let mut weight = init_weight;
        let block: u64 = Self::get_current_block_as_u64();
        let hotkey_swap_interval = T::HotkeySwapOnSubnetInterval::get();
        let last_hotkey_swap_block = LastHotkeySwapOnNetuid::<T>::get(netuid, coldkey);

        if last_hotkey_swap_block != 0 {
            ensure!(
                last_hotkey_swap_block.saturating_add(hotkey_swap_interval) < block,
                Error::<T>::HotKeySwapOnSubnetIntervalNotPassed
            );
        }
        weight.saturating_accrue(T::DbWeight::get().reads_writes(3, 0));

        // 2. Ensure the hotkey not registered on the network before.
        ensure!(
            !Self::is_hotkey_registered_on_specific_network(new_hotkey, netuid),
            Error::<T>::HotKeyAlreadyRegisteredInSubNet
        );

        weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 0));

        // 3. Get the cost for swapping the key on the subnet
        let swap_cost = Self::get_key_swap_on_subnet_cost();
        log::debug!("Swap cost in subnet {netuid:?}: {swap_cost:?}");
        weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 0));

        // 4. Ensure the coldkey has enough balance to pay for the swap
        ensure!(
            Self::can_remove_balance_from_coldkey_account(coldkey, swap_cost),
            Error::<T>::NotEnoughBalanceToPaySwapHotKey
        );

        let retained =
            Self::retained_swap_stakers(old_hotkey, new_hotkey, netuid, coldkey, prepared_stake);
        if !keep_stake && netuid == NetUid::ROOT {
            Self::ensure_root_swap_within_bounds(
                old_hotkey,
                prepared_stake,
                &retained,
                &mut weight,
            )?;
        }

        // 5. Remove the swap cost from the coldkey's account + Recycle the tokens
        Self::recycle_or_burn_tao(coldkey, swap_cost)?;
        weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 1));

        // 7. Swap owner.
        // Owner( hotkey ) -> coldkey -- the coldkey that owns the hotkey.
        // Owner::<T>::remove(old_hotkey);
        // Route through set_hotkey_owner so reserved coldkey-swap destinations
        // stay protected (check_swap_hotkey already refused; defense in depth).
        Self::set_hotkey_owner(coldkey, new_hotkey)?;
        weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 1));

        // 8. Swap OwnedHotkeys.
        // OwnedHotkeys( coldkey ) -> Vec<hotkey> -- the hotkeys that the coldkey owns.
        let mut hotkeys = OwnedHotkeys::<T>::get(coldkey);
        // Add the new key if needed.
        if !hotkeys.contains(new_hotkey) {
            hotkeys.push(new_hotkey.clone());
            OwnedHotkeys::<T>::insert(coldkey, hotkeys);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 1));
        }

        // 8b. When a single-subnet swap moves third-party delegators onto `new_hotkey`,
        // merge `Delegates` via `min` (matching all-subnets swaps) so swapping can never raise
        // take instantaneously or jump to `DefaultDelegateTake` without stranding delegators.
        if !keep_stake && Delegates::<T>::contains_key(old_hotkey) {
            let escrow = Self::get_beta_escrow_account_id();
            let third_party_moves =
                prepared_stake.is_some_and(|p| {
                    p.positions.iter().any(|(ck, n, a)| {
                        *n == netuid
                            && !a.is_zero()
                            && ck != coldkey
                            && (netuid.is_root() || ck != &escrow)
                            && !retained.contains(ck)
                    })
                }) || AutoStakeDestinationColdkeys::<T>::get(old_hotkey, netuid)
                    .iter()
                    .any(|ck| ck != coldkey && !retained.contains(ck))
                    || LockingColdkeys::<T>::iter_key_prefix((netuid, old_hotkey))
                        .any(|ck| ck != *coldkey && !retained.contains(&ck));
            if third_party_moves {
                let old_take = Delegates::<T>::get(old_hotkey);
                let merged_take = if Delegates::<T>::contains_key(new_hotkey) {
                    old_take.min(Delegates::<T>::get(new_hotkey))
                } else {
                    old_take
                };
                Delegates::<T>::insert(new_hotkey, merged_take);
                weight.saturating_accrue(T::DbWeight::get().reads_writes(3, 1));
            }
        }

        // 9. Swap the stake locks
        let (reads, writes, lending) = Self::swap_hotkey_locks_on_subnet_except_with_keep_stake(
            old_hotkey, new_hotkey, netuid, &retained, keep_stake,
        );
        weight.saturating_accrue(T::DbWeight::get().reads_writes(reads, writes));
        weight.saturating_accrue(lending);

        // 10. Perform the hotkey swap using the preflight snapshot.
        let mut auto_stake_subnets =
            (!keep_stake).then(|| Self::auto_stake_subnets_for_hotkey(old_hotkey));
        let stake_coldkeys = prepared_stake
            .and_then(|prepared| prepared.coldkeys_by_netuid.get(&netuid))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        Self::perform_hotkey_swap_on_one_subnet_prepared(
            old_hotkey,
            new_hotkey,
            &mut weight,
            netuid,
            keep_stake,
            stake_coldkeys,
            &retained,
            false,
            &mut auto_stake_subnets,
        )?;

        if prepared_stake.is_some_and(|prepared| prepared.moved_netuids.contains(&netuid)) {
            StakeMoveCooldownUntil::<T>::insert(
                netuid,
                new_hotkey,
                block.saturating_add(hotkey_swap_interval),
            );
            weight.saturating_accrue(T::DbWeight::get().writes(1));
        }

        // 10. Record cooldown + lineage for the HotkeySwapOnSubnetInterval gate.
        Self::record_hotkey_swap_on_netuid(
            netuid,
            coldkey,
            old_hotkey,
            new_hotkey,
            block,
            &mut weight,
        );

        // 11. Child relations followed the hotkey; a `keep_stake` swap leaves the new hotkey
        // without the stake that qualified them, and the old hotkey may have dropped below
        // the threshold too.
        Self::queue_childkey_threshold_check(new_hotkey);
        Self::queue_childkey_threshold_check(old_hotkey);

        // 12. Emit an event for the hotkey swap
        Self::deposit_event(Event::HotkeySwappedOnSubnet {
            coldkey: coldkey.clone(),
            old_hotkey: old_hotkey.clone(),
            new_hotkey: new_hotkey.clone(),
            netuid,
        });

        if !keep_stake {
            return Ok(None.into());
        }
        let declared = Self::swap_hotkey_v2_dispatch_weight(old_hotkey, &Some(netuid), keep_stake);
        let actual = Weight::from_parts(
            weight.ref_time().min(declared.ref_time()),
            weight.proof_size().min(declared.proof_size()),
        );
        Ok(Some(actual).into())
    }

    // do hotkey swap public part for both swap all subnets and just swap one subnet
    pub fn perform_hotkey_swap_on_one_subnet(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        weight: &mut Weight,
        netuid: NetUid,
        keep_stake: bool,
    ) -> DispatchResult {
        let prepared_stake = if keep_stake {
            None
        } else {
            Some(Self::prepare_hotkey_stake(old_hotkey))
        };
        let stake_coldkeys = prepared_stake
            .as_ref()
            .and_then(|prepared| prepared.coldkeys_by_netuid.get(&netuid))
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let swapping_coldkey = Owner::<T>::get(old_hotkey);
        let retained = Self::retained_swap_stakers(
            old_hotkey,
            new_hotkey,
            netuid,
            &swapping_coldkey,
            prepared_stake.as_ref(),
        );

        let mut auto_stake_subnets =
            (!keep_stake).then(|| Self::auto_stake_subnets_for_hotkey(old_hotkey));
        Self::perform_hotkey_swap_on_one_subnet_prepared(
            old_hotkey,
            new_hotkey,
            weight,
            netuid,
            keep_stake,
            stake_coldkeys,
            &retained,
            false,
            &mut auto_stake_subnets,
        )
    }

    fn retained_swap_stakers_all_subnets(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        swapping_coldkey: &T::AccountId,
        prepared: Option<&PreparedHotkeyStake<T::AccountId>>,
    ) -> BTreeSet<T::AccountId> {
        let all_netuids = Self::get_all_subnet_netuids();
        let active_netuids: BTreeSet<NetUid> = all_netuids.iter().copied().collect();
        let mut candidates: BTreeSet<_> = prepared
            .into_iter()
            .flat_map(|p| p.positions.iter())
            .filter(|(_, n, a)| {
                !a.is_zero() && active_netuids.contains(n) && !Self::lending_is_dissolving(*n)
            })
            .map(|(ck, _, _)| ck.clone())
            .collect();
        if prepared.is_some() {
            for netuid in all_netuids {
                if Self::lending_is_dissolving(netuid) {
                    continue;
                }
                candidates.extend(AutoStakeDestinationColdkeys::<T>::get(old_hotkey, netuid));
                candidates.extend(
                    LockingColdkeys::<T>::iter_key_prefix((netuid, old_hotkey)).filter(|ck| {
                        T::Lending::buy_long_uses_hotkey(ck, netuid, old_hotkey)
                            || T::Lending::buy_long_lock_hotkey(ck, netuid).as_ref()
                                == Some(old_hotkey)
                    }),
                );
            }
        }
        candidates
            .into_iter()
            .filter(|ck| {
                !Self::hotkey_swap_all_subnets_stake_can_follow(
                    ck,
                    old_hotkey,
                    new_hotkey,
                    swapping_coldkey,
                )
            })
            .collect()
    }

    fn retained_swap_stakers(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: NetUid,
        swapping_coldkey: &T::AccountId,
        prepared: Option<&PreparedHotkeyStake<T::AccountId>>,
    ) -> BTreeSet<T::AccountId> {
        let mut candidates: BTreeSet<_> = prepared
            .into_iter()
            .flat_map(|p| p.positions.iter())
            .filter(|(_, n, a)| *n == netuid && !a.is_zero())
            .map(|(ck, _, _)| ck.clone())
            .collect();
        if prepared.is_some() {
            candidates.extend(AutoStakeDestinationColdkeys::<T>::get(old_hotkey, netuid));
            candidates.extend(
                LockingColdkeys::<T>::iter_key_prefix((netuid, old_hotkey)).filter(|ck| {
                    T::Lending::buy_long_uses_hotkey(ck, netuid, old_hotkey)
                        || T::Lending::buy_long_lock_hotkey(ck, netuid).as_ref() == Some(old_hotkey)
                }),
            );
        }
        candidates
            .into_iter()
            .filter(|ck| {
                !Self::hotkey_swap_stake_can_follow(
                    ck,
                    old_hotkey,
                    new_hotkey,
                    netuid,
                    swapping_coldkey,
                )
            })
            .collect()
    }

    fn auto_stake_subnets_for_hotkey(
        hotkey: &T::AccountId,
    ) -> BTreeMap<T::AccountId, BTreeSet<NetUid>> {
        let mut by_coldkey: BTreeMap<T::AccountId, BTreeSet<NetUid>> = BTreeMap::new();
        for (netuid, coldkeys) in AutoStakeDestinationColdkeys::<T>::iter_prefix(hotkey) {
            for coldkey in coldkeys {
                by_coldkey.entry(coldkey).or_default().insert(netuid);
            }
        }
        by_coldkey
    }

    #[allow(clippy::too_many_arguments)]
    fn perform_hotkey_swap_on_one_subnet_prepared(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        weight: &mut Weight,
        netuid: NetUid,
        keep_stake: bool,
        stake_coldkeys: &[T::AccountId],
        retained: &BTreeSet<T::AccountId>,
        rename_all: bool,
        auto_stake_subnets: &mut Option<BTreeMap<T::AccountId, BTreeSet<NetUid>>>,
    ) -> DispatchResult {
        // 3. Swap all subnet specific info.

        // 3.1 Remove the previous hotkey and insert the new hotkey from membership.
        // IsNetworkMember( hotkey, netuid ) -> bool -- is the hotkey a subnet member.
        let is_network_member = IsNetworkMember::<T>::take(old_hotkey, netuid);
        if is_network_member {
            IsNetworkMember::<T>::insert(new_hotkey, netuid, true);
        }
        weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));

        // 3.2 Swap Uids + Keys.
        // Keys( netuid, hotkey ) -> uid -- the uid the hotkey has in the network if it is a member.
        // Uids( netuid, hotkey ) -> uid -- the uids that the hotkey has.
        if is_network_member {
            // 3.2.1 Swap the UIDS
            if let Ok(old_uid) = Uids::<T>::try_get(netuid, old_hotkey) {
                Uids::<T>::remove(netuid, old_hotkey);
                Uids::<T>::insert(netuid, new_hotkey, old_uid);
                weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));

                // 3.2.2 Swap the keys.
                Keys::<T>::insert(netuid, old_uid, new_hotkey.clone());
                weight.saturating_accrue(T::DbWeight::get().reads_writes(0, 1));
            }
        }

        // 3.2.3 Whatever follows the root slot, such as a block of the validator's basket,
        // moves with it, whatever stake moves.
        if netuid.is_root() {
            T::Lending::on_root_slot_swap(old_hotkey, new_hotkey);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        }

        // 3.3 Swap Prometheus.
        // Prometheus( netuid, hotkey ) -> prometheus -- the prometheus data that a hotkey has in the network.
        if is_network_member
            && let Ok(old_prometheus_info) = Prometheus::<T>::try_get(netuid, old_hotkey)
        {
            Prometheus::<T>::remove(netuid, old_hotkey);
            Prometheus::<T>::insert(netuid, new_hotkey, old_prometheus_info);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        }

        // 3.4. Swap axons.
        // Axons( netuid, hotkey ) -> axon -- the axon that the hotkey has.
        if is_network_member && let Ok(old_axon_info) = Axons::<T>::try_get(netuid, old_hotkey) {
            Axons::<T>::remove(netuid, old_hotkey);
            Axons::<T>::insert(netuid, new_hotkey, old_axon_info);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        }

        // 3.5. Drop pending hash commits made by the old hotkey. Their hashes bind
        // the signing account, so the new hotkey cannot reveal them and must recommit.
        // Leave any commits already signed by the new hotkey untouched.
        if is_network_member {
            let mechanism_count = MechanismCountCurrent::<T>::get(netuid);
            weight.saturating_accrue(T::DbWeight::get().reads(1));
            for mecid in 0..mechanism_count.into() {
                let netuid_index = Self::get_mechanism_storage_index(netuid, MechId::from(mecid));
                weight.saturating_accrue(T::DbWeight::get().reads(1));
                if WeightCommits::<T>::contains_key(netuid_index, old_hotkey) {
                    WeightCommits::<T>::remove(netuid_index, old_hotkey);
                    weight.saturating_accrue(T::DbWeight::get().writes(1));
                }
            }
        }

        // 3.6. Purge legacy commitment rows for `old_hotkey`, move channel commitments,
        // and revoke mechanism weight delegate grants made by the old signer.
        if is_network_member {
            T::CommitmentsInterface::swap_neuron(netuid, old_hotkey, new_hotkey);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(3, 7));
            for hotkey in [old_hotkey, new_hotkey] {
                if Self::mech_weight_delegate_lifecycle_pending(netuid, hotkey)
                    || MechWeightDelegateTargets::<T>::iter_key_prefix((netuid, hotkey))
                        .next()
                        .is_some()
                {
                    Self::purge_mech_weight_delegates(netuid, hotkey, None);
                }
            }
        }

        // 3.7. Swap the subnet loaded emission.
        // LoadedEmission( netuid ) --> Vec<(hotkey, u64)> -- the loaded emission for the subnet.
        if is_network_member && let Some(mut old_loaded_emission) = LoadedEmission::<T>::get(netuid)
        {
            for emission in old_loaded_emission.iter_mut() {
                if emission.0 == *old_hotkey {
                    emission.0 = new_hotkey.clone();
                }
            }
            LoadedEmission::<T>::remove(netuid);
            LoadedEmission::<T>::insert(netuid, old_loaded_emission);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        }

        // 3.7. Swap neuron TLS certificates.
        // NeuronCertificates( netuid, hotkey ) -> Vec<u8> -- the neuron certificate for the hotkey.
        if is_network_member
            && let Ok(old_neuron_certificates) =
                NeuronCertificates::<T>::try_get(netuid, old_hotkey)
        {
            NeuronCertificates::<T>::remove(netuid, old_hotkey);
            NeuronCertificates::<T>::insert(netuid, new_hotkey, old_neuron_certificates);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        }

        // 3.8. Swap ChildkeyTake.
        // ChildkeyTake( hotkey, netuid ) --> u16 -- the per-subnet childkey take for the hotkey.
        // Only migrate when an explicit value exists, to preserve the storage default
        // semantics (don't materialize a floor value for hotkeys that never set a take).
        // `take` reads + removes the old row in one operation, avoiding orphaned storage.
        if ChildkeyTake::<T>::contains_key(old_hotkey, netuid) {
            let childkey_take = ChildkeyTake::<T>::take(old_hotkey, netuid);
            ChildkeyTake::<T>::insert(new_hotkey, netuid, childkey_take);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        } else if ChildkeyTake::<T>::contains_key(new_hotkey, netuid) {
            // Preserve `old_hotkey`'s default/unset take rather than silently inheriting a
            // higher pre-existing take on `new_hotkey`.
            ChildkeyTake::<T>::remove(new_hotkey, netuid);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 1));
        }
        // Migrate the active per-subnet `SetChildkeyTake` cooldown via `max` so swapping onto
        // a fresh or pre-existing hotkey never resets the childkey take rate limit.
        let childkey_tx = TransactionType::SetChildkeyTake;
        let merged_ck_block = childkey_tx
            .last_block_on_subnet::<T>(old_hotkey, netuid)
            .max(childkey_tx.last_block_on_subnet::<T>(new_hotkey, netuid));
        if merged_ck_block != 0 {
            childkey_tx.set_last_block_on_subnet::<T>(new_hotkey, netuid, merged_ck_block);
        }
        weight.saturating_accrue(T::DbWeight::get().reads_writes(2, 1));

        // 3.9. Swap miner registration collateral (no-op when none).
        // `keep_stake` with standing collateral is rejected earlier; when
        // `keep_stake` is false, the bond follows the UID. Ownership may
        // already have moved off `old_hotkey`, so read the coldkey from the
        // new hotkey.
        if !keep_stake {
            let owner = Owner::<T>::get(new_hotkey);
            if retained.contains(&owner) {
                weight.saturating_accrue(T::DbWeight::get().reads(1));
                ensure!(
                    !Self::has_miner_collateral(old_hotkey, &owner, Some(netuid)),
                    Error::<T>::KeepStakeBlockedByCollateral
                );
            } else {
                Self::swap_miner_collateral(old_hotkey, new_hotkey, &owner, netuid)?;
                weight.saturating_accrue(T::DbWeight::get().reads_writes(5, 4));
            }
        }

        // 3.10. Swap the service.
        // Services( netuid, hotkey ) -> service info -- where the hotkey describes its services.
        if is_network_member && let Ok(old_service) = Services::<T>::try_get(netuid, old_hotkey) {
            Services::<T>::remove(netuid, old_hotkey);
            Services::<T>::insert(netuid, new_hotkey, old_service);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        }

        // 3.11. Move the coldkey's gamma deposit, so the old hotkey no longer spends it.
        weight.saturating_accrue(T::DbWeight::get().reads(1));
        if Self::swap_hotkey_gamma_deposit(
            netuid,
            old_hotkey,
            new_hotkey,
            &Owner::<T>::get(new_hotkey),
        )? {
            weight.saturating_accrue(T::DbWeight::get().reads_writes(7, 4));
        }

        // 4. Swap ChildKeys.
        // 5. Swap ParentKeys.
        // 6. Swap PendingChildKeys.
        Self::parent_child_swap_hotkey(old_hotkey, new_hotkey, netuid, weight)?;

        // Also check for others with our hotkey as a child.
        // Drop any pending entry already invalidated by a disassociation rather than
        // rewriting `old_hotkey` to `new_hotkey` (which would bypass `HotkeyDisassociatedAt`).
        let mut stale_parents = Vec::new();
        let mut updated_pending = Vec::new();
        for (hotkey, (children, cool_down_block)) in PendingChildKeys::<T>::iter_prefix(netuid) {
            weight.saturating_accrue(T::DbWeight::get().reads(1));

            if children.iter().any(|(_, child)| *child == *old_hotkey) {
                let scheduled_at =
                    TransactionType::SetChildren.last_block_on_subnet::<T>(&hotkey, netuid);
                let children_reads = children.len() as u64;
                weight.saturating_accrue(
                    T::DbWeight::get().reads(1u64.saturating_add(children_reads)),
                );
                if Self::pending_children_invalidated_by_disassociation(&children, scheduled_at) {
                    stale_parents.push(hotkey);
                } else {
                    let mut moved_props = Vec::new();
                    let mut new_children = Vec::with_capacity(children.len());
                    for (prop, child) in children {
                        if child == *old_hotkey {
                            moved_props.push(prop);
                        } else {
                            new_children.push((prop, child));
                        }
                    }
                    for prop in moved_props {
                        new_children.push((prop, new_hotkey.clone())); // Keep the proportion.
                    }
                    updated_pending.push((hotkey, new_children, cool_down_block));
                }
            }
        }
        for hotkey in stale_parents {
            PendingChildKeys::<T>::remove(netuid, hotkey);
            weight.saturating_accrue(T::DbWeight::get().writes(1));
        }
        for (hotkey, new_children, cool_down_block) in updated_pending {
            PendingChildKeys::<T>::remove(netuid, hotkey.clone());
            PendingChildKeys::<T>::insert(netuid, hotkey, (new_children, cool_down_block));
            weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
        }

        // 6.4 Swap AutoStakeDestination
        if let Ok(old_auto_stake_coldkeys) =
            AutoStakeDestinationColdkeys::<T>::try_get(old_hotkey, netuid)
        {
            // Move the vector from old hotkey to new hotkey.
            let mut moved = AutoStakeDestinationColdkeys::<T>::get(new_hotkey, netuid);
            let mut stayed = Vec::new();
            for coldkey in &old_auto_stake_coldkeys {
                if keep_stake || retained.contains(coldkey) {
                    stayed.push(coldkey.clone());
                    continue;
                }
                AutoStakeDestination::<T>::insert(coldkey, netuid, new_hotkey);
                if let Some(by_coldkey) = auto_stake_subnets.as_mut()
                    && let Some(subnets) = by_coldkey.get_mut(coldkey)
                {
                    subnets.remove(&netuid);
                    if subnets.is_empty() {
                        by_coldkey.remove(coldkey);
                    }
                }
                StakingHotkeys::<T>::mutate(coldkey, |hotkeys| {
                    let needs_split = if rename_all {
                        Self::hotkey_swap_all_subnets_needs_split(coldkey, old_hotkey)
                    } else {
                        Self::hotkey_swap_needs_split(coldkey, old_hotkey, netuid)
                    };
                    if !needs_split {
                        hotkeys.retain(|hk| hk != old_hotkey);
                    }
                    if !hotkeys.contains(new_hotkey) {
                        hotkeys.push(new_hotkey.clone());
                    }
                });
                if !moved.contains(coldkey) {
                    moved.push(coldkey.clone());
                }
            }
            AutoStakeDestinationColdkeys::<T>::remove(old_hotkey, netuid);
            if !stayed.is_empty() {
                AutoStakeDestinationColdkeys::<T>::insert(old_hotkey, netuid, stayed);
            }
            AutoStakeDestinationColdkeys::<T>::insert(new_hotkey, netuid, moved);
        }

        // 7. Swap SubnetOwnerHotkey
        // SubnetOwnerHotkey( netuid ) --> hotkey -- the hotkey that is the owner of the subnet.
        if let Ok(old_subnet_owner_hotkey) = SubnetOwnerHotkey::<T>::try_get(netuid) {
            weight.saturating_accrue(T::DbWeight::get().reads(1));
            if old_subnet_owner_hotkey == *old_hotkey {
                Self::set_subnet_owner_hotkey(netuid, new_hotkey)?;
                weight.saturating_accrue(T::DbWeight::get().writes(1));
            }
        }

        // 8. Swap dividend records
        if !keep_stake {
            // 8.1 Swap TotalHotkeyAlphaLastEpoch
            let old_alpha = TotalHotkeyAlphaLastEpoch::<T>::take(old_hotkey, netuid);
            let new_total_hotkey_alpha = TotalHotkeyAlphaLastEpoch::<T>::get(new_hotkey, netuid);
            let merged_alpha = old_alpha.saturating_add(new_total_hotkey_alpha);
            if merged_alpha.is_zero() {
                TotalHotkeyAlphaLastEpoch::<T>::remove(new_hotkey, netuid);
            } else {
                TotalHotkeyAlphaLastEpoch::<T>::insert(new_hotkey, netuid, merged_alpha);
            }
            weight.saturating_accrue(T::DbWeight::get().reads_writes(2, 2));

            // 8.2 Swap AlphaDividendsPerSubnet
            let old_hotkey_alpha_dividends = AlphaDividendsPerSubnet::<T>::get(netuid, old_hotkey);
            let new_hotkey_alpha_dividends = AlphaDividendsPerSubnet::<T>::get(netuid, new_hotkey);
            AlphaDividendsPerSubnet::<T>::remove(netuid, old_hotkey);
            AlphaDividendsPerSubnet::<T>::insert(
                netuid,
                new_hotkey,
                old_hotkey_alpha_dividends.saturating_add(new_hotkey_alpha_dividends),
            );
            weight.saturating_accrue(T::DbWeight::get().reads_writes(2, 2));

            // 8.3 Swap TaoDividendsPerSubnet
            // Tao dividends were removed

            // 8.4 Swap VotingPower
            // VotingPower( netuid, hotkey ) --> u64 -- the voting power EMA for the hotkey.
            Self::swap_voting_power_for_hotkey(old_hotkey, new_hotkey, netuid);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(2, 2));

            // The beta escrow's basket positions are tied to the validator's root identity, not
            // to per-subnet membership. Skip it here and migrate baskets atomically in the root
            // branch below, so a non-root single-subnet swap never moves a basket out from under
            // its (unchanged) root accounting.
            let beta_escrow = Self::get_beta_escrow_account_id();

            // Move only the positions prepared for this subnet. The V1/V2
            // prefixes were already scanned and deduplicated once during preflight.
            for coldkey in stake_coldkeys {
                if *coldkey == beta_escrow {
                    continue;
                }
                if retained.contains(coldkey) {
                    // Rebase to zero claimant base before moving the root fund: its
                    // watermark becomes a negative, independently claimable credit.
                    if netuid.is_root() {
                        let stake = Self::get_stake_for_hotkey_and_coldkey_on_subnet(
                            old_hotkey,
                            coldkey,
                            NetUid::ROOT,
                        )
                        .to_u64();
                        Self::rebase_deferred_dividends(
                            old_hotkey,
                            coldkey,
                            i128::from(stake).saturating_neg(),
                        )?;
                        let gross = Self::get_basket_claimable_shares(old_hotkey, coldkey)
                            .saturating_to_num::<i128>();
                        BasketClaimed::<T>::mutate(old_hotkey, coldkey, |claimed| {
                            *claimed = claimed.saturating_sub(gross)
                        });
                        if BasketClaimed::<T>::get(old_hotkey, coldkey) < 0
                            || DeferredBasketDebts::<T>::contains_key(old_hotkey, coldkey)
                            || DeferredBasketCashClaimed::<T>::get(old_hotkey, coldkey) < 0
                        {
                            HotkeySwapBasketCredits::<T>::insert(coldkey, old_hotkey, ());
                        }
                    }
                    Self::deposit_event(Event::HotkeySwapStakeRetained {
                        coldkey: coldkey.clone(),
                        old_hotkey: old_hotkey.clone(),
                        new_hotkey: new_hotkey.clone(),
                        netuid,
                    });
                    continue;
                }
                // Reserve the rename before crediting the destination. Even at
                // the overall cap the list never temporarily grows to 257 entries.
                // Never overwrite `old_hotkey` in place while a non-moving lending
                // position (e.g. open `LongPositions` or unlocked `BuyLongPositions`)
                // still references `old_hotkey`.
                let needs_split = if rename_all {
                    Self::hotkey_swap_all_subnets_needs_split(coldkey, old_hotkey)
                } else {
                    Self::hotkey_swap_needs_split(coldkey, old_hotkey, netuid)
                };
                if !needs_split {
                    StakingHotkeys::<T>::mutate(coldkey, |hotkeys| {
                        for hotkey in hotkeys.iter_mut() {
                            if hotkey == old_hotkey {
                                *hotkey = new_hotkey.clone();
                            }
                        }
                        let mut seen = BTreeSet::new();
                        hotkeys.retain(|hotkey| seen.insert(hotkey.clone()));
                    });
                }
                // Credit the new hotkey with exactly what left the old one.
                let alpha_moved =
                    Self::take_stake_position_for_hotkey_swap(old_hotkey, coldkey, netuid);
                Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                    new_hotkey,
                    coldkey,
                    netuid,
                    alpha_moved,
                );
                weight.saturating_accrue(T::DbWeight::get().reads_writes(2, 2));

                // Preserve root unlock age across the hotkey move — do not stamp `now`,
                // which would restart the hold, and do not drop the stamp (unwrap_or(0)
                // would clear it and bypass RootStakeLocked).
                if netuid == NetUid::ROOT {
                    Self::migrate_root_stake_age(coldkey, old_hotkey, coldkey, new_hotkey);
                    // Measure root lending swap weight BEFORE `on_root_stake_hotkey_swap`
                    // consumes `RootStakeLockedTotal(coldkey, old_hotkey)`, so wallets with
                    // zero locked root stake short-circuit to 1 read.
                    let root_lending_weight =
                        T::Lending::root_hotkey_swap_weight(coldkey, old_hotkey);
                    // The stake, not a conviction lock on another subnet, moves root-short
                    // collateral. This also covers wallets with no root conviction lock.
                    T::Lending::on_root_stake_hotkey_swap(coldkey, old_hotkey, new_hotkey);
                    weight.saturating_accrue(root_lending_weight);
                    weight.saturating_accrue(T::DbWeight::get().reads_writes(5, 2));
                }
                // Buy-long positions were updated from the conviction-lock index.

                if netuid != NetUid::ROOT {
                    Self::maybe_remove_staking_hotkey_with(old_hotkey, coldkey, || {
                        auto_stake_subnets
                            .as_ref()
                            .is_some_and(|by_coldkey| by_coldkey.contains_key(coldkey))
                    });
                }
            }

            if netuid == NetUid::ROOT {
                // 9. Migrate the validator's whole basket fund only for the root subnet: shares,
                // rate, per-coldkey claimed watermarks, pending credits, liquidity-flow
                // counters, and every escrow holding move by value. The clean-hotkey guard
                // above makes this a move, not a merge. Claimant and flow rows are
                // unbounded (like stake coldkeys); charge weight for each row moved.
                let num_holdings = Self::get_basket_holdings(old_hotkey).len() as u64;
                let (claimed_count, migrated_coldkeys) =
                    Self::transfer_basket_for_new_hotkey_with_auto_stake(
                        old_hotkey,
                        new_hotkey,
                        |coldkey| {
                            auto_stake_subnets
                                .as_ref()
                                .is_some_and(|by_coldkey| by_coldkey.contains_key(coldkey))
                        },
                    );
                let claimed_count = claimed_count as u64;
                for coldkey in stake_coldkeys {
                    if !retained.contains(coldkey) && !migrated_coldkeys.contains(coldkey) {
                        Self::maybe_remove_staking_hotkey_with(old_hotkey, coldkey, || {
                            auto_stake_subnets
                                .as_ref()
                                .is_some_and(|by_coldkey| by_coldkey.contains_key(coldkey))
                        });
                    }
                }
                let ops = num_holdings
                    .saturating_mul(2)
                    .saturating_add(4)
                    .saturating_add(claimed_count.saturating_mul(5));
                weight.saturating_accrue(T::DbWeight::get().reads_writes(ops, ops));

                // Transfer AutoParentDelegationEnabled flag from old_hotkey to new_hotkey.
                // Only migrate if it was explicitly set, to preserve the storage default semantics.
                if AutoParentDelegationEnabled::<T>::contains_key(old_hotkey) {
                    let enabled = AutoParentDelegationEnabled::<T>::take(old_hotkey);
                    AutoParentDelegationEnabled::<T>::insert(new_hotkey, enabled);
                    weight.saturating_accrue(T::DbWeight::get().reads_writes(1, 2));
                }
            }
        }

        Ok(())
    }
}
