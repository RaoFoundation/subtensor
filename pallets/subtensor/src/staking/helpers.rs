use crate::migrations::migrate_alpha_v2::retired::Alpha;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use frame_support::storage::with_storage_layer;
use safe_math::*;
use share_pool::SafeFloat;
use sp_runtime::PerU16;
use substrate_fixed::types::{U64F64, U96F32};
use subtensor_runtime_common::{NetUid, TaoBalance};
use subtensor_swap_interface::{Order, SwapHandler};

use super::*;

impl<T: Config> Pallet<T> {
    // Returns true if the passed hotkey allow delegative staking.
    //
    pub fn hotkey_is_delegate(hotkey: &T::AccountId) -> bool {
        Delegates::<T>::contains_key(hotkey)
    }

    // Sets the hotkey as a delegate with take.
    //
    pub fn delegate_hotkey(hotkey: &T::AccountId, take: u16) {
        Delegates::<T>::insert(hotkey, PerU16::from_parts(take));
    }

    // Returns the total amount of stake in the staking table.
    //
    pub fn get_total_stake() -> TaoBalance {
        TotalStake::<T>::get()
    }

    // Increases the total amount of stake by the passed amount.
    //
    pub fn increase_total_stake(increment: TaoBalance) {
        TotalStake::<T>::put(Self::get_total_stake().saturating_add(increment));
    }

    // Decreases the total amount of stake by the passed amount.
    //
    pub fn decrease_total_stake(decrement: TaoBalance) {
        TotalStake::<T>::put(Self::get_total_stake().saturating_sub(decrement));
    }

    /// Returns the total amount of stake (in TAO) under a hotkey (delegative or otherwise)
    pub fn get_total_stake_for_hotkey(hotkey: &T::AccountId) -> TaoBalance {
        Self::get_all_subnet_netuids()
            .into_iter()
            .map(|netuid| {
                let alpha = U64F64::saturating_from_num(Self::get_stake_for_hotkey_on_subnet(
                    hotkey, netuid,
                ));
                let alpha_price = T::SwapInterface::current_alpha_price(netuid.into());
                alpha.saturating_mul(alpha_price)
            })
            .sum::<U64F64>()
            .saturating_to_num::<u64>()
            .into()
    }

    // Returns the total amount of stake under a coldkey
    //
    pub fn get_total_stake_for_coldkey(coldkey: &T::AccountId) -> TaoBalance {
        let hotkeys = StakingHotkeys::<T>::get(coldkey);
        hotkeys
            .iter()
            .map(|hotkey| {
                Self::alpha_iter_prefix((hotkey, coldkey))
                    .map(|(netuid, _)| {
                        let alpha_stake = Self::get_stake_for_hotkey_and_coldkey_on_subnet(
                            hotkey, coldkey, netuid,
                        );
                        let order = GetTaoForAlpha::<T>::with_amount(alpha_stake);
                        T::SwapInterface::sim_swap(netuid.into(), order)
                            .map(|r| {
                                let fee: u64 = U64F64::saturating_from_num(r.fee_paid)
                                    .saturating_mul(T::SwapInterface::current_alpha_price(
                                        netuid.into(),
                                    ))
                                    .saturating_to_num();
                                r.amount_paid_out.to_u64().saturating_add(fee)
                            })
                            .unwrap_or_default()
                    })
                    .sum::<u64>()
            })
            .sum::<u64>()
            .into()
    }

    // Returns the total amount of stake under a coldkey on a subnet
    //
    pub fn get_total_stake_for_coldkey_on_subnet(
        coldkey: &T::AccountId,
        netuid: NetUid,
    ) -> TaoBalance {
        let hotkeys = StakingHotkeys::<T>::get(coldkey);
        hotkeys
            .iter()
            .map(|hotkey| {
                Self::alpha_iter_prefix((hotkey, coldkey))
                    .map(|(netuid_on_storage, _)| {
                        if netuid_on_storage == netuid {
                            let alpha_stake = Self::get_stake_for_hotkey_and_coldkey_on_subnet(
                                hotkey, coldkey, netuid,
                            );
                            let order = GetTaoForAlpha::<T>::with_amount(alpha_stake);
                            T::SwapInterface::sim_swap(netuid.into(), order)
                                .map(|r| {
                                    let fee: u64 = U64F64::saturating_from_num(r.fee_paid)
                                        .saturating_mul(T::SwapInterface::current_alpha_price(
                                            netuid.into(),
                                        ))
                                        .saturating_to_num();
                                    r.amount_paid_out.to_u64().saturating_add(fee)
                                })
                                .unwrap_or_default()
                        } else {
                            0
                        }
                    })
                    .sum::<u64>()
            })
            .sum::<u64>()
            .into()
    }

