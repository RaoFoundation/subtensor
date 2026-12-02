use super::*;
#[cfg(feature = "try-runtime")]
use codec::{Decode, Encode};
#[cfg(feature = "try-runtime")]
use frame_support::ensure;
use frame_support::{traits::Get, weights::Weight};
use sp_std::vec::Vec;
use subtensor_runtime_common::NetUid;

/// `HasMigrationRun` key for this migration.
pub const MIGRATION_NAME: &[u8] = b"seed_slow_price_v1";

/// Seeds [`SubnetSlowPrice`] of every live subnet that has none from its moving price
/// ([`Pallet::get_moving_alpha_price`]), and writes the default [`SlowPriceTimeConstant`] if
/// none is stored, so a later change of the default does not move a live chain. Runs once.
///
/// A subnet that already has a slow price keeps it: a chain that started with this pallet
/// seeded each subnet at its registration.
pub fn migrate_seed_slow_price<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    if HasMigrationRun::<T>::get(MIGRATION_NAME) {
        return db.reads(1);
    }
    let netuids = live_subnets::<T>();
    let mut seeded: u64 = 0;
    for netuid in netuids.iter().copied() {
        if !SubnetSlowPrice::<T>::contains_key(netuid) {
            SubnetSlowPrice::<T>::insert(netuid, Pallet::<T>::get_moving_alpha_price(netuid));
            seeded = seeded.saturating_add(1);
        }
    }
    if !SlowPriceTimeConstant::<T>::exists() {
        SlowPriceTimeConstant::<T>::put(DefaultSlowPriceTimeConstant::<T>::get());
    }
    HasMigrationRun::<T>::insert(MIGRATION_NAME, true);
    log::info!(target: "runtime", "seed_slow_price: seeded {seeded} subnets");
    let listed = netuids.len() as u64;
    // Per subnet: its `NetworksAdded` key and its slow price; per seeded subnet its mechanism
    // and its moving price, then S. Then the time constant and the marker.
    db.reads_writes(
        listed
            .saturating_mul(2)
            .saturating_add(seeded.saturating_mul(2))
            .saturating_add(2),
        seeded.saturating_add(2),
    )
}

fn live_subnets<T: Config>() -> Vec<NetUid> {
    NetworksAdded::<T>::iter()
        .filter(|(netuid, added)| *added && !netuid.is_root())
        .map(|(netuid, _)| netuid)
        .collect()
}

/// [`OnRuntimeUpgrade`](frame_support::traits::OnRuntimeUpgrade) wrapper for
/// [`migrate_seed_slow_price`], registered in the runtime `Migrations` tuple so try-runtime
/// checks the seed against real network state.
pub mod seed_slow_price {
    use super::*;
    use frame_support::traits::OnRuntimeUpgrade;
    use sp_std::marker::PhantomData;

    pub struct Migration<T: Config>(PhantomData<T>);

    impl<T: Config> OnRuntimeUpgrade for Migration<T> {
        fn on_runtime_upgrade() -> Weight {
            migrate_seed_slow_price::<T>()
        }

        /// Whether the migration had run, and for every live subnet its moving price and the
        /// slow price it already had, if any.
        #[cfg(feature = "try-runtime")]
        fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
            let prices: Vec<(NetUid, u128, Option<u128>)> = live_subnets::<T>()
                .into_iter()
                .map(|netuid| {
                    (
                        netuid,
                        Pallet::<T>::get_moving_alpha_price(netuid).to_bits(),
                        SubnetSlowPrice::<T>::get(netuid).map(|slow| slow.to_bits()),
                    )
                })
                .collect();
            Ok((HasMigrationRun::<T>::get(MIGRATION_NAME), prices).encode())
        }

        /// The migration is stamped, the time constant is stored and every live subnet has a
        /// slow price: the one it had, or its moving price before the upgrade.
        #[cfg(feature = "try-runtime")]
        fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
            let (already_run, prices): (bool, Vec<(NetUid, u128, Option<u128>)>) =
                Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state must decode")?;
            ensure!(
                HasMigrationRun::<T>::get(MIGRATION_NAME),
                "seed_slow_price: the migration must be stamped"
            );
            ensure!(
                SlowPriceTimeConstant::<T>::exists(),
                "seed_slow_price: the time constant must be stored"
            );
            for (netuid, moving, had) in prices {
                let slow = SubnetSlowPrice::<T>::get(netuid)
                    .ok_or("seed_slow_price: a live subnet has no slow price")?;
                ensure!(
                    already_run || slow.to_bits() == had.unwrap_or(moving),
                    "seed_slow_price: the slow price is neither kept nor the moving price"
                );
            }
            Ok(())
        }
    }
}
