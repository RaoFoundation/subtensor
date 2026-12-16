//! Resync the basket sell-cap live-alpha accumulator to the funds' real holdings (v3).
//!
//! After v2 seeded [`crate::BasketLiveAlpha`] from escrow + pending, two paths let the
//! accumulator drift from what the funds hold:
//!
//! * nominator dividends credited pool-wide to a validator hotkey grew the escrow's share of
//!   that pool without a note, so a fund's watermark fell behind its escrow; and
//! * a later debit of the real (larger) holding subtracted more than the fund's watermark
//!   from [`crate::SubnetBasketLiveAlpha`], leaving the subnet total below the sum of the
//!   funds' watermarks (or saturated at 0, which stops the sell rate `R`).
//!
//! Both paths are closed in the runtime. This migration repairs the state they left:
//!
//! * settles every tracked fund at its old watermark first, so allowance banked up to the
//!   current `R` is kept and nothing is granted twice;
//! * sets each fund's [`crate::BasketLiveAlpha`] to its escrow holding plus
//!   [`crate::PendingBasketDeposits`] (removing rows that hold nothing); and
//! * rebuilds [`crate::SubnetBasketLiveAlpha`] as the sum of the funds' watermarks.
//!
//! [`crate::BasketSellAllowance`], [`crate::SubnetBasketSellRate`] and
//! [`crate::SubnetCumulativeTaoEmission`] are not changed, and the re-added alpha only
//! absorbs future inflation (`R_last` is the current `R` after the settle).

use super::*;
use frame_support::{traits::Get, weights::Weight};
use sp_std::collections::btree_map::BTreeMap;
use sp_std::collections::btree_set::BTreeSet;
use sp_std::vec::Vec;

/// `HasMigrationRun` key for this migration.
pub const MIGRATION_NAME: &[u8] = b"resync_basket_sell_cap_v3";

/// Each fund's live basket alpha per subnet: escrow holding plus pending deposits.
/// Root (the fund's cash slot) and zero holdings are left out.
fn real_live_alpha<T: Config>(hotkey: &T::AccountId) -> (BTreeMap<NetUid, u64>, u64) {
    let mut reads = 0u64;
    let mut by_netuid: BTreeMap<NetUid, u64> = BTreeMap::new();
    for (netuid, alpha) in Pallet::<T>::get_basket_holdings(hotkey) {
        reads = reads.saturating_add(3);
        if netuid.is_root() || alpha.is_zero() {
            continue;
        }
        let entry = by_netuid.entry(netuid).or_default();
        *entry = entry.saturating_add(alpha.to_u64());
    }
    for (netuid, pending) in PendingBasketDeposits::<T>::iter_prefix(hotkey) {
        reads = reads.saturating_add(1);
        if netuid.is_root() || pending.is_zero() {
            continue;
        }
        let entry = by_netuid.entry(netuid).or_default();
        *entry = entry.saturating_add(pending.to_u64());
    }
    (by_netuid, reads)
}

/// Every hotkey that has a fund, queued deposits, or a tracked watermark.
fn basket_hotkeys<T: Config>() -> (BTreeSet<T::AccountId>, u64) {
    let mut reads = 0u64;
    let mut hotkeys: BTreeSet<T::AccountId> = BTreeSet::new();
    for hotkey in BasketShares::<T>::iter_keys() {
        reads = reads.saturating_add(1);
        hotkeys.insert(hotkey);
    }
    for (hotkey, _, _) in PendingBasketDeposits::<T>::iter() {
        reads = reads.saturating_add(1);
        hotkeys.insert(hotkey);
    }
    for (hotkey, _) in BasketLiveAlpha::<T>::iter_keys() {
        reads = reads.saturating_add(1);
        hotkeys.insert(hotkey);
    }
    (hotkeys, reads)
}

/// One-shot resync of per-fund and per-subnet live alpha to escrow + pending.
pub fn migrate_resync_basket_sell_cap_v3<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    let mut reads = 1u64;
    let mut writes = 0u64;
    if HasMigrationRun::<T>::get(MIGRATION_NAME) {
        return db.reads(reads);
    }

    let (hotkeys, hotkey_reads) = basket_hotkeys::<T>();
    reads = reads.saturating_add(hotkey_reads);

    let mut subnet_totals: BTreeMap<NetUid, u64> = BTreeMap::new();
    for hotkey in hotkeys {
        let (real, real_reads) = real_live_alpha::<T>(&hotkey);
        reads = reads.saturating_add(real_reads);
        let tracked: Vec<(NetUid, u64)> = BasketLiveAlpha::<T>::iter_prefix(&hotkey).collect();
        reads = reads.saturating_add(tracked.len() as u64);

        let netuids: BTreeSet<NetUid> = real
            .keys()
            .copied()
            .chain(tracked.iter().map(|(netuid, _)| *netuid))
            .filter(|netuid| !netuid.is_root())
            .collect();
        for netuid in netuids {
            // Bank what the old watermark earned up to the current R before changing it.
            Pallet::<T>::settle_basket_sell_allowance(&hotkey, netuid);
            reads = reads.saturating_add(4);
            writes = writes.saturating_add(2);
            let live = real.get(&netuid).copied().unwrap_or(0);
            if live == 0 {
                BasketLiveAlpha::<T>::remove(&hotkey, netuid);
            } else {
                BasketLiveAlpha::<T>::insert(&hotkey, netuid, live);
                let total = subnet_totals.entry(netuid).or_default();
                *total = total.saturating_add(live);
            }
            writes = writes.saturating_add(1);
        }
    }

    let stale: Vec<NetUid> = SubnetBasketLiveAlpha::<T>::iter_keys().collect();
    reads = reads.saturating_add(stale.len() as u64);
    for netuid in stale {
        if !subnet_totals.contains_key(&netuid) {
            SubnetBasketLiveAlpha::<T>::remove(netuid);
            writes = writes.saturating_add(1);
        }
    }
    for (netuid, total) in subnet_totals {
        SubnetBasketLiveAlpha::<T>::insert(netuid, total);
        writes = writes.saturating_add(1);
    }

    HasMigrationRun::<T>::insert(MIGRATION_NAME, true);
    writes = writes.saturating_add(1);
    log::info!("resync_basket_sell_cap_v3: completed");
    db.reads_writes(reads, writes)
}