    // Creates a cold - hot pairing account if the hotkey is not already an active account.
    //
    pub fn create_account_if_non_existent(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        Self::ensure_hotkey_owner_policy(coldkey, hotkey)?;
        // Only allow registering non-system hotkeys unless the caller is an unforgeable
        // zero-padded `PalletId::into_account_truncating` account (`b"modl"` + 8-byte id +
        // 20 zero bytes) or already owns the hotkey. Neither gets an index hotkey here: the
        // hub of the rails alone opens it (`do_open_index`, `do_open_tao_index`).
        let is_pallet_root_account = coldkey.using_encoded(|bytes| {
            bytes.len() == 32
                && bytes.starts_with(b"modl")
                && bytes
                    .get(12..)
                    .is_some_and(|tail| tail.iter().all(|&b| b == 0))
        });
        ensure!(
            !Self::is_system_account(hotkey)
                || (is_pallet_root_account && !Self::is_index_hotkey(hotkey))
                || Self::is_bound_protocol_hotkey(coldkey, hotkey),
            Error::<T>::CannotUseSystemAccount
        );
        // An in-flight coldkey-swap announcement reserves its destination so a
        // third party cannot register that address as a hotkey during the delay
        // and force NewColdKeyIsHotkey at execute (recovery-denial griefing).
        Self::ensure_account_not_reserved_as_coldkey_swap_destination(hotkey)?;
        Self::ensure_hotkey_claimable(coldkey, hotkey)?;
        Self::insert_hotkey_account(coldkey, hotkey)
    }

    /// Internal-only registration for pallet-derived protocol accounts (leases, limit orders)
    /// binding their own protocol hotkey. Callers always supply pallet-derived addresses.
    pub(crate) fn create_protocol_hotkey_account(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        ensure!(
            Self::is_system_account(coldkey),
            Error::<T>::CannotUseSystemAccount
        );
        Self::ensure_hotkey_owner_policy(coldkey, hotkey)?;
        Self::ensure_account_not_reserved_as_coldkey_swap_destination(hotkey)?;
        Self::ensure_hotkey_claimable(coldkey, hotkey)?;
        Self::insert_hotkey_account(coldkey, hotkey)
    }

    /// Reject claiming a coldkey that has granted coldkey-swap consent as another
    /// party's hotkey (which would otherwise force `NewColdKeyIsHotkey` before execute).
    pub(crate) fn ensure_hotkey_claimable(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        if coldkey != hotkey && !Self::hotkey_account_exists(hotkey) {
            ensure!(
                !ColdkeySwapAllowedFrom::<T>::contains_key(hotkey),
                Error::<T>::ColdkeySwapDestinationReserved
            );
        }
        Ok(())
    }

    fn insert_hotkey_account(coldkey: &T::AccountId, hotkey: &T::AccountId) -> DispatchResult {
        if !Self::hotkey_account_exists(hotkey) {
            Self::ensure_staking_hotkeys_can_grow(coldkey, hotkey)?;
            Owner::<T>::insert(hotkey, coldkey);
            // Update OwnedHotkeys map
            let mut hotkeys = OwnedHotkeys::<T>::get(coldkey);
            if !hotkeys.contains(hotkey) {
                hotkeys.push(hotkey.clone());
                OwnedHotkeys::<T>::insert(coldkey, hotkeys);
            }
            // Update StakingHotkeys map
            let mut staking_hotkeys = StakingHotkeys::<T>::get(coldkey);
            if !staking_hotkeys.contains(hotkey) {
                staking_hotkeys.push(hotkey.clone());
                StakingHotkeys::<T>::insert(coldkey, staking_hotkeys);
            }
        }
        Ok(())
    }

    pub fn set_hotkey_owner(coldkey: &T::AccountId, hotkey: &T::AccountId) -> DispatchResult {
        Self::ensure_hotkey_owner_policy(coldkey, hotkey)?;
        // Only allow to register non-system hotkeys
        ensure!(
            !Self::is_system_account(hotkey),
            Error::<T>::CannotUseSystemAccount
        );
        // Same reservation guard as create_account: hotkey-swap must not assign
        // Owner to a reserved coldkey-swap destination during the announce delay.
        Self::ensure_account_not_reserved_as_coldkey_swap_destination(hotkey)?;
        Self::ensure_hotkey_claimable(coldkey, hotkey)?;
        Owner::<T>::insert(hotkey, coldkey);
        Ok(())
    }

    pub fn ensure_hotkey_owner_policy(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
    ) -> DispatchResult {
        ensure!(
            T::HotkeyOwnerPolicy::allows_owner(coldkey, hotkey),
            Error::<T>::HotkeyOwnerPolicyViolation
        );
        Ok(())
    }

