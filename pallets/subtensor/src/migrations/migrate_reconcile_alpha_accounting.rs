//! One-shot reconciliation of per-subnet ALPHA accounting counters.
//!
//! For every live non-root subnet, reconciles [`crate::SubnetAlphaOut`] and
//! [`pallet_alpha_assets::AlphaBurned`] against live on-chain alpha claims so
//!
//! `SubnetAlphaOut == TotalAlphaStaked + SubnetProtocolAlpha + AlphaBurned
//!                  + Pending{Server,Validator,RootAlphaDivs,OwnerCut,Gamma}Emission
//!                  + sum(UnconvertedGammaEmission) + sum(PendingBasketDeposits)
//!                  + lending_long_alpha`
//!
//! holds to the exact rao without modifying any user stake, protocol balance,
//! pending emission, basket deposit, gamma holding, or lending position.

use crate::{
    Config, HasMigrationRun, LendingInterface, NetworksAdded, Pallet, PendingBasketDeposits,
    PendingGammaEmission, PendingOwnerCut, PendingRootAlphaDivs, PendingServerEmission,
    PendingValidatorEmission, SubnetAlphaOut, SubnetProtocolAlpha, TotalAlphaStaked,
    UnconvertedGammaEmission, migrations::migrate_total_alpha_staked,
};
use frame_support::{traits::Get, weights::Weight};
use pallet_alpha_assets::AlphaAssetsInterface;
use sp_std::collections::btree_map::BTreeMap;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

/// `HasMigrationRun` key for this migration.
pub const MIGRATION_NAME: &[u8] = b"reconcile_alpha_accounting_v1";

/// Sums every non-burn live alpha claim for each live non-root subnet.
pub fn live_claims_per_subnet<T: Config>() -> (BTreeMap<NetUid, u128>, u64) {
    let mut reads = 0u64;

    let mut pending_basket = BTreeMap::<NetUid, u128>::new();
    for (_hotkey, netuid, amount) in PendingBasketDeposits::<T>::iter() {
        reads = reads.saturating_add(1);
        if !netuid.is_root() {
            let entry = pending_basket.entry(netuid).or_default();
            *entry = entry.saturating_add(u128::from(amount.to_u64()));
        }
    }
    reads = reads.saturating_add(1);

    let mut unconverted_gamma = BTreeMap::<NetUid, u128>::new();
    for (netuid, _target, amount) in UnconvertedGammaEmission::<T>::iter() {
        reads = reads.saturating_add(1);
        if !netuid.is_root() {
            let entry = unconverted_gamma.entry(netuid).or_default();
            *entry = entry.saturating_add(u128::from(amount.to_u64()));
        }
    }
    reads = reads.saturating_add(1);

    let (lending_held, lending_reads) = T::Lending::alpha_held_per_subnet();
    reads = reads.saturating_add(lending_reads);

    let mut claims = BTreeMap::<NetUid, u128>::new();
    for (netuid, added) in NetworksAdded::<T>::iter() {
        reads = reads.saturating_add(1);
        if !added || netuid.is_root() {
            continue;
        }
        let sum = u128::from(TotalAlphaStaked::<T>::get(netuid).to_u64())
            .saturating_add(u128::from(SubnetProtocolAlpha::<T>::get(netuid).to_u64()))
            .saturating_add(u128::from(PendingServerEmission::<T>::get(netuid).to_u64()))
            .saturating_add(u128::from(
                PendingValidatorEmission::<T>::get(netuid).to_u64(),
            ))
            .saturating_add(u128::from(PendingRootAlphaDivs::<T>::get(netuid).to_u64()))
            .saturating_add(u128::from(PendingOwnerCut::<T>::get(netuid).to_u64()))
            .saturating_add(u128::from(PendingGammaEmission::<T>::get(netuid).to_u64()))
            .saturating_add(pending_basket.get(&netuid).copied().unwrap_or(0))
            .saturating_add(unconverted_gamma.get(&netuid).copied().unwrap_or(0))
            .saturating_add(lending_held.get(&netuid).copied().unwrap_or(0));
        reads = reads.saturating_add(7);
        claims.insert(netuid, sum);
    }
    reads = reads.saturating_add(1);

    (claims, reads)
}

