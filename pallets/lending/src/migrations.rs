//! Parameter-group initialization and the independent-long-rate migration.
//!
//! The live parameter groups are stored values, not in-code defaults. Missing groups are
//! initialized at genesis and at runtime upgrades; a missing `LongParams` gets the long
//! defaults, an 18% APR and a 200% rate cap (the short cap's default). An existing
//! three-field `LongParams` value gains the stored shared APR and rate cap, preserving long
//! interest exactly, or the long defaults when no shared parameters are stored.
//! Already-migrated five-field values and all other settings are left alone.
//!
//! Version 3 adds lift-funded shorts. Every short stored before it was minted: it gains
//! the kind `Mint` and a lifted TAO of zero, and nothing else of it changes. The funding
//! switch `ShortFunding` is stored as `Lift` if it is missing. A stored position is
//! recognized as the old layout by its raw length, so an already-migrated position is
//! never decoded as an old one.

use codec::{Decode, Encode, MaxEncodedLen};
#[cfg(feature = "try-runtime")]
use frame_support::ensure;
use frame_support::{
    storage::{storage_prefix, unhashed},
    traits::{Get, PalletInfoAccess, StorageVersion},
    weights::Weight,
};

use frame_system::pallet_prelude::BlockNumberFor;

use crate::{
    Config, IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, LendingParamsStore,
    LongParamsStore, Pallet, Positions, ShortFunding, ShortParamsStore,
    params::{LendingParams, LongParams, ShortParams},
    types::{Accrual, Position, ShortKind},
};

/// The storage version this migration stores.
const VERSION: u16 = 3;

/// A short as stored before lift-funded shorts: every one was minted. Kept for decoding
/// stored bytes. Every field is fixed-width, so its encoded length is its maximum.
#[derive(Decode, Encode, MaxEncodedLen)]
struct LegacyPosition<BlockNumber> {
    q: u64,
    proceeds: u64,
    collateral: u64,
    opened_at: BlockNumber,
    accrual: Accrual,
    charge_by: BlockNumber,
    overdue: bool,
}

impl<BlockNumber> LegacyPosition<BlockNumber> {
    fn minted(self) -> Position<BlockNumber> {
        Position {
            q: self.q,
            proceeds: self.proceeds,
            collateral: self.collateral,
            opened_at: self.opened_at,
            accrual: self.accrual,
            charge_by: self.charge_by,
            overdue: self.overdue,
            kind: ShortKind::Mint,
            lifted_tao: 0,
        }
    }
}

/// Migrates every short stored in the old layout to a minted short with no lifted TAO.
/// Returns the positions read and the positions rewritten.
fn migrate_positions<T: Config>() -> (u64, u64) {
    let legacy_len = LegacyPosition::<BlockNumberFor<T>>::max_encoded_len();
    let mut read: u64 = 0;
    let mut written: u64 = 0;
    for (netuid, who) in Positions::<T>::iter_keys() {
        read = read.saturating_add(1);
        let key = Positions::<T>::hashed_key_for(netuid, &who);
        let Some(encoded) = unhashed::get_raw(&key) else {
            continue;
        };
        if encoded.len() != legacy_len {
            continue;
        }
        if let Ok(old) = LegacyPosition::<BlockNumberFor<T>>::decode(&mut encoded.as_slice()) {
            Positions::<T>::insert(netuid, &who, old.minted());
            written = written.saturating_add(1);
        }
    }
    (read, written)
}

/// The long parameters before independent long rates. Kept for decoding stored bytes.
#[derive(Decode, Encode)]
#[cfg_attr(feature = "try-runtime", derive(Clone, PartialEq, Eq, Debug))]
struct LegacyLongParams {
    dump_cover_bps: u32,
    max_long_share_bps: u32,
    max_long_duration_blocks: u32,
}

impl LegacyLongParams {
    /// The long parameters with the APR and cap of the stored shared parameters, or the
    /// long defaults (18% APR, 200% cap) when none are stored.
    fn with_rates(self, lending: Option<&LendingParams>) -> LongParams {
        let defaults = LongParams::default();
        LongParams {
            dump_cover_bps: self.dump_cover_bps,
            max_long_share_bps: self.max_long_share_bps,
            max_long_duration_blocks: self.max_long_duration_blocks,
            apr_bps: lending.map_or(defaults.apr_bps, |lending| lending.apr_bps),
            rate_cap_bps: lending.map_or(defaults.rate_cap_bps, |lending| lending.rate_cap_bps),
        }
    }
}