    pub fn hotkey_owner_policy_weight() -> Weight {
        T::HotkeyOwnerPolicy::weight()
    }

    //// If the hotkey is not a delegate, make it a delegate.
    pub fn maybe_become_delegate(hotkey: &T::AccountId) {
        if !Self::hotkey_is_delegate(hotkey) {
            Self::delegate_hotkey(hotkey, Self::get_hotkey_take(hotkey));
        }
    }

    /// Returns the coldkey owning this hotkey. This function should only be called for active accounts.
    ///
    /// # Arguments
    /// * `hotkey`: The hotkey account ID.
    ///
    /// # Returns
    /// The coldkey account ID that owns the hotkey.
    pub fn get_owning_coldkey_for_hotkey(hotkey: &T::AccountId) -> T::AccountId {
        Owner::<T>::get(hotkey)
    }

    /// Returns the hotkey take.
    ///
    /// # Arguments
    /// * `hotkey`: The hotkey account ID.
    ///
    /// # Returns
    /// The take value of the hotkey.
    pub fn get_hotkey_take(hotkey: &T::AccountId) -> u16 {
        // An index hotkey takes nothing, whatever storage says.
        if Self::is_index_hotkey(hotkey) {
            return 0;
        }
        Delegates::<T>::get(hotkey).deconstruct()
    }
    pub fn get_hotkey_take_float(hotkey: &T::AccountId) -> U96F32 {
        U96F32::saturating_from_num(Self::get_hotkey_take(hotkey))
            .safe_div(U96F32::saturating_from_num(u16::MAX))
    }

    /// Returns true if the hotkey account has been created.
    ///
    /// # Arguments
    /// * `hotkey`: The hotkey account ID.
    ///
    /// # Returns
    /// True if the hotkey account exists, false otherwise.
    pub fn hotkey_account_exists(hotkey: &T::AccountId) -> bool {
        Owner::<T>::contains_key(hotkey)
    }

    /// Returns true if the passed coldkey owns the hotkey.
    ///
    /// # Arguments
    /// * `coldkey`: The coldkey account ID.
    /// * `hotkey`: The hotkey account ID.
    ///
    /// # Returns
    /// True if the coldkey owns the hotkey, false otherwise.
    pub fn coldkey_owns_hotkey(coldkey: &T::AccountId, hotkey: &T::AccountId) -> bool {
        if Self::hotkey_account_exists(hotkey) {
            Owner::<T>::get(hotkey) == *coldkey
        } else {
            false
        }
    }

