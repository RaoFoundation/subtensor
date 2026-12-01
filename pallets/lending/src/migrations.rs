//! Storage migrations.
//!
//! * v1 ([`migrate_to_v1`]) initialises the pallet on a chain that has no lending storage.
//! * v2 ([`migrate_to_v2`]) moves a chain initialised under the v2.1 layout to v2.2: lending
//!   keeps no price of its own (the runtime's slow price `S` replaces the rings), a short is
//!   covered on its own and stores its floor, a dissolved subnet's shorts settle at `S`,
//!   `Enabled` is `IsShortingEnabled` and interest is burned.
//!
//! A chain that runs v1 now is initialised in the v2.2 layout, so v2 has nothing to do there.

use core::marker::PhantomData;

use codec::Decode;
#[cfg(feature = "try-runtime")]
use codec::Encode;
use frame_support::{
    BoundedVec,
    migration::{clear_storage_prefix, take_storage_value},
    traits::{ConstU32, Get, OnRuntimeUpgrade, PalletInfoAccess, StorageVersion},
    weights::Weight,
};
use frame_system::pallet_prelude::BlockNumberFor;

use crate::{
    Config, DeregParamsStore, DissolutionSettlements, DissolvingSubnets, HasMigrationRun,
    IsShortingEnabled, LendingParamsStore, LendingPoolInterface, LongParamsStore, Pallet,
    PendingDeregParams, PendingLendingParams, PendingShortParams, Positions, ShortParamsStore,
    WeightInfo,
    dissolution::{Dissolving, Settlement, SettlementStage},
    math::fixed::Price,
    params::{DeregParams, LendingParams, LongParams, ShortParams},
    types::{Accrual, Leg, Position},
};

/// Key of [`migrate_to_v1`] in `HasMigrationRun`.
const V1_KEY: &[u8] = b"lending_v1";
/// Key of [`migrate_to_v2`] in `HasMigrationRun`.
const V2_KEY: &[u8] = b"lending_v2";

/// The per-subnet storages v2.2 deletes: the TWAP and rank rings with their published price
/// and generations, the pool-TAO EMA and the interest totals.
const REMOVED_MAPS: [&[u8]; 6] = [
    b"TwapRing",
    b"RankRing",
    b"RankPrice",
    b"RankRingGeneration",
    b"PoolTaoEma",
    b"InterestTotals",
];
/// The single value v2.2 deletes with them.
const REMOVED_VALUE: &[u8] = b"RankGeneration";
/// `Enabled`, which v2.2 stores as `IsShortingEnabled`.
const OLD_SWITCH: &[u8] = b"Enabled";

/// Most keys [`migrate_to_v2`] clears from one removed map. Each is keyed by `NetUid`, a `u16`,
/// so this bounds the map; a chain holds a few hundred.
const MAX_KEYS_PER_MAP: u32 = 1 << 16;

fn key(name: &[u8]) -> BoundedVec<u8, ConstU32<32>> {
    BoundedVec::truncate_from(name.to_vec())
}

/// Whether [`migrate_to_v1`] or a genesis build has initialised the pallet.
#[must_use]
pub fn has_run<T: Config>() -> bool {
    HasMigrationRun::<T>::get(key(V1_KEY))
}

/// Marks the pallet as initialised in the current layout.
fn mark_current<T: Config>() {
    HasMigrationRun::<T>::insert(key(V1_KEY), true);
    HasMigrationRun::<T>::insert(key(V2_KEY), true);
}

