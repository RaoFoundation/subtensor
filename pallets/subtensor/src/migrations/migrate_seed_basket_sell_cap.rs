//! Seed the inflation-matched basket sell allowance at upgrade.
//!
//! * [`crate::SubnetCumulativeTaoEmission`] ← [`crate::SubnetTAO`] for every non-root subnet
//!   (established pools are not frozen; includes historically deposited TAO, not only
//!   inflation — acceptable so existing funds can trade).
//! * [`crate::BasketSellBasis`] / [`crate::BasketSellBasisTotal`] ← each fund's current
//!   escrow holding on each subnet.
//! * [`crate::BasketExtractedTao`] left at zero (no historical extraction recorded).

use super::*;
use frame_support::{traits::Get, weights::Weight};
use log;
use scale_info::prelude::string::String;
use sp_std::vec::Vec;

/// `HasMigrationRun` key for this migration.
pub const MIGRATION_NAME: &[u8] = b"seed_basket_sell_cap_v1";

/// One-shot seed of cumulative inflation counters and per-fund sell bases.
pub fn migrate_seed_basket_sell_cap<T: Config>() -> Weight {
    let mig_name: Vec<u8> = MIGRATION_NAME.to_vec();
    let mig_name_str = String::from_utf8_lossy(&mig_name);

    let mut total_weight = T::DbWeight::get().reads(1);
    if HasMigrationRun::<T>::get(&mig_name) {
        log::info!("Migration '{mig_name_str}' already executed - skipping");
        return total_weight;
    }

    log::info!("Running migration '{mig_name_str}'");

    for netuid in Pallet::<T>::get_all_subnet_netuids() {
        total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
        if netuid.is_root() {
            continue;
        }
        let pool_tao = SubnetTAO::<T>::get(netuid);
        total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
        if !pool_tao.is_zero() {
            SubnetCumulativeTaoEmission::<T>::insert(netuid, pool_tao);
            total_weight = total_weight.saturating_add(T::DbWeight::get().writes(1));
        }
    }

    // Seed each fund's basis from current escrow holdings.
    for (hotkey, _) in BasketShares::<T>::iter() {
        total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
        for (netuid, alpha) in Pallet::<T>::get_basket_holdings(&hotkey) {
            total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
            if netuid.is_root() || alpha.is_zero() {
                continue;
            }
            let amount = alpha.to_u64();
            BasketSellBasis::<T>::insert(&hotkey, netuid, amount);
            BasketSellBasisTotal::<T>::mutate(netuid, |total| {
                *total = total.saturating_add(amount);
            });
            total_weight = total_weight.saturating_add(T::DbWeight::get().writes(2));
        }
    }

    HasMigrationRun::<T>::insert(&mig_name, true);
    total_weight = total_weight.saturating_add(T::DbWeight::get().writes(1));
    log::info!("Migration '{mig_name_str}' completed");
    total_weight
}

/// [`OnRuntimeUpgrade`] wrapper registered in the runtime `Migrations` tuple.
pub mod seed_basket_sell_cap {
    use super::*;
    use frame_support::traits::OnRuntimeUpgrade;
    use sp_std::marker::PhantomData;

    #[cfg(feature = "try-runtime")]
    use codec::{Decode, Encode};
    #[cfg(feature = "try-runtime")]
    use frame_support::ensure;
    #[cfg(feature = "try-runtime")]
    use sp_runtime::TryRuntimeError;

    pub struct Migration<T: Config>(PhantomData<T>);

    impl<T: Config> OnRuntimeUpgrade for Migration<T> {
        fn on_runtime_upgrade() -> Weight {
            migrate_seed_basket_sell_cap::<T>()
        }

        #[cfg(feature = "try-runtime")]
        fn pre_upgrade() -> Result<Vec<u8>, TryRuntimeError> {
            Ok(HasMigrationRun::<T>::get(MIGRATION_NAME.to_vec()).encode())
        }

        #[cfg(feature = "try-runtime")]
        fn post_upgrade(state: Vec<u8>) -> Result<(), TryRuntimeError> {
            let already_run: bool =
                Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state must decode")?;
            ensure!(
                HasMigrationRun::<T>::get(MIGRATION_NAME.to_vec()),
                "the migration must be stamped"
            );
            if !already_run {
                // Spot-check: every non-root subnet with pool TAO has a cumulative seed.
                for netuid in Pallet::<T>::get_all_subnet_netuids() {
                    if netuid.is_root() {
                        continue;
                    }
                    let pool = SubnetTAO::<T>::get(netuid);
                    if pool.is_zero() {
                        continue;
                    }
                    ensure!(
                        SubnetCumulativeTaoEmission::<T>::get(netuid) == pool,
                        "cumulative emission must seed from SubnetTAO"
                    );
                }
            }
            Ok(())
        }
    }
}
