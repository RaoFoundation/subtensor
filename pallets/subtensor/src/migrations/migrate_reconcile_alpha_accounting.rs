//! One-shot reconciliation of `SubnetAlphaOut` against live on-chain alpha claims plus
//! `AlphaAssets::AlphaBurned` on every live non-root subnet, without modifying `AlphaBurned`
//! or any claim holder's balance.

use crate::{
    Config, HasMigrationRun, LendingInterface, NetworksAdded, Pallet, PendingBasketDeposits,
    PendingGammaEmission, PendingOwnerCut, PendingRootAlphaDivs, PendingServerEmission,
    PendingValidatorEmission, SubnetAlphaOut, SubnetProtocolAlpha, TotalAlphaStaked,
    UnconvertedGammaEmission,
    migrations::{migrate_seed_beta_basket, migrate_total_alpha_staked},
};
use frame_support::{
    traits::{Get, OnRuntimeUpgrade},
    weights::Weight,
};
use pallet_alpha_assets::AlphaAssetsInterface;
use sp_std::{collections::btree_map::BTreeMap, marker::PhantomData};
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

#[cfg(feature = "try-runtime")]
use codec::{Decode, Encode};
#[cfg(feature = "try-runtime")]
use frame_support::ensure;
#[cfg(feature = "try-runtime")]
use sp_runtime::TryRuntimeError;
#[cfg(feature = "try-runtime")]
use sp_std::vec::Vec;

pub const MIGRATION_NAME: &[u8] = b"reconcile_alpha_accounting_v1";

pub fn live_claims_per_subnet<T: Config>() -> (BTreeMap<NetUid, u128>, u64) {
    let (mut extra, mut reads) = T::Lending::alpha_held_per_subnet();
    let iter = PendingBasketDeposits::<T>::iter()
        .map(|(_, netuid, amount)| (netuid, amount))
        .chain(UnconvertedGammaEmission::<T>::iter().map(|(netuid, _, amount)| (netuid, amount)));
    for (netuid, amount) in iter {
        reads = reads.saturating_add(1);
        if !netuid.is_root() {
            let entry = extra.entry(netuid).or_default();
            *entry = entry.saturating_add(u128::from(amount.to_u64()));
        }
    }
    reads = reads.saturating_add(2);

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
            .saturating_add(extra.get(&netuid).copied().unwrap_or(0));
        reads = reads.saturating_add(7);
        claims.insert(netuid, sum);
    }
    reads = reads.saturating_add(1);

    (claims, reads)
}

#[cfg(feature = "try-runtime")]
fn snapshot_subnets<T: Config>() -> Vec<(NetUid, u128, u64)> {
    live_claims_per_subnet::<T>()
        .0
        .into_iter()
        .map(|(netuid, live)| (netuid, live, T::AlphaAssets::alpha_burned(netuid).to_u64()))
        .collect()
}

#[cfg(feature = "try-runtime")]
fn validate_reconciled<T: Config>(rows: &[(NetUid, u128, u64)]) -> Result<(), TryRuntimeError> {
    for &(netuid, live_claims, burned) in rows {
        let alpha_out = u128::from(SubnetAlphaOut::<T>::get(netuid).to_u64());
        let target = live_claims.saturating_add(u128::from(burned));
        if alpha_out != target {
            log::error!(
                "alpha accounting mismatch on netuid={netuid}: alpha_out={alpha_out} target={target} (live_claims={live_claims}, burned={burned})"
            );
            return Err("SubnetAlphaOut must equal live claims plus AlphaBurned".into());
        }
    }
    Ok(())
}

#[cfg(feature = "try-runtime")]
pub(crate) fn try_state<T: Config>() -> Result<(), TryRuntimeError> {
    if !HasMigrationRun::<T>::get(MIGRATION_NAME) {
        return Ok(());
    }
    validate_reconciled::<T>(&snapshot_subnets::<T>())
}

pub struct Migration<T: Config>(PhantomData<T>);

impl<T: Config> OnRuntimeUpgrade for Migration<T> {
    fn on_runtime_upgrade() -> Weight {
        let mut reads = 1u64;
        let mut writes = 0u64;

        if HasMigrationRun::<T>::get(MIGRATION_NAME) {
            return T::DbWeight::get().reads(reads);
        }

        // Defer without stamping if either prerequisite backfill is still running.
        reads = reads.saturating_add(1);
        if migrate_total_alpha_staked::in_progress::<T>() {
            log::error!(
                "reconcile_alpha_accounting_v1: deferred (TotalAlphaStaked backfill active)"
            );
            return T::DbWeight::get().reads(reads);
        }
        reads = reads.saturating_add(1);
        if migrate_seed_beta_basket::seed_beta_basket_v2_in_progress::<T>() {
            log::error!("reconcile_alpha_accounting_v1: deferred (beta-basket seed active)");
            return T::DbWeight::get().reads(reads);
        }

        let (claims, claim_reads) = live_claims_per_subnet::<T>();
        reads = reads.saturating_add(claim_reads);

        for (netuid, live_claims) in claims {
            let alpha_out = u128::from(SubnetAlphaOut::<T>::get(netuid).to_u64());
            let burned = u128::from(T::AlphaAssets::alpha_burned(netuid).to_u64());
            reads = reads.saturating_add(2);

            let target = live_claims.saturating_add(burned);
            if alpha_out > target {
                let surplus = AlphaBalance::from(
                    u64::try_from(alpha_out.saturating_sub(target)).unwrap_or(u64::MAX),
                );
                Pallet::<T>::recycle_subnet_alpha(netuid, surplus);
                reads = reads.saturating_add(3);
                writes = writes.saturating_add(3);
                log::info!(
                    "reconcile_alpha_accounting_v1: netuid={netuid} recycled_surplus={surplus}"
                );
            } else if alpha_out < target {
                let shortfall = AlphaBalance::from(
                    u64::try_from(target.saturating_sub(alpha_out)).unwrap_or(u64::MAX),
                );
                Pallet::<T>::resolve_to_alpha_out(Pallet::<T>::mint_alpha(netuid, shortfall));
                reads = reads.saturating_add(2);
                writes = writes.saturating_add(2);
                log::info!(
                    "reconcile_alpha_accounting_v1: netuid={netuid} minted_shortfall={shortfall}"
                );
            }
        }

        HasMigrationRun::<T>::insert(MIGRATION_NAME, true);
        writes = writes.saturating_add(1);
        T::DbWeight::get().reads_writes(reads, writes)
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, TryRuntimeError> {
        ensure!(
            !migrate_total_alpha_staked::in_progress::<T>()
                && !migrate_seed_beta_basket::seed_beta_basket_v2_in_progress::<T>(),
            "TotalAlphaStaked backfill and beta-basket seed must complete before reconciling alpha accounting"
        );
        Ok(snapshot_subnets::<T>().encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), TryRuntimeError> {
        let before: Vec<(NetUid, u128, u64)> =
            Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state must decode")?;
        ensure!(
            HasMigrationRun::<T>::get(MIGRATION_NAME),
            "alpha accounting reconciliation marker must be set"
        );
        let after = snapshot_subnets::<T>();
        ensure!(
            after == before,
            "reconciliation must not modify live alpha claims or AlphaBurned"
        );
        validate_reconciled::<T>(&after)
    }
}
