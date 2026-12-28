use crate::{Runtime, hashed_auth::revoke_incompatible_proxies};
use frame_support::{traits::OnRuntimeUpgrade, weights::Weight};

const MIGRATION_NAME: &[u8] = b"revoke_incompatible_pq_proxies_v1";

/// One-shot cleanup of proxy grants that were stored while an authority change
/// left an incompatible delegate inert. Later intentional classical grants must
/// survive subsequent upgrades, so this runs only while the marker is unset.
pub struct RevokeIncompatiblePqProxies;

impl OnRuntimeUpgrade for RevokeIncompatiblePqProxies {
    fn on_runtime_upgrade() -> Weight {
        let name = MIGRATION_NAME.to_vec();
        let mut weight = <Runtime as frame_system::Config>::DbWeight::get().reads(1);
        if pallet_subtensor::HasMigrationRun::<Runtime>::get(&name) {
            return weight;
        }

        let accounts: sp_std::vec::Vec<_> =
            crate::pallet_proxy::Proxies::<Runtime>::iter_keys().collect();
        for account in accounts {
            weight =
                weight.saturating_add(<Runtime as frame_system::Config>::DbWeight::get().reads(1));
            revoke_incompatible_proxies(&account);
        }

        pallet_subtensor::HasMigrationRun::<Runtime>::insert(name, true);
        weight.saturating_add(<Runtime as frame_system::Config>::DbWeight::get().writes(1))
    }
}
