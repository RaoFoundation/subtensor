use crate::{Config, HasMigrationRun, LongestParentKeys, ParentKeys};
use frame_support::{traits::Get, weights::Weight};

const MIGRATION_NAME: &[u8] = b"migrate_measure_longest_parent_keys";

/// Measures the longest list of parents on the chain, once, for the index hotkeys.
///
/// A list of parents holds at most `MAX_PARENTS_PER_CHILD` entries, and no write makes a
/// list longer than that. A list that was stored before that limit existed can hold more.
/// An index hotkey reads the lists of its candidates, and its weight covers a list of at
/// most `MAX_LEGACY_PARENTS` entries. This records the longest list in
/// [`LongestParentKeys`], and no index opens if it is longer than that.
///
/// The scan of every list happens once, in the runtime upgrade.
pub fn migrate_measure_longest_parent_keys<T: Config>() -> Weight {
    let migration_name = MIGRATION_NAME.to_vec();
    let mut reads = 1u64;

    if HasMigrationRun::<T>::get(&migration_name) {
        return T::DbWeight::get().reads(reads);
    }

    let mut longest = 0usize;
    for parents in ParentKeys::<T>::iter_values() {
        reads = reads.saturating_add(1);
        longest = longest.max(parents.len());
    }

    LongestParentKeys::<T>::put(u32::try_from(longest).unwrap_or(u32::MAX));
    HasMigrationRun::<T>::insert(&migration_name, true);
    log::info!(
        target: "runtime",
        "Migration 'migrate_measure_longest_parent_keys' completed - the longest of {} lists of parents has {} entries.",
        reads.saturating_sub(1),
        longest
    );
    T::DbWeight::get().reads_writes(reads, 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mock::*;
    use sp_core::U256;
    use subtensor_runtime_common::NetUid;

    fn parents(entries: u64) -> Vec<(u64, U256)> {
        (1..=entries)
            .map(|parent| (1, U256::from(parent)))
            .collect()
    }

    #[test]
    fn migration_measures_the_longest_list_of_parents_once() {
        new_test_ext(1).execute_with(|| {
            ParentKeys::<Test>::insert(U256::from(1_000), NetUid::from(1), parents(3));
            ParentKeys::<Test>::insert(U256::from(1_001), NetUid::from(1), parents(129));
            ParentKeys::<Test>::insert(U256::from(1_000), NetUid::from(2), parents(61));

            let weight = migrate_measure_longest_parent_keys::<Test>();

            assert_eq!(LongestParentKeys::<Test>::get(), Some(129));
            assert!(HasMigrationRun::<Test>::get(MIGRATION_NAME.to_vec()));
            assert_eq!(
                weight,
                <Test as frame_system::Config>::DbWeight::get().reads_writes(4, 2)
            );

            // It runs once. A list that is written by hand afterwards is not measured: no
            // call of the pallet writes a list that is longer than the limit.
            ParentKeys::<Test>::insert(U256::from(1_002), NetUid::from(1), parents(300));
            assert_eq!(
                migrate_measure_longest_parent_keys::<Test>(),
                <Test as frame_system::Config>::DbWeight::get().reads(1)
            );
            assert_eq!(LongestParentKeys::<Test>::get(), Some(129));
        });
    }

    #[test]
    fn migration_measures_nothing_on_a_chain_without_parents() {
        new_test_ext(1).execute_with(|| {
            assert_eq!(LongestParentKeys::<Test>::get(), None);
            migrate_measure_longest_parent_keys::<Test>();
            assert_eq!(LongestParentKeys::<Test>::get(), Some(0));
            assert!(HasMigrationRun::<Test>::get(MIGRATION_NAME.to_vec()));
        });
    }
}
