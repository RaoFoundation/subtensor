use super::*;
use frame_support::{traits::Get, weights::Weight};
use scale_info::prelude::string::String;

/// Removes the coldkey swap announcements, disputes, destination reservations, policy snapshots
/// and delays: a coldkey swap is one immediate call, so announced and disputed coldkeys are free.
pub fn migrate_remove_coldkey_swap_announcements<T: Config>() -> Weight {
    let migration_name = b"migrate_remove_coldkey_swap_announcements".to_vec();
    let mut weight = T::DbWeight::get().reads(1);

    if HasMigrationRun::<T>::get(&migration_name) {
        log::info!(
            "Migration '{:?}' has already run. Skipping.",
            String::from_utf8_lossy(&migration_name)
        );
        return weight;
    }

    log::info!(
        "Running migration '{}'",
        String::from_utf8_lossy(&migration_name)
    );

    for storage in [
        "ColdkeySwapAnnouncements",
        "ColdkeySwapDisputes",
        "ColdkeySwapDestinationReservations",
        "ColdkeySwapReservedDestination",
        "ColdkeySwapV2PolicySnapshots",
        "ColdkeySwapPolicySnapshotV492",
        "ColdkeySwapAnnouncementDelay",
        "ColdkeySwapReannouncementDelay",
    ] {
        remove_prefix::<T>("SubtensorModule", storage, &mut weight);
    }

    HasMigrationRun::<T>::insert(&migration_name, true);
    weight = weight.saturating_add(T::DbWeight::get().writes(1));

    log::info!(
        "Migration '{:?}' completed successfully.",
        String::from_utf8_lossy(&migration_name)
    );

    weight
}
