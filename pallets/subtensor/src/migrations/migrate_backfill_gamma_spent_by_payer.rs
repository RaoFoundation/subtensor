use super::*;
use frame_support::{traits::Get, weights::Weight};
use subtensor_runtime_common::rails::Payer;

const MIGRATION_NAME: &[u8] = b"migrate_backfill_gamma_spent_by_payer";

/// Copies what each hotkey spent at a service before [`GammaSpentByPayer`] existed into it,
/// under the hotkey as a payer, so that both maps hold the same total for every hotkey.
/// Without it, a service that credits payers by the growth of [`GammaSpentByPayer`] would
/// read a hotkey's whole past spending as new at its next payment.
pub fn migrate_backfill_gamma_spent_by_payer<T: Config>() -> Weight {
    let mut weight = T::DbWeight::get().reads(1);
    if HasMigrationRun::<T>::get(MIGRATION_NAME) {
        log::info!("Migration 'migrate_backfill_gamma_spent_by_payer' already run. Skipping.");
        return weight;
    }

    let mut copied = 0u64;
    for ((netuid, service, hotkey), spent) in GammaSpent::<T>::iter() {
        let key = (netuid, service, Payer::Ss58(hotkey));
        GammaSpentByPayer::<T>::mutate(key, |total| {
            if *total < spent {
                *total = spent;
            }
        });
        copied = copied.saturating_add(1);
    }
    weight =
        weight.saturating_add(T::DbWeight::get().reads_writes(copied.saturating_mul(2), copied));

    HasMigrationRun::<T>::insert(MIGRATION_NAME, true);
    weight = weight.saturating_add(T::DbWeight::get().writes(1));
    log::info!(
        target: "runtime",
        "Migration 'migrate_backfill_gamma_spent_by_payer' copied {copied} totals"
    );
    weight
}
