//! Rebuild the live-holdings basket sell-cap accumulator (v2).
//!
//! v1 seeded [`crate::SubnetBasketLiveAlpha`] from escrow only and left no per-fund
//! watermark. Settle then re-read escrow+pending, which can desync fund dividends from
//! the subnet total. This migration:
//!
//! * Clears and rebuilds [`crate::SubnetBasketLiveAlpha`] from scratch
//! * Seeds [`crate::BasketLiveAlpha`] = escrow + [`crate::PendingBasketDeposits`]
//! * Pins [`crate::BasketSellRateLast`] to the current [`crate::SubnetBasketSellRate`]
//!   (not 0) so a chain that already ran v1 with `R > 0` does not double-bank
//!   `live * (R - 0)` on the first settle after upgrade
//! * Leaves banked [`crate::BasketSellAllowance`], [`crate::SubnetBasketSellRate`], and
//!   [`crate::SubnetCumulativeTaoEmission`] untouched (forward inflation only)
//!
//! Kept as a separate stamp so chains that already ran v1 do not re-run the broken seed.

use super::*;
use frame_support::{traits::Get, weights::Weight};
use log;
use scale_info::prelude::string::String;
use sp_std::collections::btree_map::BTreeMap;
use sp_std::collections::btree_set::BTreeSet;
use sp_std::vec::Vec;

/// `HasMigrationRun` key for this migration.
pub const MIGRATION_NAME: &[u8] = b"seed_basket_sell_cap_v2";

/// One-shot rebuild of per-fund and per-subnet live alpha from escrow + pending.
pub fn migrate_seed_basket_sell_cap_v2<T: Config>() -> Weight {
    let mig_name: Vec<u8> = MIGRATION_NAME.to_vec();
    let mig_name_str = String::from_utf8_lossy(&mig_name);

    let mut total_weight = T::DbWeight::get().reads(1);
    if HasMigrationRun::<T>::get(&mig_name) {
        log::info!("Migration '{mig_name_str}' already executed - skipping");
        return total_weight;
    }

    log::info!("Running migration '{mig_name_str}'");

    // Drop any v1 (or hot-path) subnet totals so the rebuild cannot double-count.
    let existing_nets: Vec<_> = SubnetBasketLiveAlpha::<T>::iter_keys().collect();
    for netuid in existing_nets {
        SubnetBasketLiveAlpha::<T>::remove(netuid);
        total_weight = total_weight.saturating_add(T::DbWeight::get().writes(1));
    }

    // Funds with shares, plus any hotkey that only holds queued pending credits.
    let mut hotkeys: BTreeSet<T::AccountId> = BasketShares::<T>::iter_keys().collect();
    total_weight = total_weight
        .saturating_add(T::DbWeight::get().reads(hotkeys.len().saturating_add(1) as u64));
    for (hotkey, _netuid, _pending) in PendingBasketDeposits::<T>::iter() {
        hotkeys.insert(hotkey);
        total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
    }

    for hotkey in hotkeys {
        let mut by_netuid: BTreeMap<NetUid, u64> = BTreeMap::new();
        for (netuid, alpha) in Pallet::<T>::get_basket_holdings(&hotkey) {
            total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
            if netuid.is_root() || alpha.is_zero() {
                continue;
            }
            let entry = by_netuid.entry(netuid).or_default();
            *entry = entry.saturating_add(alpha.to_u64());
        }
        for (netuid, pending) in PendingBasketDeposits::<T>::iter_prefix(&hotkey) {
            total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
            if netuid.is_root() || pending.is_zero() {
                continue;
            }
            let entry = by_netuid.entry(netuid).or_default();
            *entry = entry.saturating_add(pending.to_u64());
        }
        for (netuid, live) in by_netuid {
            if live == 0 {
                continue;
            }
            BasketLiveAlpha::<T>::insert(&hotkey, netuid, live);
            SubnetBasketLiveAlpha::<T>::mutate(netuid, |total| {
                *total = total.saturating_add(live);
            });
            // Pin R_last at the live subnet rate. Staging chains that already ran
            // v1 with R > 0 keep their banked allowance; settling from R_last = 0
            // would mint a second `live * R` grant on top of that bank.
            let r = SubnetBasketSellRate::<T>::get(netuid);
            BasketSellRateLast::<T>::insert(&hotkey, netuid, r);
            total_weight = total_weight.saturating_add(T::DbWeight::get().writes(3));
        }
    }

    HasMigrationRun::<T>::insert(&mig_name, true);
    total_weight = total_weight.saturating_add(T::DbWeight::get().writes(1));
    log::info!("Migration '{mig_name_str}' completed");
    total_weight
}

