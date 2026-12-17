use super::*;
use frame_support::traits::Get;

/// Update both explicitly stored rates, including chains that used the old defaults.
pub fn migrate_conviction_rates<T: Config>() -> Weight {
    let name = b"conviction_rates_30_days".to_vec();
    let db = T::DbWeight::get();
    if HasMigrationRun::<T>::get(&name) {
        return db.reads(1);
    }
    UnlockRate::<T>::put(MONTH_BLOCKS);
    MaturityRate::<T>::put(MONTH_BLOCKS);
    HasMigrationRun::<T>::insert(name, true);
    db.reads_writes(1, 3)
}