/// The parameter groups and switches before the upgrade, for its post-checks.
#[cfg(feature = "try-runtime")]
#[derive(Decode, Encode)]
pub struct Before {
    switches: (Option<bool>, Option<bool>, Option<bool>),
    lending: Option<LendingParams>,
    long: LongParams,
    funding: Option<ShortKind>,
    /// Every stored short as it must read after the upgrade, in the order of its raw key.
    positions: alloc::vec::Vec<(alloc::vec::Vec<u8>, alloc::vec::Vec<u8>)>,
}

/// The storage item of the per-block work budgets, removed with the budgets.
const REMOVED_WORK_BUDGETS: &[u8] = b"WorkBudgetsStore";

fn legacy_long<T: Config>() -> Option<LegacyLongParams> {
    let encoded = unhashed::get_raw(&LongParamsStore::<T>::hashed_key())?;
    // SCALE's three and five consecutive u32 fields are 12 and 20 bytes. Check the old
    // length before decoding: an already-migrated value must not decode as a legacy prefix.
    if encoded.len() == 12 {
        LegacyLongParams::decode(&mut encoded.as_slice()).ok()
    } else {
        None
    }
}

/// Initializes missing groups, migrates the legacy long layout once and marks every short
/// of the old layout minted. Existing values and every book stay unchanged. Repeated
/// upgrades change nothing.
pub fn initialize<T: Config>() -> Weight {
    let mut writes: u64 = 0;
    let mut reads: u64 = 0;
    if !ShortParamsStore::<T>::exists() {
        ShortParamsStore::<T>::put(ShortParams::default());
        writes = writes.saturating_add(1);
    }
    if !LongParamsStore::<T>::exists() {
        LongParamsStore::<T>::put(LongParams::default());
        writes = writes.saturating_add(1);
    } else if let Some(old) = legacy_long::<T>() {
        reads = reads.saturating_add(1);
        let lending = LendingParamsStore::<T>::try_get().ok();
        LongParamsStore::<T>::put(old.with_rates(lending.as_ref()));
        writes = writes.saturating_add(2);
    } else {
        reads = reads.saturating_add(1);
    }
    if !LendingParamsStore::<T>::exists() {
        LendingParamsStore::<T>::put(LendingParams::default());
        writes = writes.saturating_add(1);
    }
    if !IsShortingEnabled::<T>::exists() {
        IsShortingEnabled::<T>::put(false);
        writes = writes.saturating_add(1);
    }
    if !IsLongingEnabled::<T>::exists() {
        IsLongingEnabled::<T>::put(false);
        writes = writes.saturating_add(1);
    }
    if !IsBuyLongingEnabled::<T>::exists() {
        IsBuyLongingEnabled::<T>::put(false);
        writes = writes.saturating_add(1);
    }
    if !ShortFunding::<T>::exists() {
        ShortFunding::<T>::put(ShortKind::Lift);
        writes = writes.saturating_add(1);
    }
    let (positions_read, positions_written) = migrate_positions::<T>();
    // Each position is read twice: its key with the iteration, its raw value after.
    reads = reads.saturating_add(positions_read.saturating_mul(2));
    writes = writes.saturating_add(positions_written);
    unhashed::kill(&storage_prefix(
        Pallet::<T>::name().as_bytes(),
        REMOVED_WORK_BUDGETS,
    ));
    StorageVersion::new(VERSION).put::<Pallet<T>>();
    // Seven existence checks, the long raw read, an optional shared-parameters read,
    // the old-budget removal and the version write.
    T::DbWeight::get().reads_writes(reads.saturating_add(8), writes.saturating_add(2))
}

