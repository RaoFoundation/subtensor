//! Scale stored measured-yield EMA from whole bps (`u32`) to nano-bps (`u64`).
//!
//! Whole-bps truncation each EMA step created an upward deadzone (~202 bps at
//! tempo 360 / H=50_400). Storage now keeps nano-bps under
//! [`crate::SubnetStakerYieldEma`]; readers still return whole bps. Mainnet has
//! no pre-508 values, but any local/testnet `u32` rows under the old map name
//! `SubnetStakerYieldBps` are rewritten so try-runtime stays clean.

use super::*;
use frame_support::{storage::migration::storage_key_iter, weights::Weight};
use sp_io::KillStorageResult;
use sp_io::hashing::twox_128;
use sp_io::storage::clear_prefix;
use subtensor_runtime_common::NetUid;

use crate::coinbase::staker_yield::bps_to_ema;

const MIGRATION_NAME: &[u8] = b"migrate_staker_yield_ema_precision";
const PALLET: &[u8] = b"SubtensorModule";
const OLD_MAP: &[u8] = b"SubnetStakerYieldBps";

pub fn migrate_staker_yield_ema_precision<T: Config>() -> Weight {
    let mut weight = T::DbWeight::get().reads(1);
    if HasMigrationRun::<T>::get(MIGRATION_NAME) {
        log::info!("Migration '{MIGRATION_NAME:?}' already run. Skipping.");
        return weight;
    }

    let mut migrated: u64 = 0;
    // Old map was Identity-keyed `NetUid → u32` whole bps.
    for (netuid, bps) in storage_key_iter::<NetUid, u32, frame_support::Identity>(PALLET, OLD_MAP) {
        SubnetStakerYieldEma::<T>::insert(netuid, bps_to_ema(bps));
        migrated = migrated.saturating_add(1);
        weight = weight.saturating_add(T::DbWeight::get().reads_writes(1, 1));
    }

    // Drop any remaining old-prefix keys (values already copied).
    let mut prefix = [0u8; 32];
    prefix[..16].copy_from_slice(&twox_128(PALLET));
    prefix[16..].copy_from_slice(&twox_128(OLD_MAP));
    match clear_prefix(&prefix, None) {
        KillStorageResult::AllRemoved(n) | KillStorageResult::SomeRemaining(n) => {
            weight = weight.saturating_add(T::DbWeight::get().writes(u64::from(n)));
        }
    }

    HasMigrationRun::<T>::insert(MIGRATION_NAME, true);
    weight = weight.saturating_add(T::DbWeight::get().writes(1));

    log::info!(
        target: "runtime",
        "Migration 'migrate_staker_yield_ema_precision' completed: migrated={migrated}"
    );
    weight
}

/// No leftover whole-bps rows under the old map name.
#[cfg(feature = "try-runtime")]
pub(crate) fn try_state<T: Config>() -> Result<(), sp_runtime::TryRuntimeError> {
    if !HasMigrationRun::<T>::get(MIGRATION_NAME) {
        return Ok(());
    }
    let leftover =
        storage_key_iter::<NetUid, u32, frame_support::Identity>(PALLET, OLD_MAP).count();
    ensure!(
        leftover == 0,
        sp_runtime::TryRuntimeError::Other(
            "staker yield EMA: leftover SubnetStakerYieldBps whole-bps rows"
        )
    );
    Ok(())
}
