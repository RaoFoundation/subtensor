//! Upgrade existing derived records to the scheme-aware PQ authority floor.
use crate::{
    Config, DerivedAuthorities, DerivedPqVerification, ExternalAuthority, MAX_DERIVED_DEPTH,
    Pallet, VerifiedDerivedPq, WeightInfo,
};
use frame_support::{
    traits::{Get, GetStorageVersion, StorageVersion},
    weights::Weight,
};
use sp_runtime::AccountId32;

pub(super) const STORAGE_VERSION: StorageVersion = StorageVersion::new(1);

pub(super) fn install<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    if Pallet::<T>::on_chain_storage_version() < STORAGE_VERSION {
        if !DerivedPqVerification::<T>::exists() {
            DerivedPqVerification::<T>::put((1u8, None::<AccountId32>, false));
        }
        // Version 1 installs the scheme-aware reader and its persistent worker.
        STORAGE_VERSION.put::<Pallet<T>>();
        db.reads_writes(2, 2)
    } else {
        db.reads(1)
    }
}

pub(super) fn verify_next_record<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    let Some((depth, after, deeper)) = DerivedPqVerification::<T>::get() else {
        return db.reads(1);
    };
    let mut records = match after {
        Some(account) => {
            DerivedAuthorities::<T>::iter_from(DerivedAuthorities::<T>::hashed_key_for(account))
        }
        None => DerivedAuthorities::<T>::iter(),
    };
    // The measured derived lookup covers the map iteration and largest
    // descriptor. The ML-DSA lookup bounds the cursor and marker reads.
    let mut weight =
        T::WeightInfo::check_derived().saturating_add(T::WeightInfo::check_registered_mldsa65());
    if let Some((account, record)) = records.next() {
        if record.depth == depth && !VerifiedDerivedPq::<T>::contains_key(&account) {
            // Each of at most 100 dependencies needs three local map
            // lookups and the runtime's external binding lookup.
            let lookup = T::WeightInfo::check_registered_mldsa65()
                .saturating_mul(2)
                .saturating_add(T::ExternalPqAuthority::pq_query_weight());
            weight =
                weight.saturating_add(lookup.saturating_mul(record.pq_dependencies.len() as u64));
            if Pallet::<T>::verify_legacy_quorum(&record) {
                VerifiedDerivedPq::<T>::insert(&account, ());
                weight = weight.saturating_add(db.writes(1));
            }
        }
        DerivedPqVerification::<T>::put((depth, Some(account), deeper || record.depth > depth));
        weight.saturating_add(db.writes(1))
    } else if deeper && depth < MAX_DERIVED_DEPTH {
        DerivedPqVerification::<T>::put((depth.saturating_add(1), None::<AccountId32>, false));
        weight.saturating_add(db.writes(1))
    } else {
        DerivedPqVerification::<T>::kill();
        weight.saturating_add(db.writes(1))
    }
}