/// The pre-upgrade state checked after the migration.
#[cfg(feature = "try-runtime")]
#[must_use]
pub fn before<T: Config>() -> Before {
    Before {
        switches: (
            IsShortingEnabled::<T>::exists().then(IsShortingEnabled::<T>::get),
            IsLongingEnabled::<T>::exists().then(IsLongingEnabled::<T>::get),
            IsBuyLongingEnabled::<T>::exists().then(IsBuyLongingEnabled::<T>::get),
        ),
        lending: LendingParamsStore::<T>::exists().then(LendingParamsStore::<T>::get),
        long: legacy_long::<T>().map_or_else(LongParamsStore::<T>::get, |old| {
            old.with_rates(LendingParamsStore::<T>::try_get().ok().as_ref())
        }),
        funding: ShortFunding::<T>::exists().then(ShortFunding::<T>::get),
        positions: expected_positions::<T>(),
    }
}

/// Every stored short, keyed by its raw storage key, with the encoding it must have after
/// the upgrade: an old-layout short as a minted one, anything else unchanged.
#[cfg(feature = "try-runtime")]
fn expected_positions<T: Config>() -> alloc::vec::Vec<(alloc::vec::Vec<u8>, alloc::vec::Vec<u8>)> {
    let legacy_len = LegacyPosition::<BlockNumberFor<T>>::max_encoded_len();
    let mut out = alloc::vec::Vec::new();
    for (netuid, who) in Positions::<T>::iter_keys() {
        let key = Positions::<T>::hashed_key_for(netuid, &who);
        let Some(encoded) = unhashed::get_raw(&key) else {
            continue;
        };
        let expected = if encoded.len() == legacy_len {
            LegacyPosition::<BlockNumberFor<T>>::decode(&mut encoded.as_slice())
                .map(|old| old.minted().encode())
                .unwrap_or(encoded)
        } else {
            encoded
        };
        out.push((key, expected));
    }
    out.sort();
    out
}

/// Checks the migration against the actual pre-upgrade stored values.
#[cfg(feature = "try-runtime")]
pub fn ensure_initialized<T: Config>(before: Before) -> Result<(), sp_runtime::TryRuntimeError> {
    let lending = LendingParamsStore::<T>::get();
    let long = LongParamsStore::<T>::get();
    let expected_lending = before.lending.unwrap_or_default();
    ensure!(
        lending == expected_lending,
        "lending: the upgrade moved the shared parameters"
    );
    ensure!(
        long == before.long,
        "lending: the long-rate migration did not preserve the old parameters and shared rates"
    );
    ensure!(
        ShortParamsStore::<T>::exists() && ShortParamsStore::<T>::get().validate().is_ok(),
        "lending: ShortParams missing or out of bounds after the upgrade"
    );
    ensure!(long.validate().is_ok(), "lending: LongParams out of bounds");
    ensure!(
        lending.validate().is_ok(),
        "lending: LendingParams out of bounds"
    );
    ensure!(
        !unhashed::exists(&storage_prefix(
            Pallet::<T>::name().as_bytes(),
            REMOVED_WORK_BUDGETS,
        )),
        "lending: the removed work budgets are still stored after the upgrade"
    );
    let (shorting, longing, buying) = before.switches;
    ensure!(
        IsShortingEnabled::<T>::get() == shorting.unwrap_or(false),
        "lending: the upgrade left the shorting switch unstored, or moved it"
    );
    ensure!(
        IsLongingEnabled::<T>::get() == longing.unwrap_or(false),
        "lending: the upgrade left the longing switch unstored, or moved it"
    );
    ensure!(
        IsBuyLongingEnabled::<T>::get() == buying.unwrap_or(false),
        "lending: the upgrade left the buying-long switch unstored, or moved it"
    );
    ensure!(
        ShortFunding::<T>::exists()
            && ShortFunding::<T>::get() == before.funding.unwrap_or(ShortKind::Lift),
        "lending: the upgrade left the short funding switch unstored, or moved it"
    );
    ensure!(
        expected_positions::<T>() == before.positions,
        "lending: the position migration did not turn every old short into a minted one"
    );
    for (_, _, pos) in Positions::<T>::iter() {
        ensure!(
            pos.kind == ShortKind::Lift || pos.lifted_tao == 0,
            "lending: a minted short has lifted TAO after the upgrade"
        );
    }
    ensure!(
        StorageVersion::get::<Pallet<T>>() == StorageVersion::new(VERSION),
        "lending: the migration did not store version 3"
    );
    Ok(())
}
