//! Parameter-group initialization and the lift-funded-short migration.
//!
//! The live parameter groups are stored values, not in-code defaults. Missing groups are
//! initialized at genesis and at runtime upgrades; a missing `LongParams` gets the long
//! defaults, an 18% APR and a 200% rate cap. A stored value is left alone. There is no
//! migration of the long rates: the copy of the old shared APR and cap into `LongParams`
//! was cut, because no chain was released with the old layout (`SPEC-v2.3.md`, update 40).
//!
//! Version 3 adds lift-funded shorts. Every short stored before it was minted: it gains
//! the kind `Mint` and a lifted TAO of zero, and nothing else of it changes. The funding
//! switch `ShortFunding` is stored as `Lift` if it is missing. A stored position is
//! recognized as the old layout by its raw length, so an already-migrated position is
//! never decoded as an old one.
//!
//! Version 4 fills [`ShortLiftTotal`] from open shorts. The L+P open-interest book was
//! added after lift-funded shorts already existed on some chains; without a backfill the
//! book starts at zero and the try-state check `2b` fails
//! (`SPEC-v2.3.md`, update 46).
//!
//! Version 5 rekeys [`LongInterestAlphaSold`] from `(netuid, who)` to
//! `(netuid, side, who)` so a regular long and a buying long on the same subnet keep
//! independent interest books (Jacob review #1 on PR #3444). Existing entries move to
//! the side that still holds a position; when both exist the book goes to the regular
//! long (the shared counter was already ambiguous).
//!
//! Version 6 backfills [`ScheduleTicket`] from every [`Schedule`] entry so unschedule and
//! "is scheduled" stay O(1) after the ticket-lookup map was added. Without this, open
//! positions scheduled before the upgrade would keep a `Schedule` row the new code cannot
//! find by key.

use alloc::collections::BTreeMap;
use codec::{Decode, Encode, MaxEncodedLen};
#[cfg(feature = "try-runtime")]
use frame_support::ensure;
use frame_support::{
    Identity,
    Twox64Concat,
    pallet_prelude::ValueQuery,
    storage::{storage_prefix, unhashed},
    storage_alias,
    traits::{Get, PalletInfoAccess, StorageVersion},
    weights::Weight,
};
use subtensor_runtime_common::NetUid;

use frame_system::pallet_prelude::BlockNumberFor;

use crate::{
    BuyLongPositions, Config, IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled,
    LendingParamsStore, LongInterestAlphaSold, LongParamsStore, LongPositions,
    LongYieldPerRootProportion, Pallet, Positions, Schedule, ScheduleTicket, ShortFunding,
    ShortLiftTotal, ShortParamsStore, ShortYieldPerRootProportion,
    params::{DEFAULT_YIELD_PER_ROOT_PROPORTION, LendingParams, LongParams, ShortParams},
    types::{Accrual, Position, ShortKind, Side},
};

/// The storage version this migration stores.
const VERSION: u16 = 6;

/// Pre-v5 layout: one interest-sold book per `(netuid, who)`, shared by both long kinds.
#[storage_alias]
type LongInterestAlphaSoldV4<T: Config> = StorageDoubleMap<
    Pallet<T>,
    Identity,
    NetUid,
    Twox64Concat,
    <T as frame_system::Config>::AccountId,
    u64,
    ValueQuery,
>;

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

/// Rebuilds [`ShortLiftTotal`] as the sum of each open short's stored `lifted_tao`.
/// Idempotent: a second run writes the same book. Returns positions read and book writes
/// (removes of stale keys plus inserts of positive totals).
fn migrate_short_lift_total<T: Config>() -> (u64, u64) {
    let mut sums = BTreeMap::<NetUid, u64>::new();
    let mut read: u64 = 0;
    for (netuid, _, pos) in Positions::<T>::iter() {
        read = read.saturating_add(1);
        if pos.lifted_tao == 0 {
            continue;
        }
        let total = sums.entry(netuid).or_default();
        *total = total.saturating_add(pos.lifted_tao);
    }
    let mut written: u64 = 0;
    for netuid in ShortLiftTotal::<T>::iter_keys().collect::<alloc::vec::Vec<_>>() {
        read = read.saturating_add(1);
        if !sums.contains_key(&netuid) {
            ShortLiftTotal::<T>::remove(netuid);
            written = written.saturating_add(1);
        }
    }
    for (netuid, total) in sums {
        ShortLiftTotal::<T>::insert(netuid, total);
        written = written.saturating_add(1);
    }
    (read, written)
}