/// v0 -> current: writes the launch parameters and registers the pallet hotkey
/// ([`Pallet::initialize_custody`], itself idempotent); a failure there leaves the rest of the
/// initialisation in place. `IsShortingEnabled` and `LongsEnabled` are left false (SPEC P1,
/// L1). Runs once: guarded by its `HasMigrationRun` entry, which a genesis build sets too.
pub fn migrate_to_v1<T: Config>() -> Weight {
    if has_run::<T>() {
        return T::DbWeight::get().reads(1);
    }
    LendingParamsStore::<T>::put(LendingParams::default());
    ShortParamsStore::<T>::put(ShortParams::default());
    LongParamsStore::<T>::put(LongParams::default());
    DeregParamsStore::<T>::put(DeregParams::default());
    // Best effort here: the hotkey is unregistered only if another account already owns that
    // address, and `initialize_custody` can be called again and checked by the runtime upgrade.
    let _ = Pallet::<T>::initialize_custody();
    StorageVersion::new(2).put::<Pallet<T>>();
    mark_current::<T>();
    // The measured run registers a pallet hotkey that the chain already knows; the first
    // registration also writes the hotkey's owner.
    T::DbWeight::get()
        .writes(1)
        .saturating_add(T::WeightInfo::migrate_to_v1())
}

/// `LendingParams` as v2.1 stored it.
#[derive(Decode)]
struct LendingParamsV1 {
    apr_bps: u32,
    rate_k: u8,
    rate_cap_bps: u32,
    rate_delay_blocks: u32,
    charge_interval_blocks: u32,
    min_pool_tao: u64,
    min_notional: u64,
    deposit: u64,
    _twap_samples: u32,
    _twap_interval_blocks: u32,
}

impl From<LendingParamsV1> for LendingParams {
    /// The TWAP window goes; the yield margin starts at its launch value.
    fn from(old: LendingParamsV1) -> Self {
        Self {
            apr_bps: old.apr_bps,
            rate_k: old.rate_k,
            rate_cap_bps: old.rate_cap_bps,
            rate_delay_blocks: old.rate_delay_blocks,
            charge_interval_blocks: old.charge_interval_blocks,
            min_pool_tao: old.min_pool_tao,
            min_notional: old.min_notional,
            deposit: old.deposit,
            ..Self::default()
        }
    }
}

/// `ShortParams` as v2.1 stored it.
#[derive(Decode)]
struct ShortParamsV1 {
    _stress_bps: u32,
    open_limit_bps: u32,
}

impl From<ShortParamsV1> for ShortParams {
    /// The whole-book stress has no v2.2 meaning: the cover multiple, the floor discount and
    /// the spot gap start at their launch values.
    fn from(old: ShortParamsV1) -> Self {
        Self {
            open_limit_bps: old.open_limit_bps,
            ..Self::default()
        }
    }
}

/// `DeregParams` as v2.1 stored it.
#[derive(Decode)]
struct DeregParamsV1 {
    _zone_bps: u32,
    _pool_tao_ema_blocks: u32,
    _rank_window_days: u32,
    max_long_positions_per_subnet: u32,
}

impl From<DeregParamsV1> for DeregParams {
    fn from(old: DeregParamsV1) -> Self {
        Self {
            max_long_positions_per_subnet: old.max_long_positions_per_subnet,
        }
    }
}

/// A position as v2.1 stored it: its short leg has no floor.
#[derive(Decode)]
struct PositionV1<BlockNumber> {
    collateral: u64,
    deposit: u64,
    opened_at: BlockNumber,
    accrual: Accrual<BlockNumber>,
    charge_at: BlockNumber,
    leg: LegV1,
}

#[derive(Decode)]
enum LegV1 {
    Short { minted: u64, proceeds: u64 },
    Long { locked_alpha: u64, debt: u64 },
}

impl<BlockNumber> From<PositionV1<BlockNumber>> for Position<BlockNumber> {
    /// A short open at the upgrade gets a zero floor: no mint of it stored one, so at a
    /// deregistration it pays the slow price and nothing above it.
    fn from(old: PositionV1<BlockNumber>) -> Self {
        Self {
            collateral: old.collateral,
            deposit: old.deposit,
            opened_at: old.opened_at,
            accrual: old.accrual,
            charge_at: old.charge_at,
            leg: match old.leg {
                LegV1::Short { minted, proceeds } => Leg::Short {
                    minted,
                    proceeds,
                    floor: Price::from_bits(0),
                },
                LegV1::Long { locked_alpha, debt } => Leg::Long { locked_alpha, debt },
            },
        }
    }
}