    /// Clears the nomination for an account, if it is a nominator account and the stake is below the minimum required threshold.
    pub fn clear_small_nomination_if_required(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        netuid: NetUid,
    ) {
        // The beta-basket escrow holds validator basket holdings `(hotkey, escrow, netuid)`, which
        // are not nominations. Sweeping one would force-unstake the holding into the keyless
        // escrow account (stranded, no controller) while leaving `BasketShares` untouched,
        // silently shrinking the fund NAV that backs every staker's `owed * N/P` payout.
        if *coldkey == Self::get_beta_escrow_account_id() {
            return;
        }

        // Verify if the account is a nominator account by checking ownership of the hotkey by the coldkey.
        if !Self::coldkey_owns_hotkey(coldkey, hotkey) {
            // If the stake is non-zero and below the minimum required, it's considered a small nomination and needs to be cleared.
            // Log if the stake is below the minimum required
            let alpha_stake =
                Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, netuid);
            let min_alpha_stake =
                U64F64::saturating_from_num(Self::get_nominator_min_required_stake())
                    .safe_div(T::SwapInterface::current_alpha_price(netuid))
                    .saturating_to_num::<u64>();
            if alpha_stake > 0.into() && alpha_stake < min_alpha_stake.into() {
                // Roll back on any unstake failure (locked stake, collateral, pending basket
                // deposit, or AMM reserve error) instead of burning user stake or bypassing locks.
                let _ = with_storage_layer(|| {
                    Self::unstake_from_subnet(
                        hotkey,
                        coldkey,
                        coldkey,
                        netuid,
                        alpha_stake,
                        T::SwapInterface::min_price(),
                        false,
                        false,
                    )
                });
            }
        }
    }

    /// Clears small nominations for all accounts.
    ///
    /// WARN: This is an O(N) operation, where N is the number of staking accounts. It should be
    /// used with caution.
    ///
    /// The accounts of the hub of the rails are left alone. The hub books the stake of
    /// each validator basket, and refuses every order, harvest and rebalance of a basket
    /// whose validators hold less than it booked: nothing outside the hub may unstake it.
    /// The hub's own unstakes still clear what they leave below the minimum
    /// (`clear_small_nomination_if_required`), and it counts what they freed.
    pub fn clear_small_nominations() {
        // Loop through all staking accounts to identify and clear nominations below the minimum stake.
        for ((hotkey, coldkey, netuid), _) in Self::alpha_iter() {
            if subtensor_runtime_common::rails::is_hub_account(&coldkey) {
                continue;
            }
            Self::clear_small_nomination_if_required(&hotkey, &coldkey, netuid);
        }
    }

    /// Populate the root claimant index from current shares.
    pub fn populate_root_coldkey_staking_maps_v2() {
        // Get starting key for the batch. Get the first key if we restart the process.
        let mut new_starting_raw_key = AlphaV2MapLastKey::<T>::get();
        let mut starting_key = None;
        if new_starting_raw_key.is_none() {
            starting_key = AlphaV2::<T>::iter_keys().next();
            new_starting_raw_key = starting_key.as_ref().map(AlphaV2::<T>::hashed_key_for);
        }

        if let Some(starting_raw_key) = new_starting_raw_key {
            // Get the key batch
            let mut keys = AlphaV2::<T>::iter_keys_from(starting_raw_key)
                .take(ALPHA_MAP_BATCH_SIZE)
                .collect::<Vec<_>>();

            // New iteration: insert the starting key in the batch if it's a new iteration
            // iter_keys_from() skips the starting key
            if let Some(starting_key) = starting_key {
                if keys.len() == ALPHA_MAP_BATCH_SIZE {
                    keys.remove(keys.len().saturating_sub(1));
                }
                keys.insert(0, starting_key);
            }

            let mut new_starting_key = None;
            let new_iteration = keys.len() < ALPHA_MAP_BATCH_SIZE;

            // Check and remove alphas if necessary
            for key in keys {
                let (_, coldkey, netuid) = key.clone();

                if netuid == NetUid::ROOT {
                    Self::maybe_add_coldkey_index(&coldkey);
                }

                new_starting_key = Some(AlphaV2::<T>::hashed_key_for(key));
            }

            // Restart the process if it's the last batch
            if new_iteration {
                new_starting_key = None;
            }

            AlphaV2MapLastKey::<T>::put(new_starting_key);
        }
    }

    /// Alpha position iteration helpers. Production runtimes use AlphaV2 only; the
    /// legacy merge exists solely for migration test runtimes.
    pub fn alpha_iter() -> impl Iterator<Item = ((T::AccountId, T::AccountId, NetUid), SafeFloat)> {
        if !T::LegacyAlphaCompatibility::get() {
            return AlphaV2::<T>::iter().collect::<Vec<_>>().into_iter();
        }
        let merged: BTreeMap<_, SafeFloat> = Alpha::<T>::iter()
            .map(|(key, value)| (key, SafeFloat::from(value)))
            .chain(AlphaV2::<T>::iter())
            .collect();
        merged.into_iter().collect::<Vec<_>>().into_iter()
    }

    pub fn alpha_iter_prefix(
        prefix: (&T::AccountId, &T::AccountId),
    ) -> impl Iterator<Item = (NetUid, SafeFloat)>
    where
        T::AccountId: Clone,
    {
        if !T::LegacyAlphaCompatibility::get() {
            return AlphaV2::<T>::iter_prefix(prefix)
                .filter(|(_, alpha_share)| !alpha_share.is_zero())
                .collect::<Vec<_>>()
                .into_iter();
        }
        let merged: BTreeMap<NetUid, SafeFloat> = Alpha::<T>::iter_prefix(prefix)
            .map(|(netuid, value)| (netuid, SafeFloat::from(value)))
            .chain(AlphaV2::<T>::iter_prefix(prefix))
            .collect();
        merged
            .into_iter()
            .filter(|(_, alpha_share)| !alpha_share.is_zero())
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub fn alpha_iter_single_prefix(
        prefix: &T::AccountId,
    ) -> impl Iterator<Item = (T::AccountId, NetUid, SafeFloat)>
    where
        T::AccountId: Clone,
    {
        if !T::LegacyAlphaCompatibility::get() {
            return AlphaV2::<T>::iter_prefix((prefix,))
                .map(|((coldkey, netuid), sf)| (coldkey, netuid, sf))
                .collect::<Vec<_>>()
                .into_iter();
        }
        let merged: BTreeMap<(T::AccountId, NetUid), SafeFloat> =
            Alpha::<T>::iter_prefix((prefix.clone(),))
                .map(|((coldkey, netuid), value)| ((coldkey, netuid), SafeFloat::from(value)))
                .chain(AlphaV2::<T>::iter_prefix((prefix,)))
                .collect();
        merged
            .into_iter()
            .map(|((coldkey, netuid), sf)| (coldkey, netuid, sf))
            .collect::<Vec<_>>()
            .into_iter()
    }
}