/// Moves each pre-v5 [`LongInterestAlphaSold`] entry onto the side that still holds a
/// position. Returns entries read and entries rewritten under the new key.
/// Fills [`ScheduleTicket`] from every existing [`Schedule`] key: `(window, ticket)` for
/// each `(lane, side, netuid, who)`.
fn migrate_schedule_tickets<T: Config>() -> (u64, u64) {
    let mut reads = 0u64;
    let mut writes = 0u64;
    for (lane, window, place, (side, netuid, who)) in Schedule::<T>::iter_keys() {
        reads = reads.saturating_add(1);
        ScheduleTicket::<T>::insert((lane, side, netuid, who), (window, place));
        writes = writes.saturating_add(1);
    }
    (reads, writes)
}

fn migrate_long_interest_alpha_sold_by_side<T: Config>() -> (u64, u64) {
    let mut read: u64 = 0;
    let mut written: u64 = 0;
    let entries: alloc::vec::Vec<_> = LongInterestAlphaSoldV4::<T>::drain().collect();
    for (netuid, who, sold) in entries {
        read = read.saturating_add(1);
        if sold == 0 {
            continue;
        }
        let has_long = LongPositions::<T>::contains_key(netuid, &who);
        let has_buy = BuyLongPositions::<T>::contains_key(netuid, &who);
        let side = match (has_long, has_buy) {
            (true, false) => Side::Long,
            (false, true) => Side::BuyLong,
            // Shared book was already ambiguous; keep it on the regular long.
            (true, true) => Side::Long,
            (false, false) => continue,
        };
        LongInterestAlphaSold::<T>::insert((netuid, side, who), sold);
        written = written.saturating_add(1);
    }
    (read, written)
}

/// The parameter groups and switches before the upgrade, for its post-checks.
#[cfg(feature = "try-runtime")]
#[derive(Decode, Encode)]
pub struct Before {
    switches: (Option<bool>, Option<bool>, Option<bool>),
    lending: Option<LendingParams>,
    long: Option<LongParams>,
    funding: Option<ShortKind>,
    short_yield: Option<u32>,
    long_yield: Option<u32>,
    /// Every stored short as it must read after the upgrade, in the order of its raw key.
    positions: alloc::vec::Vec<(alloc::vec::Vec<u8>, alloc::vec::Vec<u8>)>,
}

/// The storage item of the per-block work budgets, removed with the budgets.
const REMOVED_WORK_BUDGETS: &[u8] = b"WorkBudgetsStore";

