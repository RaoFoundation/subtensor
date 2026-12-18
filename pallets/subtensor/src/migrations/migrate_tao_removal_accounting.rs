//! Freeze the Balances ↔ Subtensor issuance gap and enable burn/recycle counters.
//!
//! After this migration:
//! `TotalIssuance == Balances::total_issuance + TotalTaoBurned + IssuanceAccountingGap`.
//! Counters start at 0 (no historical backfill). Default mode is Burn.

use super::*;
use frame_support::traits::fungible::Inspect;
use frame_support::weights::Weight;

const MIGRATION_NAME: &[u8] = b"migrate_tao_removal_accounting";

pub fn migrate_tao_removal_accounting<T: Config>() -> Weight {
    let mut weight = T::DbWeight::get().reads(1);
    if HasMigrationRun::<T>::get(MIGRATION_NAME) {
        log::info!("Migration '{MIGRATION_NAME:?}' already run. Skipping.");
        return weight;
    }

    let balances = <T as Config>::Currency::total_issuance();
    let subtensor = TotalIssuance::<T>::get();
    weight = weight.saturating_add(T::DbWeight::get().reads(2));

    // Signed gap so a pre-existing Balances surplus is negative.
    let gap = i128::from(u64::from(subtensor)).saturating_sub(i128::from(u64::from(balances)));
    IssuanceAccountingGap::<T>::put(gap);
    RemovalMode::<T>::put(TaoRemovalMode::Burn);
    TotalTaoBurned::<T>::put(TaoBalance::ZERO);
    TotalTaoRecycled::<T>::put(TaoBalance::ZERO);
    TaoBurnedThisBlock::<T>::put(TaoBalance::ZERO);
    TaoRecycledThisBlock::<T>::put(TaoBalance::ZERO);
    TaoBurnedLastBlock::<T>::put(TaoBalance::ZERO);
    TaoRecycledLastBlock::<T>::put(TaoBalance::ZERO);
    weight = weight.saturating_add(T::DbWeight::get().writes(8));

    HasMigrationRun::<T>::insert(MIGRATION_NAME, true);
    weight = weight.saturating_add(T::DbWeight::get().writes(1));

    log::info!(
        target: "runtime",
        "Migration 'migrate_tao_removal_accounting' completed: gap={gap}, mode=Burn, counters=0"
    );
    weight
}

/// `TotalIssuance == Balances + TotalTaoBurned + IssuanceAccountingGap`.
#[cfg(feature = "try-runtime")]
pub(crate) fn try_state<T: Config>() -> Result<(), sp_runtime::TryRuntimeError> {
    ensure!(
        Pallet::<T>::issuance_accounting_holds(),
        sp_runtime::TryRuntimeError::Other(
            "issuance accounting broken: TotalIssuance != Balances + TotalTaoBurned + gap"
        )
    );
    Ok(())
}
