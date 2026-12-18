use super::*;
use frame_support::traits::fungible::Inspect;
use frame_support::weights::Weight;

pub fn migrate_fix_total_issuance_evm_fees<T: Config>() -> Weight {
    let migration_names: [&[u8]; 2] = [
        // Fix testnet TotalIssuance after the earlier EVM fees issue caused the
        // Subtensor pallet's accounting to diverge from the balances pallet.
        b"migrate_fix_total_issuance_evm_fees",
        // Fix Subtensor TotalIssuance after dust collection caused accounting drift.
        b"migrate_fix_total_issuance_after_dust_collection",
    ];
    let mut weight = T::DbWeight::get().reads(migration_names.len() as u64);

    let Some(migration_name) = migration_names
        .iter()
        .map(|name| name.to_vec())
        .find(|name| !HasMigrationRun::<T>::get(name))
    else {
        log::info!("All total issuance fix migrations have already run. Skipping.");
        return weight;
    };

    log::info!(
        "Running migration '{}'",
        String::from_utf8_lossy(&migration_name)
    );

    // After burn/recycle accounting is live, Subtensor TI must stay
    // Balances + TotalTaoBurned + IssuanceAccountingGap — never force equality
    // with Balances alone (that would erase burned TAO from the emission schedule).
    let balances_total_issuance = <T as Config>::Currency::total_issuance();
    let subtensor_total_issuance_before = TotalIssuance::<T>::get();
    let target = if HasMigrationRun::<T>::get(b"migrate_tao_removal_accounting".to_vec()) {
        let burned = TotalTaoBurned::<T>::get();
        let gap = IssuanceAccountingGap::<T>::get();
        let balances_i = i128::from(u64::from(balances_total_issuance));
        let burned_i = i128::from(u64::from(burned));
        let expected = balances_i.saturating_add(burned_i).saturating_add(gap);
        TaoBalance::from(expected.max(0) as u64)
    } else {
        balances_total_issuance
    };
    TotalIssuance::<T>::put(target);
    weight = weight.saturating_add(T::DbWeight::get().reads_writes(4, 1));

    log::info!(
        "Subtensor TotalIssuance reconciled: previous: {}, new: {} (balances={})",
        subtensor_total_issuance_before,
        target,
        balances_total_issuance
    );

    HasMigrationRun::<T>::insert(&migration_name, true);
    weight = weight.saturating_add(T::DbWeight::get().writes(1));

    log::info!(
        target: "runtime",
        "Migration '{}' completed successfully.",
        String::from_utf8_lossy(&migration_name)
    );

    weight
}
