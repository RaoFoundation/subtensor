//! Rebuild bidirectional native/H160 commitment indexes in bounded pages.
use crate::{
    CommitmentIndexRepair, Config, KeyAlg, Pallet, PqCommitmentAccountOfH160,
    PqCommitmentH160OfAccount, PqCommitmentOf, PqCommitmentOfH160, PqKeyOf, PqKeyOfH160,
    key_commitment,
};
use alloc::vec::Vec;
use frame_support::{
    traits::{Get, GetStorageVersion, StorageVersion},
    weights::Weight,
};

pub(super) const STORAGE_VERSION: StorageVersion = StorageVersion::new(1);

pub(super) fn install<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    if Pallet::<T>::on_chain_storage_version() < STORAGE_VERSION {
        if !CommitmentIndexRepair::<T>::exists() {
            CommitmentIndexRepair::<T>::put(None::<sp_core::H160>);
        }
        STORAGE_VERSION.put::<Pallet<T>>();
        return db.reads_writes(2, 2);
    }
    db.reads(1)
}

pub(super) fn repair_next_page<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    let mut weight = db.reads(1);
    if let Some(cursor) = CommitmentIndexRepair::<T>::get() {
        // Walk only H160 bindings. An unlinked native AccountId cannot
        // be inverted to an H160 by the production hash mapping.
        const PAGE_SIZE: usize = 16;
        let entries: Vec<_> = match cursor {
            Some(last) => {
                PqCommitmentOfH160::<T>::iter_from(PqCommitmentOfH160::<T>::hashed_key_for(last))
            }
            None => PqCommitmentOfH160::<T>::iter(),
        }
        .take(PAGE_SIZE)
        .collect();
        let last = entries.last().map(|(address, _)| *address);
        let complete = entries.len() < PAGE_SIZE;
        for (address, commitment) in entries {
            if let Some(account) = T::h160_binding_account(address) {
                if let Some(bound) = PqKeyOf::<T>::get(&account)
                    && key_commitment(KeyAlg::from_pq_scheme(bound.scheme), &bound.public)
                        == commitment
                    && !PqCommitmentOf::<T>::contains_key(&account)
                    && !PqKeyOfH160::<T>::contains_key(address)
                {
                    // Complete an already authenticated native reveal using the
                    // H160 commitment to independently verify the same public key.
                    PqKeyOfH160::<T>::insert(address, bound);
                    PqCommitmentOfH160::<T>::remove(address);
                    PqCommitmentH160OfAccount::<T>::remove(&account);
                    PqCommitmentAccountOfH160::<T>::remove(address);
                } else {
                    PqCommitmentH160OfAccount::<T>::insert(&account, address);
                    PqCommitmentAccountOfH160::<T>::insert(address, account);
                }
            }
            weight = weight.saturating_add(db.reads_writes(6, 4));
        }
        if complete {
            CommitmentIndexRepair::<T>::kill();
            weight = weight.saturating_add(db.reads_writes(1, 1));
        } else {
            CommitmentIndexRepair::<T>::put(last);
            weight = weight.saturating_add(db.writes(1));
        }
    }
    weight
}

#[cfg(feature = "try-runtime")]
pub(super) fn check_indices<T: Config>() -> Result<(), sp_runtime::TryRuntimeError> {
    if CommitmentIndexRepair::<T>::exists() {
        return Ok(());
    }
    for address in PqCommitmentOfH160::<T>::iter_keys() {
        let Some(account) = T::h160_binding_account(address) else {
            continue;
        };
        frame_support::ensure!(
            PqCommitmentH160OfAccount::<T>::get(&account) == Some(address)
                && PqCommitmentAccountOfH160::<T>::get(address) == Some(account),
            "missing or inconsistent H160 commitment index"
        );
    }
    Ok(())
}
