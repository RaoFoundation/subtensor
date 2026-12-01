use super::*;
use frame_support::{traits::Get, weights::Weight};
use sp_std::vec::Vec;
use subtensor_runtime_common::NetUid;

/// `HasMigrationRun` key for this migration.
pub const MIGRATION_NAME: &[u8] = b"seed_slow_price_v1";

/// Seeds [`SubnetSlowPrice`] of every existing subnet from its moving price
/// ([`Pallet::get_moving_alpha_price`]), so the deregistration ranking of the first block
/// after the upgrade is the one of the last block before it. Runs once.
pub fn migrate_seed_slow_price<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    if HasMigrationRun::<T>::get(MIGRATION_NAME) {
        return db.reads(1);
    }
    let netuids = live_subnets::<T>();
    for netuid in netuids.iter().copied() {
        SubnetSlowPrice::<T>::insert(netuid, Pallet::<T>::get_moving_alpha_price(netuid));
    }
    HasMigrationRun::<T>::insert(MIGRATION_NAME, true);
    log::info!(target: "runtime", "seed_slow_price: seeded {} subnets", netuids.len());
    let seeded = netuids.len() as u64;
    // Per subnet: its `NetworksAdded` key, its mechanism and its moving price, then S.
    db.reads_writes(
        seeded.saturating_mul(3).saturating_add(1),
        seeded.saturating_add(1),
    )
}

fn live_subnets<T: Config>() -> Vec<NetUid> {
    NetworksAdded::<T>::iter()
        .filter(|(netuid, added)| *added && !netuid.is_root())
        .map(|(netuid, _)| netuid)
        .collect()
}

/// [`OnRuntimeUpgrade`] wrapper for [`migrate_seed_slow_price`], registered in the runtime
/// `Migrations` tuple so try-runtime checks the seed against real network state.
pub mod seed_slow_price {
    use super::*;
    use frame_support::traits::OnRuntimeUpgrade;
    use sp_std::marker::PhantomData;

    pub struct Migration<T: Config>(PhantomData<T>);

    impl<T: Config> OnRuntimeUpgrade for Migration<T> {
        fn on_runtime_upgrade() -> Weight {
            migrate_seed_slow_price::<T>()
        }

        /// Whether the migration had run, and every live subnet's moving price.
        #[cfg(feature = "try-runtime")]
        fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
            use codec::Encode;
            let prices: Vec<(NetUid, u128)> = live_subnets::<T>()
                .into_iter()
                .map(|netuid| {
                    (
                        netuid,
                        Pallet::<T>::get_moving_alpha_price(netuid).to_bits(),
                    )
                })
                .collect();
            Ok((HasMigrationRun::<T>::get(MIGRATION_NAME), prices).encode())
        }

        /// The migration is stamped and every live subnet has a slow price; after the seeding
        /// run each one equals the subnet's moving price before the upgrade.
        #[cfg(feature = "try-runtime")]
        fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
            use codec::Decode;
            use frame_support::ensure;
            let (already_run, prices): (bool, Vec<(NetUid, u128)>) =
                Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state must decode")?;
            ensure!(
                HasMigrationRun::<T>::get(MIGRATION_NAME),
                "seed_slow_price: the migration must be stamped"
            );
            for (netuid, moving) in prices {
                let slow = SubnetSlowPrice::<T>::get(netuid)
                    .ok_or("seed_slow_price: a live subnet has no slow price")?;
                ensure!(
                    already_run || slow.to_bits() == moving,
                    "seed_slow_price: the slow price is not the moving price"
                );
            }
            Ok(())
        }
    }
}