/// One-shot reconciliation of `SubnetAlphaOut` and `AlphaAssets::AlphaBurned`
/// against live claims for every live non-root subnet.
pub fn migrate_reconcile_alpha_accounting<T: Config>() -> Weight {
    let migration_name = MIGRATION_NAME.to_vec();
    let mut reads = 1u64;
    let mut writes = 0u64;

    if HasMigrationRun::<T>::get(&migration_name) {
        return T::DbWeight::get().reads(reads);
    }

    // Do not reconcile while TotalAlphaStaked is still being backfilled, or staked
    // alpha would be misclassified as surplus. Leave unstamped so the next upgrade retries.
    reads = reads.saturating_add(1);
    if migrate_total_alpha_staked::in_progress::<T>() {
        log::error!(
            "reconcile_alpha_accounting_v1: deferred because TotalAlphaStaked backfill is in progress"
        );
        return T::DbWeight::get().reads(reads);
    }

    let (claims, claim_reads) = live_claims_per_subnet::<T>();
    reads = reads.saturating_add(claim_reads);

    let mut rebased = 0u64;
    let mut recycled = 0u64;
    let mut minted = 0u64;

    for (netuid, live_claims) in claims {
        let alpha_out = u128::from(SubnetAlphaOut::<T>::get(netuid).to_u64());
        let burned = u128::from(T::AlphaAssets::alpha_burned(netuid).to_u64());
        reads = reads.saturating_add(2);

        let accounted = live_claims.saturating_add(burned);
        if alpha_out > accounted {
            let surplus = AlphaBalance::from(
                u64::try_from(alpha_out.saturating_sub(accounted)).unwrap_or(u64::MAX),
            );
            Pallet::<T>::recycle_subnet_alpha(netuid, surplus);
            // SubnetAlphaOut + AlphaRecycled + TotalAlphaIssuance
            reads = reads.saturating_add(3);
            writes = writes.saturating_add(3);
            recycled = recycled.saturating_add(1);
            log::info!("reconcile_alpha_accounting_v1: netuid={netuid} recycled_surplus={surplus}");
        } else if alpha_out < accounted {
            if alpha_out >= live_claims {
                let excess_burned = AlphaBalance::from(
                    u64::try_from(accounted.saturating_sub(alpha_out)).unwrap_or(u64::MAX),
                );
                T::AlphaAssets::rebase_alpha_counters(
                    netuid,
                    AlphaBalance::ZERO,
                    excess_burned,
                    AlphaBalance::ZERO,
                );
                reads = reads.saturating_add(1);
                writes = writes.saturating_add(1);
                rebased = rebased.saturating_add(1);
                log::info!(
                    "reconcile_alpha_accounting_v1: netuid={netuid} rebased_burned={excess_burned}"
                );
            } else {
                if burned > 0 {
                    let burned_balance =
                        AlphaBalance::from(u64::try_from(burned).unwrap_or(u64::MAX));
                    T::AlphaAssets::rebase_alpha_counters(
                        netuid,
                        AlphaBalance::ZERO,
                        burned_balance,
                        AlphaBalance::ZERO,
                    );
                    reads = reads.saturating_add(1);
                    writes = writes.saturating_add(1);
                }
                let shortfall = AlphaBalance::from(
                    u64::try_from(live_claims.saturating_sub(alpha_out)).unwrap_or(u64::MAX),
                );
                Pallet::<T>::resolve_to_alpha_out(Pallet::<T>::mint_alpha(netuid, shortfall));
                // TotalAlphaIssuance + SubnetAlphaOut
                reads = reads.saturating_add(2);
                writes = writes.saturating_add(2);
                minted = minted.saturating_add(1);
                log::info!(
                    "reconcile_alpha_accounting_v1: netuid={netuid} cleared_burned={burned} minted_shortfall={shortfall}"
                );
            }
        }
    }

    HasMigrationRun::<T>::insert(&migration_name, true);
    writes = writes.saturating_add(1);

    log::info!(
        "reconcile_alpha_accounting_v1: rebased_burned={rebased}, recycled_surplus={recycled}, minted_shortfall={minted}"
    );
    T::DbWeight::get().reads_writes(reads, writes)
}

/// [`OnRuntimeUpgrade`](frame_support::traits::OnRuntimeUpgrade) wrapper with
/// try-runtime validation, registered in the runtime `Migrations` tuple.
pub mod reconcile_alpha_accounting {
    use super::*;
    use frame_support::traits::OnRuntimeUpgrade;
    use sp_std::marker::PhantomData;

    #[cfg(feature = "try-runtime")]
    use codec::{Decode, Encode};
    #[cfg(feature = "try-runtime")]
    use frame_support::ensure;
    #[cfg(feature = "try-runtime")]
    use sp_runtime::TryRuntimeError;
    #[cfg(feature = "try-runtime")]
    use sp_std::vec::Vec;

    #[cfg(feature = "try-runtime")]
    #[derive(Encode, Decode)]
    struct PreUpgradeState {
        live_claims: Vec<(NetUid, u128)>,
        already_ran: bool,
    }

    #[cfg(feature = "try-runtime")]
    fn validate_reconciled<T: Config>(
        claims: &BTreeMap<NetUid, u128>,
    ) -> Result<(), TryRuntimeError> {
        for (&netuid, &live_claims) in claims {
            let alpha_out = u128::from(SubnetAlphaOut::<T>::get(netuid).to_u64());
            let burned = u128::from(T::AlphaAssets::alpha_burned(netuid).to_u64());
            ensure!(
                alpha_out == live_claims.saturating_add(burned),
                "SubnetAlphaOut must equal live claims plus AlphaBurned"
            );
        }
        Ok(())
    }