/// `Dissolving` as v2.1 stored it.
#[derive(Decode)]
struct DissolvingV1 {
    _t_flag: u64,
    lending_alpha: u64,
    settled_tao: u64,
}

/// `Settlement` as v2.1 stored it: `rate` was the dereg rate `r`, zero while `Accruing`.
#[derive(Decode)]
struct SettlementV1<AccountId, BlockNumber> {
    stage: SettlementStageV1,
    at: BlockNumber,
    rate: Price,
    cursor: Option<AccountId>,
}

#[derive(Decode)]
enum SettlementStageV1 {
    Accruing,
    Settling,
    Retrying,
    Done,
}

/// v1 -> v2, the v2.2 layout. Guarded by its `HasMigrationRun` entry, so a second run reads
/// one value and writes nothing.
///
/// 1. Clears every deleted storage ([`REMOVED_MAPS`], [`REMOVED_VALUE`]), at most
///    [`MAX_KEYS_PER_MAP`] keys of each map.
/// 2. Re-encodes the three changed parameter groups and their pending twins: `LendingParams`
///    loses the TWAP window, `ShortParams::stress_bps` becomes `cover_bps` at its launch value
///    and `DeregParams` keeps only the longs cap.
/// 3. Moves `Enabled` to `IsShortingEnabled`.
/// 4. Gives every open short a zero floor: it settles at the slow price.
/// 5. Re-encodes the records of a dissolution under way: `Dissolving` loses `t_flag`. A
///    settlement that had read its dereg rate finishes at that rate, so every short of the
///    subnet settles at one price; one that was still accruing starts its walk again and
///    settles at the subnet's slow price.
///
/// The slow price itself is the runtime's: `pallet_subtensor` seeds it in its own migration.
pub fn migrate_to_v2<T: Config>() -> Weight {
    let db = T::DbWeight::get();
    if HasMigrationRun::<T>::get(key(V2_KEY)) {
        return db.reads(1);
    }
    let pallet = Pallet::<T>::name().as_bytes();
    let mut removed = 0u64;
    for map in REMOVED_MAPS {
        let cleared = clear_storage_prefix(pallet, map, &[], Some(MAX_KEYS_PER_MAP), None);
        removed = removed.saturating_add(u64::from(cleared.unique));
    }
    let _ = take_storage_value::<u32>(pallet, REMOVED_VALUE, &[]);

    let _ = LendingParamsStore::<T>::translate(|old: Option<LendingParamsV1>| old.map(Into::into));
    let _ = PendingLendingParams::<T>::translate(
        |old: Option<(LendingParamsV1, BlockNumberFor<T>)>| {
            old.map(|(old, apply_at)| (old.into(), apply_at))
        },
    );
    let _ = ShortParamsStore::<T>::translate(|old: Option<ShortParamsV1>| old.map(Into::into));
    let _ = PendingShortParams::<T>::translate(|old: Option<ShortParamsV1>| old.map(Into::into));
    let _ = DeregParamsStore::<T>::translate(|old: Option<DeregParamsV1>| old.map(Into::into));
    let _ = PendingDeregParams::<T>::translate(|old: Option<DeregParamsV1>| old.map(Into::into));

    if let Some(enabled) = take_storage_value::<bool>(pallet, OLD_SWITCH, &[]) {
        IsShortingEnabled::<T>::put(enabled);
    }

    let mut moved = 0u64;
    Positions::<T>::translate(|_, old: PositionV1<BlockNumberFor<T>>| {
        moved = moved.saturating_add(1);
        Some(old.into())
    });
    DissolvingSubnets::<T>::translate(|_, old: DissolvingV1| {
        moved = moved.saturating_add(1);
        Some(Dissolving {
            lending_alpha: old.lending_alpha,
            settled_tao: old.settled_tao,
        })
    });
    DissolutionSettlements::<T>::translate(
        |netuid, old: SettlementV1<T::AccountId, BlockNumberFor<T>>| {
            // The slow price of a dissolving subnet costs one more read.
            moved = moved.saturating_add(2);
            let (stage, price, cursor) = match old.stage {
                SettlementStageV1::Accruing => {
                    (SettlementStage::Settling, T::Pool::slow_price(netuid), None)
                }
                SettlementStageV1::Settling => (SettlementStage::Settling, old.rate, old.cursor),
                SettlementStageV1::Retrying => (SettlementStage::Retrying, old.rate, old.cursor),
                SettlementStageV1::Done => (SettlementStage::Done, old.rate, old.cursor),
            };
            Some(Settlement {
                stage,
                at: old.at,
                price,
                cursor,
            })
        },
    );
    StorageVersion::new(2).put::<Pallet<T>>();
    HasMigrationRun::<T>::insert(key(V2_KEY), true);
    // Each cleared key is read and removed and each moved record read and written; then the
    // guard, the removed value, the six parameter values and the switch are read and written,
    // and the version and guard set.
    let keys = removed.saturating_add(moved);
    db.reads_writes(keys.saturating_add(9), keys.saturating_add(11))
}

