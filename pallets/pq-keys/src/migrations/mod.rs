//! Rebuild native/H160 commitment and binding indexes in bounded pages.
pub mod clear_invalid_bindings;

use crate::{
    BindingIndexProgress, CommitmentIndexRepair, Config, H160IndexProgress, KeyAlg, MigratedH160,
    Pallet, PqCommitmentAccountOfH160, PqCommitmentH160OfAccount, PqCommitmentOf,
    PqCommitmentOfH160, PqKeyOf, PqKeyOfH160, key_commitment,
};
use alloc::vec::Vec;
use frame_support::{
    traits::{Get, GetStorageVersion, StorageVersion},
    weights::Weight,
};

pub(super) const STORAGE_VERSION: StorageVersion = StorageVersion::new(1);

pub(super) fn binding_repair_pending<T: Config>() -> bool {
    matches!(
        BindingIndexProgress::<T>::get(),
        Some(H160IndexProgress::Revealed(_) | H160IndexProgress::Rotating(_))
    )
}

pub(super) fn install<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    let mut weight = db.reads(2);
    if Pallet::<T>::on_chain_storage_version() < STORAGE_VERSION {
        if !CommitmentIndexRepair::<T>::exists() {
            CommitmentIndexRepair::<T>::put(None::<sp_core::H160>);
        }
        STORAGE_VERSION.put::<Pallet<T>>();
        weight = weight.saturating_add(db.reads_writes(1, 2));
    }
    if !BindingIndexProgress::<T>::exists() {
        // This additive reverse index has its own lifecycle. Preserve the v1
        // commitment migration and resume either scan across further upgrades.
        let progress = if PqKeyOfH160::<T>::iter_keys().next().is_some() {
            H160IndexProgress::Revealed(None)
        } else if MigratedH160::<T>::iter_keys().next().is_some() {
            H160IndexProgress::Rotating(None)
        } else {
            H160IndexProgress::Complete
        };
        BindingIndexProgress::<T>::put(progress);
        weight = weight.saturating_add(db.reads_writes(2, 1));
    }
    weight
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
                    Pallet::<T>::index_binding_address(&account, address);
                    PqKeyOfH160::<T>::insert(address, bound);
                    PqCommitmentOfH160::<T>::remove(address);
                    PqCommitmentH160OfAccount::<T>::remove(&account);
                    PqCommitmentAccountOfH160::<T>::remove(address);
                } else {
                    PqCommitmentH160OfAccount::<T>::insert(&account, address);
                    PqCommitmentAccountOfH160::<T>::insert(address, account);
                }
            }
            weight = weight.saturating_add(db.reads_writes(6, 5));
        }
        if complete {
            CommitmentIndexRepair::<T>::kill();
            weight = weight.saturating_add(db.reads_writes(1, 1));
        } else {
            CommitmentIndexRepair::<T>::put(last);
            weight = weight.saturating_add(db.writes(1));
        }
    }
    weight = weight.saturating_add(db.reads(1));
    let Some(progress) = BindingIndexProgress::<T>::get() else {
        return weight;
    };
    let keys = match progress {
        H160IndexProgress::Revealed(Some(last)) => {
            PqKeyOfH160::<T>::iter_keys_from(PqKeyOfH160::<T>::hashed_key_for(last))
        }
        H160IndexProgress::Revealed(None) => PqKeyOfH160::<T>::iter_keys(),
        H160IndexProgress::Rotating(Some(last)) => {
            MigratedH160::<T>::iter_keys_from(MigratedH160::<T>::hashed_key_for(last))
        }
        H160IndexProgress::Rotating(None) => MigratedH160::<T>::iter_keys(),
        H160IndexProgress::Complete => return weight,
    };
    const PAGE_SIZE: usize = 16;
    let mut last = None;
    let mut count = 0usize;
    for address in keys.take(PAGE_SIZE) {
        if let Some(account) = T::h160_binding_account(address) {
            Pallet::<T>::index_binding_address(&account, address);
        }
        last = Some(address);
        count = count.saturating_add(1);
        weight = weight.saturating_add(db.reads_writes(3, 1));
    }
    let next = match progress {
        H160IndexProgress::Revealed(_) if count == PAGE_SIZE => H160IndexProgress::Revealed(last),
        H160IndexProgress::Revealed(_) => H160IndexProgress::Rotating(None),
        H160IndexProgress::Rotating(_) if count == PAGE_SIZE => H160IndexProgress::Rotating(last),
        _ => H160IndexProgress::Complete,
    };
    BindingIndexProgress::<T>::put(next);
    weight = weight.saturating_add(db.reads_writes(1, 1));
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
    if !binding_repair_pending::<T>() {
        for address in PqKeyOfH160::<T>::iter_keys().chain(MigratedH160::<T>::iter_keys()) {
            if let Some(account) = T::h160_binding_account(address)
                && address.as_bytes() != &AsRef::<[u8; 32]>::as_ref(&account)[..20]
            {
                frame_support::ensure!(
                    crate::BindingH160OfAccount::<T>::get(account) == Some(address),
                    "missing H160 reverse binding"
                );
            }
        }
    }
    Ok(())
}