    /// Enforce exact rao-level alpha conservation on every block once the one-shot
    /// reconciliation has stamped `HasMigrationRun`.
    #[cfg(feature = "try-runtime")]
    pub(crate) fn try_state<T: Config>() -> Result<(), TryRuntimeError> {
        if !HasMigrationRun::<T>::get(MIGRATION_NAME.to_vec()) {
            return Ok(());
        }
        let (claims, _) = live_claims_per_subnet::<T>();
        validate_reconciled::<T>(&claims)
    }

    pub struct Migration<T: Config>(PhantomData<T>);

    impl<T: Config> OnRuntimeUpgrade for Migration<T> {
        fn on_runtime_upgrade() -> Weight {
            migrate_reconcile_alpha_accounting::<T>()
        }

        #[cfg(feature = "try-runtime")]
        fn pre_upgrade() -> Result<Vec<u8>, TryRuntimeError> {
            ensure!(
                !migrate_total_alpha_staked::in_progress::<T>(),
                "TotalAlphaStaked backfill must complete before reconciling alpha accounting"
            );
            let (claims, _) = live_claims_per_subnet::<T>();
            Ok(PreUpgradeState {
                live_claims: claims.into_iter().collect(),
                already_ran: HasMigrationRun::<T>::get(MIGRATION_NAME.to_vec()),
            }
            .encode())
        }

        #[cfg(feature = "try-runtime")]
        fn post_upgrade(state: Vec<u8>) -> Result<(), TryRuntimeError> {
            let before: PreUpgradeState =
                Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state must decode")?;
            ensure!(
                HasMigrationRun::<T>::get(MIGRATION_NAME.to_vec()),
                "alpha accounting reconciliation marker must be set"
            );
            let (after_claims, _) = live_claims_per_subnet::<T>();
            let before_claims: BTreeMap<NetUid, u128> = before.live_claims.into_iter().collect();
            ensure!(
                after_claims == before_claims,
                "reconciliation must not modify live alpha claims"
            );
            if !before.already_ran {
                validate_reconciled::<T>(&after_claims)?;
            }
            Ok(())
        }
    }
}

#[cfg(all(test, feature = "try-runtime"))]
mod try_runtime_tests {
    use super::*;
    use crate::tests::mock::{Test, new_test_ext};
    use frame_support::traits::OnRuntimeUpgrade;

    type Migration = reconcile_alpha_accounting::Migration<Test>;

    #[test]
    fn try_runtime_hooks_verify_reconciled_alpha_accounting() {
        new_test_ext(1).execute_with(|| {
            let sn_over_burned = NetUid::from(1u16);
            let sn_surplus = NetUid::from(2u16);
            NetworksAdded::<Test>::insert(sn_over_burned, true);
            NetworksAdded::<Test>::insert(sn_surplus, true);

            TotalAlphaStaked::<Test>::insert(sn_over_burned, AlphaBalance::from(1_000u64));
            SubnetAlphaOut::<Test>::insert(sn_over_burned, AlphaBalance::from(1_500u64));
            let _ = <Test as Config>::AlphaAssets::burn_alpha(
                sn_over_burned,
                AlphaBalance::from(800u64),
            );

            TotalAlphaStaked::<Test>::insert(sn_surplus, AlphaBalance::from(1_000u64));
            SubnetAlphaOut::<Test>::insert(sn_surplus, AlphaBalance::from(1_250u64));
            let _ =
                <Test as Config>::AlphaAssets::burn_alpha(sn_surplus, AlphaBalance::from(100u64));

            let state = Migration::pre_upgrade().expect("pre_upgrade succeeds");
            let _ = Migration::on_runtime_upgrade();
            Migration::post_upgrade(state).expect("post_upgrade succeeds");
            reconcile_alpha_accounting::try_state::<Test>().expect("try_state succeeds");

            // Second run after stamp is a no-op and still passes hooks.
            let state2 = Migration::pre_upgrade().expect("second pre_upgrade succeeds");
            let weight2 = Migration::on_runtime_upgrade();
            assert_eq!(
                weight2,
                <Test as frame_system::Config>::DbWeight::get().reads(1)
            );
            Migration::post_upgrade(state2).expect("second post_upgrade succeeds");

            // Introducing a 1-rao leak after reconciliation must fail try_state.
            SubnetAlphaOut::<Test>::insert(sn_surplus, AlphaBalance::from(1_101u64));
            assert!(reconcile_alpha_accounting::try_state::<Test>().is_err());
        });
    }
}