/// Whether `netuid` is mid-dissolution: queued, actively cleaning, or marked
/// [`SubnetLifecycleState::PendingDissolution`] / [`SubnetLifecycleState::Dissolving`].
///
/// Between [`DissolveCleanupPhase::NetworkParameters`] (which removes
/// [`crate::SubnetBasketLiveAlpha`]) and [`DissolveCleanupPhase::NetworkPendingBasketDeposits`]
/// (which clears remaining basket rows), the live-alpha maps are intentionally out of sync.
/// The per-block self-check must skip those subnets; it does not change chain behavior.
#[cfg(feature = "try-runtime")]
fn mid_dissolution_netuid<T: Config>(netuid: NetUid) -> bool {
    matches!(
        SubnetState::<T>::get(netuid),
        Some(SubnetLifecycleState::PendingDissolution | SubnetLifecycleState::Dissolving)
    ) || CurrentDissolveCleanupStatus::<T>::get().is_some_and(|status| status.netuid == netuid)
        || DissolveCleanupQueue::<T>::get().contains(&netuid)
}

/// `SubnetBasketLiveAlpha` equals the sum of the funds' watermarks on every subnet.
/// Mid-dissolution subnets are skipped (see [`mid_dissolution_netuid`]).
#[cfg(feature = "try-runtime")]
pub(crate) fn try_state<T: Config>() -> Result<(), sp_runtime::TryRuntimeError> {
    if !HasMigrationRun::<T>::get(MIGRATION_NAME) {
        return Ok(());
    }
    let mut sums: BTreeMap<NetUid, u64> = BTreeMap::new();
    for (_, netuid, live) in BasketLiveAlpha::<T>::iter() {
        if mid_dissolution_netuid::<T>(netuid) {
            continue;
        }
        let entry = sums.entry(netuid).or_default();
        *entry = entry.saturating_add(live);
    }
    for (netuid, total) in SubnetBasketLiveAlpha::<T>::iter() {
        if mid_dissolution_netuid::<T>(netuid) {
            continue;
        }
        frame_support::ensure!(
            sums.remove(&netuid).unwrap_or(0) == total,
            "SubnetBasketLiveAlpha must equal the sum of BasketLiveAlpha"
        );
    }
    frame_support::ensure!(
        sums.values().all(|live| *live == 0),
        "BasketLiveAlpha rows must have a SubnetBasketLiveAlpha total"
    );
    Ok(())
}

/// [`OnRuntimeUpgrade`](frame_support::traits::OnRuntimeUpgrade) wrapper registered in the
/// runtime `Migrations` tuple (after v2).
pub mod resync_basket_sell_cap_v3 {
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
            migrate_resync_basket_sell_cap_v3::<T>()
        }

        #[cfg(feature = "try-runtime")]
        fn pre_upgrade() -> Result<Vec<u8>, TryRuntimeError> {
            Ok(HasMigrationRun::<T>::get(MIGRATION_NAME).encode())
        }

        #[cfg(feature = "try-runtime")]
        fn post_upgrade(state: Vec<u8>) -> Result<(), TryRuntimeError> {
            let already_run: bool =
                Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state must decode")?;
            ensure!(
                HasMigrationRun::<T>::get(MIGRATION_NAME),
                "the migration must be stamped"
            );
            if !already_run {
                let (hotkeys, _) = basket_hotkeys::<T>();
                for hotkey in hotkeys {
                    let (real, _) = real_live_alpha::<T>(&hotkey);
                    for (netuid, live) in BasketLiveAlpha::<T>::iter_prefix(&hotkey) {
                        ensure!(
                            real.get(&netuid).copied().unwrap_or(0) == live,
                            "BasketLiveAlpha must equal escrow + pending"
                        );
                    }
                    for (netuid, live) in real {
                        ensure!(
                            BasketLiveAlpha::<T>::get(&hotkey, netuid) == live,
                            "every live holding must have a watermark"
                        );
                    }
                }
            }
            try_state::<T>()
        }
    }
}