/// Initializes missing groups, marks every short of the old layout minted, and fills
/// [`ShortLiftTotal`] from open shorts. Existing parameter values stay unchanged.
/// Repeated upgrades change nothing once the books already match the positions.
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
    if !ShortYieldPerRootProportion::<T>::exists() {
        ShortYieldPerRootProportion::<T>::put(DEFAULT_YIELD_PER_ROOT_PROPORTION);
        writes = writes.saturating_add(1);
    }
    if !LongYieldPerRootProportion::<T>::exists() {
        LongYieldPerRootProportion::<T>::put(DEFAULT_YIELD_PER_ROOT_PROPORTION);
        writes = writes.saturating_add(1);
    }
    let (positions_read, positions_written) = migrate_positions::<T>();
    // Each position is read twice: its key with the iteration, its raw value after.
    reads = reads.saturating_add(positions_read.saturating_mul(2));
    writes = writes.saturating_add(positions_written);
    let (lift_read, lift_written) = migrate_short_lift_total::<T>();
    reads = reads.saturating_add(lift_read);
    writes = writes.saturating_add(lift_written);
    // Only rewrite the interest-sold book while the on-chain layout is still v4. A
    // second run must not drain the new NMap keys through the old DoubleMap decoder.
    if StorageVersion::get::<Pallet<T>>() < StorageVersion::new(5) {
        let (sold_read, sold_written) = migrate_long_interest_alpha_sold_by_side::<T>();
        reads = reads.saturating_add(sold_read);
        writes = writes.saturating_add(sold_written);
    }
    // Backfill ticket lookups while the on-chain layout is still below v6.
    if StorageVersion::get::<Pallet<T>>() < StorageVersion::new(6) {
        let (ticket_read, ticket_written) = migrate_schedule_tickets::<T>();
        reads = reads.saturating_add(ticket_read);
        writes = writes.saturating_add(ticket_written);
    }
    unhashed::kill(&storage_prefix(
        Pallet::<T>::name().as_bytes(),
        REMOVED_WORK_BUDGETS,
    ));
    StorageVersion::new(VERSION).put::<Pallet<T>>();
    // Nine existence checks, the old-budget removal and the version write.
    T::DbWeight::get().reads_writes(reads.saturating_add(9), writes.saturating_add(2))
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
        long: LongParamsStore::<T>::exists().then(LongParamsStore::<T>::get),
        funding: ShortFunding::<T>::exists().then(ShortFunding::<T>::get),
        short_yield: ShortYieldPerRootProportion::<T>::exists()
            .then(ShortYieldPerRootProportion::<T>::get),
        long_yield: LongYieldPerRootProportion::<T>::exists()
            .then(LongYieldPerRootProportion::<T>::get),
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
        long == before.long.unwrap_or_default(),
        "lending: the upgrade moved the long parameters, or did not store their defaults"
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
        ShortYieldPerRootProportion::<T>::exists()
            && ShortYieldPerRootProportion::<T>::get()
                == before
                    .short_yield
                    .unwrap_or(DEFAULT_YIELD_PER_ROOT_PROPORTION),
        "lending: the upgrade left the short yield multiplier unstored, or moved it"
    );
    ensure!(
        LongYieldPerRootProportion::<T>::exists()
            && LongYieldPerRootProportion::<T>::get()
                == before
                    .long_yield
                    .unwrap_or(DEFAULT_YIELD_PER_ROOT_PROPORTION),
        "lending: the upgrade left the long yield multiplier unstored, or moved it"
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
    let mut short_lifted = BTreeMap::<NetUid, u128>::new();
    for (netuid, _, pos) in Positions::<T>::iter() {
        let total = short_lifted.entry(netuid).or_default();
        *total = total.saturating_add(u128::from(pos.lifted_tao));
    }
    let stored_short_lifted: BTreeMap<NetUid, u128> = ShortLiftTotal::<T>::iter()
        .map(|(netuid, total)| (netuid, u128::from(total)))
        .collect();
    for netuid in short_lifted.keys().chain(stored_short_lifted.keys()) {
        ensure!(
            short_lifted.get(netuid).copied().unwrap_or(0)
                == stored_short_lifted.get(netuid).copied().unwrap_or(0),
            "lending: ShortLiftTotal is not the sum of the shorts' lifted TAO after the upgrade"
        );
    }
    ensure!(
        StorageVersion::get::<Pallet<T>>() == StorageVersion::new(VERSION),
        "lending: the migration did not store version 6"
    );
    for (lane, window, place, (side, netuid, who)) in Schedule::<T>::iter_keys() {
        ensure!(
            ScheduleTicket::<T>::get((lane, side, netuid, &who)) == Some((window, place)),
            "lending: ScheduleTicket was not backfilled from Schedule"
        );
    }
    Ok(())
}
