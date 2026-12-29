use crate::staking::index_hotkey::{PROOF_PATH_BYTES, parents_bytes};
use crate::{Config, HasMigrationRun, LongestParentKeys, Pallet, ParentKeys};
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::{pallet_prelude::OptionQuery, storage_alias, traits::Get, weights::Weight};
use scale_info::TypeInfo;
use sp_std::vec::Vec;

pub const MIGRATION_NAME: &[u8] = b"migrate_measure_longest_parent_keys";

/// How far the measurement of the lists of parents has come.
#[derive(Encode, Decode, DecodeWithMemTracking, Clone, PartialEq, Eq, Debug, TypeInfo)]
pub struct ParentKeysScanProgress {
    /// The hashed key of the last list that was measured.
    pub after: Option<Vec<u8>>,
    /// The length of the longest list so far.
    pub longest: u32,
    /// How many lists were measured.
    pub lists: u64,
}

#[storage_alias]
pub type ParentKeysScan<T: Config> = StorageValue<Pallet<T>, ParentKeysScanProgress, OptionQuery>;

/// The bytes of the progress in a storage proof: the key of a list, and two numbers.
const PROGRESS_BYTES: u64 = 256;

/// The most bytes that a list of parents can have in storage, however old it is. The
/// runtime writes a list from one allocation of its memory, and no allocation is larger
/// than this.
const MAX_LIST_BYTES: u64 = sp_core::MAX_POSSIBLE_ALLOCATION as u64;

/// Starts the measurement of the longest list of parents, for the index hotkeys. It reads no
/// list in the block of the runtime upgrade: [`continue_measure_longest_parent_keys`] does
/// the work in the idle time of the blocks that follow.
///
/// A list of parents holds at most `MAX_PARENTS_PER_CHILD` entries, and no write makes a
/// list longer than that. A list that was stored before that limit existed can hold more.
/// An index hotkey reads the lists of its candidates, and its weight covers a list of at
/// most `MAX_LEGACY_PARENTS` entries. So the chain measures its longest list once
/// ([`LongestParentKeys`]), and no index opens before that, or if the list is longer.
///
/// A chain that starts with this runtime has the measurement from its genesis.
pub fn kickoff_measure_longest_parent_keys<T: Config>() -> Weight {
    let weight = T::DbWeight::get().reads(3);
    if HasMigrationRun::<T>::get(MIGRATION_NAME)
        || ParentKeysScan::<T>::exists()
        || LongestParentKeys::<T>::exists()
    {
        return weight;
    }

    ParentKeysScan::<T>::put(ParentKeysScanProgress {
        after: None,
        longest: 0,
        lists: 0,
    });
    log::info!(
        target: "runtime",
        "Migration 'migrate_measure_longest_parent_keys' scheduled for bounded on_idle execution"
    );
    weight.saturating_add(T::DbWeight::get().writes(1))
}

/// The weight of measuring one list of `bytes` bytes: the read of the next key and the
/// read of the list. The length is all that is decoded, but a storage proof holds the
/// whole list, and the trie path of each read.
fn list_weight<T: Config>(bytes: u64) -> Weight {
    T::DbWeight::get()
        .reads(2)
        .saturating_add(Weight::from_parts(
            0,
            bytes.saturating_add(2 * PROOF_PATH_BYTES),
        ))
}

/// The weight of a pass apart from its lists: the progress is read, and then it is written
/// again, or the result and the marker are written and the progress is removed.
fn pass_weight<T: Config>() -> Weight {
    T::DbWeight::get()
        .reads_writes(1, 3)
        .saturating_add(Weight::from_parts(0, PROGRESS_BYTES + PROOF_PATH_BYTES))
}

/// The weight of a pass that only looks for the progress.
fn look_weight<T: Config>() -> Weight {
    T::DbWeight::get()
        .reads(1)
        .saturating_add(Weight::from_parts(0, PROGRESS_BYTES + PROOF_PATH_BYTES))
}

