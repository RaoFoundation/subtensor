use crate::{Runtime, hashed_auth::revoke_incompatible_proxies};
use frame_support::{
    traits::{GetStorageVersion, OnRuntimeUpgrade, StorageVersion},
    weights::Weight,
};
use sp_std::collections::btree_set::BTreeSet;

/// One-shot cleanup of proxy grants that an earlier authority change left stored
/// but inert. Chains created at genesis on this runtime already have proxy
/// storage version 1, so they skip the cleanup. Later upgrades see version 1
/// and leave intentional classical grants in place.
pub struct RevokeIncompatiblePqProxies;

impl OnRuntimeUpgrade for RevokeIncompatiblePqProxies {
    fn on_runtime_upgrade() -> Weight {
        let db = <Runtime as frame_system::Config>::DbWeight::get();
        let mut weight = db.reads(1);
        if crate::Proxy::on_chain_storage_version() >= StorageVersion::new(1) {
            return weight;
        }

        let mut accounts = BTreeSet::new();
        for account in pallet_hashed_accounts::Accounts::<Runtime>::iter_keys() {
            weight = weight.saturating_add(db.reads(1));
            accounts.insert(account);
        }
        for account in pallet_hashed_accounts::MlDsaAccounts::<Runtime>::iter_keys() {
            weight = weight.saturating_add(db.reads(1));
            accounts.insert(account);
        }
        for account in pallet_hashed_accounts::DerivedAuthorities::<Runtime>::iter_keys() {
            weight = weight.saturating_add(db.reads(1));
            accounts.insert(account);
        }
        for account in pallet_hashed_accounts::StatelessPqAuthorities::<Runtime>::iter_keys() {
            weight = weight.saturating_add(db.reads(1));
            accounts.insert(account);
        }
        for account in pallet_pq_keys::PqKeyOf::<Runtime>::iter_keys() {
            weight = weight.saturating_add(db.reads(1));
            accounts.insert(account);
        }
        for account in pallet_pq_keys::PqCommitmentOf::<Runtime>::iter_keys() {
            weight = weight.saturating_add(db.reads(1));
            accounts.insert(account);
        }

        for account in accounts {
            let (proxies, _) = crate::pallet_proxy::Proxies::<Runtime>::get(&account);
            let grants = proxies.len() as u64;
            // Proxies read, compatibility checks, delegate removal, fee-consent
            // cleanup, announcement invalidation, and deposit unreserve.
            weight = weight
                .saturating_add(db.reads(4))
                .saturating_add(db.reads(grants.saturating_mul(24)))
                .saturating_add(db.writes(grants.saturating_mul(8)));
            revoke_incompatible_proxies(&account);
        }

        StorageVersion::new(1).put::<crate::Proxy>();
        weight.saturating_add(db.writes(1))
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<sp_std::vec::Vec<u8>, sp_runtime::TryRuntimeError> {
        Ok(codec::Encode::encode(
            &crate::Proxy::on_chain_storage_version(),
        ))
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(_state: sp_std::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        frame_support::ensure!(
            crate::Proxy::on_chain_storage_version() >= StorageVersion::new(1),
            "proxy storage version was not advanced to 1"
        );
        Ok(())
    }
}