/// What [`MigrateToV2::pre_upgrade`] hands to its `post_upgrade`.
#[cfg(feature = "try-runtime")]
#[derive(Encode, Decode)]
struct PreV2 {
    /// Whether this run is the one that migrates.
    migrating: bool,
    /// `Enabled` before the run.
    enabled: bool,
    /// Open positions before the run.
    positions: u32,
}

/// Whether any key is left under a storage this migration deletes or moves.
#[cfg(feature = "try-runtime")]
fn old_storage_left<T: Config>() -> bool {
    use frame_support::storage::{storage_prefix, unhashed};

    let pallet = Pallet::<T>::name().as_bytes();
    REMOVED_MAPS
        .iter()
        .chain([&REMOVED_VALUE, &OLD_SWITCH])
        .any(|item| {
            let prefix = storage_prefix(pallet, item);
            unhashed::exists(&prefix) || unhashed::contains_prefixed_key(&prefix)
        })
}

/// [`migrate_to_v1`] as a runtime migration: the runtime lists it in its `Migrations` tuple.
/// Guarded by its `HasMigrationRun` entry, so a second run reads one value and writes nothing.
pub struct MigrateToV1<T>(PhantomData<T>);

impl<T: Config> OnRuntimeUpgrade for MigrateToV1<T> {
    fn on_runtime_upgrade() -> Weight {
        migrate_to_v1::<T>()
    }

    /// Records whether this run is the one that initialises the pallet.
    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<alloc::vec::Vec<u8>, sp_runtime::TryRuntimeError> {
        Ok((!has_run::<T>()).encode())
    }

    /// After any run: the pallet is marked as initialised and its hotkey is registered. After
    /// the initialising run also: the storage is the current layout, the four parameter groups
    /// are the launch defaults, no lending parameter change is pending and both sides are
    /// disabled (SPEC P1, L1). Root may have changed either since, so a later run does not
    /// check them.
    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: alloc::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        use frame_support::{ensure, traits::GetStorageVersion};