/// Measures as many lists of parents as fit in `limit`, and records the longest when all
/// are measured. Returns the weight used.
///
/// Nothing says how long a list is before it is read, and a list from before the limit
/// can be long. So a pass reads a list only while `limit` has room for the largest list
/// that storage can hold ([`MAX_LIST_BYTES`]), and then charges the list that it read
/// for the bytes that it has. A pass never uses more than `limit`.
pub fn continue_measure_longest_parent_keys<T: Config>(limit: Weight) -> Weight {
    let overhead = pass_weight::<T>();
    if !overhead.all_lte(limit) {
        return Weight::zero();
    }
    let Some(mut progress) = ParentKeysScan::<T>::get() else {
        return look_weight::<T>();
    };

    let room = limit.saturating_sub(overhead);
    let one_list = list_weight::<T>(MAX_LIST_BYTES);
    let before = progress.lists;
    let mut used = Weight::zero();
    let mut finished = false;
    let mut keys = match progress.after.as_ref() {
        Some(raw) => ParentKeys::<T>::iter_keys_from(raw.clone()),
        None => ParentKeys::<T>::iter_keys(),
    };
    while used.saturating_add(one_list).all_lte(room) {
        let Some((hotkey, netuid)) = keys.next() else {
            // The look for a next key found none: one read.
            used.saturating_accrue(
                T::DbWeight::get()
                    .reads(1)
                    .saturating_add(Weight::from_parts(0, PROOF_PATH_BYTES)),
            );
            finished = true;
            break;
        };
        let entries = ParentKeys::<T>::decode_len(&hotkey, netuid).unwrap_or_default();
        used.saturating_accrue(list_weight::<T>(
            parents_bytes(entries as u64).min(MAX_LIST_BYTES),
        ));
        progress.longest = progress
            .longest
            .max(u32::try_from(entries).unwrap_or(u32::MAX));
        progress.lists = progress.lists.saturating_add(1);
        progress.after = Some(ParentKeys::<T>::hashed_key_for(&hotkey, netuid));
    }

    if finished {
        LongestParentKeys::<T>::put(progress.longest);
        HasMigrationRun::<T>::insert(MIGRATION_NAME, true);
        ParentKeysScan::<T>::kill();
        log::info!(
            target: "runtime",
            "Migration 'migrate_measure_longest_parent_keys' completed - the longest of {} lists of parents has {} entries.",
            progress.lists,
            progress.longest
        );
    } else if progress.lists == before {
        // No room for one list in this block: nothing changed.
        return look_weight::<T>();
    } else {
        ParentKeysScan::<T>::put(progress);
    }
    overhead.saturating_add(used)
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::unwrap_used)]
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

    /// Lists of these lengths, each for another hotkey, on two subnets.
    fn lists(lengths: &[u64]) {
        for (position, entries) in lengths.iter().enumerate() {
            ParentKeys::<Test>::insert(
                U256::from(1_000 + position as u64),
                NetUid::from(1 + (position % 2) as u16),
                parents(*entries),
            );
        }
    }

    /// Time for `count` lists and for no more, and all the room in the storage proof.
    fn time_for(count: u64) -> Weight {
        let time = pass_weight::<Test>()
            .ref_time()
            .saturating_add(count.saturating_mul(list_weight::<Test>(0).ref_time()));
        Weight::from_parts(time, u64::MAX)
    }

    fn done() -> bool {
        HasMigrationRun::<Test>::get(MIGRATION_NAME)
    }

    #[test]
    fn the_upgrade_starts_the_measurement_and_reads_no_list() {
        new_test_ext(1).execute_with(|| {
            lists(&[3, 129, 61]);
            let db = <Test as frame_system::Config>::DbWeight::get();

            assert_eq!(
                kickoff_measure_longest_parent_keys::<Test>(),
                db.reads_writes(3, 1)
            );

            assert_eq!(
                ParentKeysScan::<Test>::get(),
                Some(ParentKeysScanProgress {
                    after: None,
                    longest: 0,
                    lists: 0
                })
            );
            assert_eq!(LongestParentKeys::<Test>::get(), None);
            assert!(!done());

            // A second upgrade starts nothing new.
            ParentKeysScan::<Test>::mutate(|progress| {
                if let Some(progress) = progress {
                    progress.lists = 2;
                }
            });
            assert_eq!(kickoff_measure_longest_parent_keys::<Test>(), db.reads(3));
            assert_eq!(
                ParentKeysScan::<Test>::get().map(|progress| progress.lists),
                Some(2)
            );
        });
    }

    #[test]
    fn a_chain_with_the_measurement_from_its_genesis_starts_none() {
        new_test_ext(1).execute_with(|| {
            LongestParentKeys::<Test>::put(0);
            kickoff_measure_longest_parent_keys::<Test>();
            assert!(!ParentKeysScan::<Test>::exists());
            assert_eq!(LongestParentKeys::<Test>::get(), Some(0));
        });
    }

    #[test]
    fn the_measurement_runs_in_parts_and_ends_with_the_longest_list() {
        new_test_ext(1).execute_with(|| {
            lists(&[3, 61, 129, 100, 7, 1, 99]);
            kickoff_measure_longest_parent_keys::<Test>();

            // Two lists a pass: seven lists need four passes, and the last one finds the end.
            let limit = time_for(2);
            let mut passes = 0;
            while !done() {
                let measured = ParentKeysScan::<Test>::get().unwrap().lists;
                assert_eq!(measured, 2 * passes);
                assert_eq!(LongestParentKeys::<Test>::get(), None);
                let used = continue_measure_longest_parent_keys::<Test>(limit);
                assert!(used.all_lte(limit), "{used:?} is more than {limit:?}");
                assert!(used.proof_size() > 0);
                passes += 1;
                assert!(passes <= 4);
            }

            assert_eq!(passes, 4);
            assert_eq!(LongestParentKeys::<Test>::get(), Some(129));
            assert!(!ParentKeysScan::<Test>::exists());

            // It is done: a later pass only looks, and a later upgrade starts nothing.
            assert_eq!(
                continue_measure_longest_parent_keys::<Test>(Weight::MAX),
                look_weight::<Test>()
            );
            kickoff_measure_longest_parent_keys::<Test>();
            assert!(!ParentKeysScan::<Test>::exists());
            assert_eq!(LongestParentKeys::<Test>::get(), Some(129));
        });
    }

    #[test]
    fn a_pass_without_room_for_one_list_changes_nothing() {
        new_test_ext(1).execute_with(|| {
            lists(&[3, 61]);
            kickoff_measure_longest_parent_keys::<Test>();
            let started = ParentKeysScan::<Test>::get();

            // Less than the pass itself needs: nothing is read.
            let overhead = pass_weight::<Test>();
            for limit in [
                Weight::zero(),
                Weight::from_parts(overhead.ref_time() - 1, u64::MAX),
                Weight::from_parts(u64::MAX, overhead.proof_size() - 1),
            ] {
                assert_eq!(
                    continue_measure_longest_parent_keys::<Test>(limit),
                    Weight::zero()
                );
            }
            // Room for the pass, and one unit short of room for a list. In time, that is the
            // two reads of a list. In proof, it is the largest list that storage can hold:
            // the pass cannot know how long the next list is.
            let admitted =
                pass_weight::<Test>().saturating_add(list_weight::<Test>(MAX_LIST_BYTES));
            assert!(admitted.proof_size() > MAX_LIST_BYTES);
            for limit in [
                Weight::from_parts(admitted.ref_time() - 1, u64::MAX),
                Weight::from_parts(u64::MAX, admitted.proof_size() - 1),
            ] {
                let used = continue_measure_longest_parent_keys::<Test>(limit);
                assert!(used.all_lte(limit));
                assert_eq!(ParentKeysScan::<Test>::get(), started);
            }
            // With that room to the unit, the pass reads a list.
            continue_measure_longest_parent_keys::<Test>(admitted);
            assert_eq!(
                ParentKeysScan::<Test>::get().map(|progress| progress.lists),
                Some(1)
            );
            assert!(!done());
        });
    }

    #[test]
    fn lists_that_change_between_passes_do_not_stop_the_measurement() {
        new_test_ext(1).execute_with(|| {
            lists(&[3, 61, 129, 100, 7]);
            kickoff_measure_longest_parent_keys::<Test>();
            continue_measure_longest_parent_keys::<Test>(time_for(2));
            let progress = ParentKeysScan::<Test>::get().unwrap();
            assert_eq!(progress.lists, 2);

            // The list that the scan stopped at is removed, and every other list changes: a
            // list within the limit can grow to the limit, and a longer one can only shrink.
            let stopped_at = progress.after.unwrap();
            for (hotkey, netuid) in ParentKeys::<Test>::iter_keys().collect::<Vec<_>>() {
                if ParentKeys::<Test>::hashed_key_for(hotkey, netuid) == stopped_at {
                    ParentKeys::<Test>::remove(hotkey, netuid);
                } else {
                    ParentKeys::<Test>::mutate(hotkey, netuid, |list| {
                        *list = parents(if list.len() > 100 { 120 } else { 100 });
                    });
                }
            }

            while !done() {
                continue_measure_longest_parent_keys::<Test>(time_for(2));
            }
            // What it recorded is no less than any list that is longer than the limit now.
            let longest_now = ParentKeys::<Test>::iter_values()
                .map(|list| list.len())
                .max()
                .unwrap();
            let recorded = LongestParentKeys::<Test>::get().unwrap() as usize;
            assert!(recorded.max(100) >= longest_now);
        });
    }

    #[test]
    fn a_list_from_before_the_limit_keeps_a_pass_within_its_limit() {
        new_test_ext(1).execute_with(|| {
            // Far longer than any list that an index hotkey reads.
            let entries = 5_000u64;
            lists(&[3, entries]);
            kickoff_measure_longest_parent_keys::<Test>();

            // The least room that lets a pass read a list.
            let limit = pass_weight::<Test>().saturating_add(list_weight::<Test>(MAX_LIST_BYTES));
            let mut charged = 0;
            while !done() {
                let used = continue_measure_longest_parent_keys::<Test>(limit);
                assert!(used.all_lte(limit), "{used:?} is more than {limit:?}");
                charged += used.proof_size();
            }

            assert_eq!(LongestParentKeys::<Test>::get(), Some(entries as u32));
            assert!(!Pallet::<Test>::index_can_read_parents());
            // Each list was charged for the bytes that it has.
            assert!(charged >= parents_bytes(entries) + parents_bytes(3));
            assert!(charged < MAX_LIST_BYTES);
        });
    }
}