/// [`OnRuntimeUpgrade`] wrapper registered in the runtime `Migrations` tuple (after v1).
pub mod seed_basket_sell_cap_v2 {
    use super::*;
    use frame_support::traits::OnRuntimeUpgrade;
    use sp_std::marker::PhantomData;

    #[cfg(feature = "try-runtime")]
    use codec::{Decode, Encode};
    #[cfg(feature = "try-runtime")]
    use frame_support::ensure;
    #[cfg(feature = "try-runtime")]
    use sp_runtime::TryRuntimeError;

    pub struct Migration<T: Config>(PhantomData<T>);

    impl<T: Config> OnRuntimeUpgrade for Migration<T> {
        fn on_runtime_upgrade() -> Weight {
            migrate_seed_basket_sell_cap_v2::<T>()
        }

        #[cfg(feature = "try-runtime")]
        fn pre_upgrade() -> Result<Vec<u8>, TryRuntimeError> {
            Ok(HasMigrationRun::<T>::get(MIGRATION_NAME.to_vec()).encode())
        }

        #[cfg(feature = "try-runtime")]
        fn post_upgrade(state: Vec<u8>) -> Result<(), TryRuntimeError> {
            let already_run: bool =
                Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state must decode")?;
            ensure!(
                HasMigrationRun::<T>::get(MIGRATION_NAME.to_vec()),
                "the migration must be stamped"
            );
            if !already_run {
                for netuid in Pallet::<T>::get_all_subnet_netuids() {
                    if netuid.is_root() {
                        continue;
                    }
                    // Per-subnet live total must equal Σ (escrow + pending) across funds.
                    let mut expected: u64 = 0;
                    let mut from_watermark: u64 = 0;
                    let mut seen: BTreeSet<T::AccountId> = BTreeSet::new();
                    for (hotkey, _) in BasketShares::<T>::iter() {
                        seen.insert(hotkey.clone());
                        expected = expected.saturating_add(Pallet::<T>::basket_live_holding_alpha(
                            &hotkey, netuid,
                        ));
                        from_watermark = from_watermark
                            .saturating_add(BasketLiveAlpha::<T>::get(&hotkey, netuid));
                    }
                    // Pending-only funds (no shares row) still contribute.
                    for (hotkey, pending_netuid, _pending) in PendingBasketDeposits::<T>::iter() {
                        if pending_netuid != netuid || seen.contains(&hotkey) {
                            continue;
                        }
                        seen.insert(hotkey.clone());
                        expected = expected.saturating_add(Pallet::<T>::basket_live_holding_alpha(
                            &hotkey, netuid,
                        ));
                        from_watermark = from_watermark
                            .saturating_add(BasketLiveAlpha::<T>::get(&hotkey, netuid));
                    }
                    ensure!(
                        SubnetBasketLiveAlpha::<T>::get(netuid) == expected,
                        "SubnetBasketLiveAlpha must equal escrow + pending across funds"
                    );
                    ensure!(
                        from_watermark == expected,
                        "Σ BasketLiveAlpha must equal escrow + pending across funds"
                    );
                }
            }
            Ok(())
        }
    }
}
