//! Seed the live-holdings basket sell-cap accumulator at upgrade.
//!
//! * [`crate::SubnetBasketLiveAlpha`] ← sum of current escrow holdings per subnet
//! * [`crate::SubnetBasketSellRate`] (`R`) left at 0
//! * Per-fund [`crate::BasketSellAllowance`] / [`crate::BasketSellRateLast`] left at 0
//! * [`crate::SubnetCumulativeTaoEmission`] left at 0 (grows only from forward
//!   `SubnetTaoInEmission + SubnetExcessTao` each coinbase block)
//!
//! Existing funds then earn unlock strictly from inflation that arrives while they
//! hold live alpha. Hot paths never scan all funds.

use super::*;
use frame_support::{traits::Get, weights::Weight};
use log;
use scale_info::prelude::string::String;
use sp_std::vec::Vec;
use substrate_fixed::types::U64F64;

/// `HasMigrationRun` key for this migration.
pub const MIGRATION_NAME: &[u8] = b"seed_basket_sell_cap_v1";

/// One-shot seed of per-subnet live alpha totals from current escrow holdings.
pub fn migrate_seed_basket_sell_cap<T: Config>() -> Weight {
    let mig_name: Vec<u8> = MIGRATION_NAME.to_vec();
    let mig_name_str = String::from_utf8_lossy(&mig_name);

    let mut total_weight = T::DbWeight::get().reads(1);
    if HasMigrationRun::<T>::get(&mig_name) {
        log::info!("Migration '{mig_name_str}' already executed - skipping");
        return total_weight;
    }

    log::info!("Running migration '{mig_name_str}'");

    // Sum each fund's current escrow holding into the subnet live-alpha total.
    // R / R_last / banked allowance / cumulative stay at zero.
    for (hotkey, _) in BasketShares::<T>::iter() {
        total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
        for (netuid, alpha) in Pallet::<T>::get_basket_holdings(&hotkey) {
            total_weight = total_weight.saturating_add(T::DbWeight::get().reads(1));
            if netuid.is_root() || alpha.is_zero() {
                continue;
            }
            let amount = alpha.to_u64();
            SubnetBasketLiveAlpha::<T>::mutate(netuid, |total| {
                *total = total.saturating_add(amount);
            });
            // Pin R_last at the current R (0) so the first settle after upgrade does not
            // invent entitlement from a missing watermark.
            BasketSellRateLast::<T>::insert(&hotkey, netuid, U64F64::saturating_from_num(0));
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
                for netuid in Pallet::<T>::get_all_subnet_netuids() {
                    if netuid.is_root() {
                        continue;
                    }
                    ensure!(
                        SubnetCumulativeTaoEmission::<T>::get(netuid).is_zero(),
                        "cumulative emission must not seed from SubnetTAO"
                    );
                    ensure!(
                        SubnetBasketSellRate::<T>::get(netuid)
                            == U64F64::saturating_from_num(0),
                        "sell-rate index R must start at 0"
                    );
                }
            }
            Ok(())
        }
    }
}