        let initialising = bool::decode(&mut state.as_slice())
            .map_err(|_| "lending v1: pre_upgrade state does not decode")?;
        ensure!(
            has_run::<T>(),
            "lending v1: the migration is not marked as run"
        );
        ensure!(
            Pallet::<T>::initialize_custody().is_ok(),
            "lending v1: the pallet hotkey is owned by another account"
        );
        if initialising {
            ensure!(
                Pallet::<T>::on_chain_storage_version() == 2,
                "lending v1: storage version is not 2"
            );
            ensure!(
                HasMigrationRun::<T>::get(key(V2_KEY)),
                "lending v1: the v2 layout is not marked"
            );
            ensure!(
                LendingParamsStore::<T>::get() == LendingParams::default()
                    && ShortParamsStore::<T>::get() == ShortParams::default()
                    && LongParamsStore::<T>::get() == LongParams::default()
                    && DeregParamsStore::<T>::get() == DeregParams::default(),
                "lending v1: parameters are not the launch defaults"
            );
            ensure!(
                PendingLendingParams::<T>::get().is_none(),
                "lending v1: a lending parameter change is pending after the upgrade"
            );
            ensure!(
                !IsShortingEnabled::<T>::get(),
                "lending v1: shorting is enabled after the upgrade"
            );
            ensure!(
                !crate::LongsEnabled::<T>::get(),
                "lending v1: longs are enabled after the upgrade"
            );
            Pallet::<T>::do_try_state()?;
        }
        Ok(())
    }
}

/// [`migrate_to_v2`] as a runtime migration, listed after [`MigrateToV1`].
pub struct MigrateToV2<T>(PhantomData<T>);

impl<T: Config> OnRuntimeUpgrade for MigrateToV2<T> {
    fn on_runtime_upgrade() -> Weight {
        migrate_to_v2::<T>()
    }

    /// Records whether this run migrates, and the switch it must carry over.
    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<alloc::vec::Vec<u8>, sp_runtime::TryRuntimeError> {
        use frame_support::migration::get_storage_value;

        let pallet = Pallet::<T>::name().as_bytes();
        Ok(PreV2 {
            migrating: has_run::<T>() && !HasMigrationRun::<T>::get(key(V2_KEY)),
            enabled: get_storage_value::<bool>(pallet, OLD_SWITCH, &[]).unwrap_or(false),
            positions: Positions::<T>::iter_keys().count() as u32,
        }
        .encode())
    }

    /// After any run: the storage version is 2, no deleted storage holds a key, every
    /// parameter group decodes within its bounds and every invariant of `do_try_state` holds
    /// (it decodes every position and dissolution record). After the migrating run also:
    /// `IsShortingEnabled` is what `Enabled` was, as many positions are open as before and no
    /// short has a floor.
    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: alloc::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        use frame_support::{ensure, traits::GetStorageVersion};

        let pre = PreV2::decode(&mut state.as_slice())
            .map_err(|_| "lending v2: pre_upgrade state does not decode")?;
        ensure!(
            Pallet::<T>::on_chain_storage_version() == 2,
            "lending v2: storage version is not 2"
        );
        ensure!(
            HasMigrationRun::<T>::get(key(V2_KEY)),
            "lending v2: the migration is not marked as run"
        );
        ensure!(
            !old_storage_left::<T>(),
            "lending v2: a deleted storage still holds a key"
        );
        if pre.migrating {
            ensure!(
                IsShortingEnabled::<T>::get() == pre.enabled,
                "lending v2: the shorting switch did not carry over"
            );
            ensure!(
                Positions::<T>::iter_values().count() as u32 == pre.positions,
                "lending v2: a position did not carry over"
            );
            ensure!(
                Positions::<T>::iter_values().all(|pos| !matches!(
                    pos.leg,
                    Leg::Short { floor, .. } if floor != Price::from_bits(0)
                )),
                "lending v2: a short has a floor after the upgrade"
            );
        }
        Pallet::<T>::do_try_state()
    }
}

/// The initialisation of a chain that starts with this pallet: a genesis build sets the
/// storage version itself, so [`migrate_to_v1`] never runs there. Registers the pallet hotkey;
/// the parameters read as their defaults and both sides stay disabled.
pub fn initialize_at_genesis<T: Config>() {
    let _ = Pallet::<T>::initialize_custody();
    mark_current::<T>();
}
