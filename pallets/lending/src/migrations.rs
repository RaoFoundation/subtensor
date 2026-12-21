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
//! Version 5 backfills [`ScheduleTicket`] from every [`Schedule`] entry so unschedule and
//! "is scheduled" stay O(1) after the ticket-lookup map was added. Without this, open
//! positions scheduled before the upgrade would keep a `Schedule` row the new code cannot
//! find by key. Contiguous after Karl's excess-burn v5 was reverted from release-505.
//! The ticket backfill always runs (idempotent) so Karl-era intermediate testnets that
//! already stamped v5 without tickets still recover on the next upgrade.
//!
//! Version 6 adds the frozen interest base of a short (`Position::interest_base`,
//! Jacob, 2026-12-14). A short stored before it (the v3-v5 layout, recognized by its raw
//! length) is rewritten with `interest_base: None` and nothing else of it changes: it keeps
//! its old base, the stored proceeds, so its interest is the same as before. The
//! open-interest principal [`ShortCapPrincipalTotal`] is rebuilt from the open shorts' bases
//! (idempotent), which for those shorts is their proceeds: the cap counts them as before.
//!
//! Version 7 seeds [`crate::ShortSettlePrice`] / [`crate::ShortSettleAlpha`] for every
//! trading-active subnet (start_call done and subtoken enabled), preserving any existing
//! valid snapshot. Mainnet only: no handling for intermediate/staged testnet states.
//! The seed is idempotent and order-independent with v6: it only touches settle maps,
//! never interest-base / DebtSums / cap books.
//!
//! Version 8 removes the overdue short state (Jacob, 2026-12-15). A short the chain cannot
//! close in full at its end is force-settled in that block as a default; there is no
//! overdue flag, rate-cap accrual, or retry-at-charge. Every short stored with the overdue
//! field (layouts through v7) is rewritten without it. An overdue short left open at
//! upgrade keeps its charge schedule: the next charge runs the same end-window rule as
//! [`Pallet::expire_short`] — try a normal full close first, then force-settle only if
//! that fails (see [`Pallet::charge_due`]; Jacob 2026-12-16). Settling every overdue short
//! in the upgrade itself would be unbounded AMM work with only DB-weight accounting.
//!
//! Version 9 backfills the O(1) hotkey-use and root-stake-lock indexes
//! ([`RootStakeLockedTotal`], [`ColdkeyRootStakeLockedTotal`], and
//! [`HolderHotkeyUseCount`]) from live [`ShortRootCollateral`], [`LongPositions`], and
//! [`BuyLongPositions`]. The backfill is gated on
//! `StorageVersion::get::<Pallet<T>>() < StorageVersion::new(VERSION)` so it runs once on
//! the v8 -> v9 upgrade (and fresh genesis) without touching `Positions` (whose layout was
//! finalized at version 8), and is skipped on every subsequent upgrade once at version 9.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use codec::{Decode, Encode, MaxEncodedLen};
#[cfg(feature = "try-runtime")]
use frame_support::ensure;
use frame_support::{
    storage::{storage_prefix, unhashed},
    traits::{Get, PalletInfoAccess, StorageVersion},
    weights::Weight,
};
use subtensor_runtime_common::NetUid;

use frame_system::pallet_prelude::BlockNumberFor;

use crate::{
    BuyLongPositions, ColdkeyRootStakeLockedTotal, Config, HolderHotkeyUseCount,
    IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, LendingParamsStore, LongParamsStore,
    LongPositions, LongYieldPerRootProportion, Pallet, Positions, RootStakeLockedTotal, Schedule,
    ScheduleTicket, ShortCapPrincipalTotal, ShortFunding, ShortLiftTotal, ShortParamsStore,
    ShortRootCollateral, ShortSettleAlpha, ShortSettlePrice, ShortYieldPerRootProportion,
    params::{DEFAULT_YIELD_PER_ROOT_PROPORTION, LendingParams, LongParams, ShortParams},
    types::{Accrual, Position, ShortKind},
};

/// The storage version at which [`Position`] reached its current layout (no `overdue`
/// field). Any chain at or above this version already stores current-layout shorts; a
/// current short with `interest_base: None` shares its encoded byte length with
/// [`PositionV5`], so [`migrate_positions`] and `expected_positions` must never re-decode
/// bytes once storage is at or above this version.
const CURRENT_POSITION_LAYOUT_VERSION: u16 = 8;

/// The storage version this migration stores.
pub const VERSION: u16 = 9;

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
    fn into_current(self) -> (Position<BlockNumber>, bool) {
        (
            Position {
                q: self.q,
                proceeds: self.proceeds,
                collateral: self.collateral,
                opened_at: self.opened_at,
                accrual: self.accrual,
                charge_by: self.charge_by,
                kind: ShortKind::Mint,
                lifted_tao: 0,
                interest_base: None,
            },
            self.overdue,
        )
    }
}

/// A short as stored from lift-funded shorts (version 3) to before the frozen interest
/// base (version 6). Kept for decoding stored bytes. Every field is fixed-width, so its
/// encoded length is its maximum, and differs from both the older and the newer layout.
#[derive(Decode, Encode, MaxEncodedLen)]
struct PositionV5<BlockNumber> {
    q: u64,
    proceeds: u64,
    collateral: u64,
    opened_at: BlockNumber,
    accrual: Accrual,
    charge_by: BlockNumber,
    overdue: bool,
    kind: ShortKind,
    lifted_tao: u64,
}

impl<BlockNumber> PositionV5<BlockNumber> {
    /// The same short with no frozen base: it keeps accruing on its stored proceeds.
    fn into_current(self) -> (Position<BlockNumber>, bool) {
        (
            Position {
                q: self.q,
                proceeds: self.proceeds,
                collateral: self.collateral,
                opened_at: self.opened_at,
                accrual: self.accrual,
                charge_by: self.charge_by,
                kind: self.kind,
                lifted_tao: self.lifted_tao,
                interest_base: None,
            },
            self.overdue,
        )
    }
}

/// A short as stored from the frozen interest base (version 6) through version 7, with the
/// overdue flag. Kept for decoding stored bytes.
#[derive(Decode, Encode, MaxEncodedLen)]
struct PositionV7<BlockNumber> {
    q: u64,
    proceeds: u64,
    collateral: u64,
    opened_at: BlockNumber,
    accrual: Accrual,
    charge_by: BlockNumber,
    overdue: bool,
    kind: ShortKind,
    lifted_tao: u64,
    interest_base: Option<u64>,
}

impl<BlockNumber> PositionV7<BlockNumber> {
    fn into_current(self) -> (Position<BlockNumber>, bool) {
        (
            Position {
                q: self.q,
                proceeds: self.proceeds,
                collateral: self.collateral,
                opened_at: self.opened_at,
                accrual: self.accrual,
                charge_by: self.charge_by,
                kind: self.kind,
                lifted_tao: self.lifted_tao,
                interest_base: self.interest_base,
            },
            self.overdue,
        )
    }
}

/// Encoded length of [`PositionV7`] with `interest_base: None`: one byte for the
/// `Option` tag and no payload. [`PositionV7::max_encoded_len`] assumes `Some`, so it is
/// eight bytes longer. Live testnet positions at storage version 7 use this shorter length.
fn position_v7_none_len<BlockNumber: MaxEncodedLen>() -> usize {
    PositionV7::<BlockNumber>::max_encoded_len().saturating_sub(8)
}

/// Test helper: the encoded length of a v7 short with `interest_base: None`.
#[cfg(test)]
pub fn position_v7_none_encoded_len_for_test<BlockNumber: MaxEncodedLen>() -> usize {
    position_v7_none_len::<BlockNumber>()
}

/// An older-layout short decoded to the current layout, with whether it was overdue, or
/// `None` if the bytes are already the current layout.
///
/// A current short with `interest_base: None` has the same byte length as [`PositionV5`].
/// [`migrate_positions`] therefore runs only when the pallet storage version is below
/// [`VERSION`], so a migrated short is never re-read as v5 on a later upgrade.
///
/// A v7 short with `interest_base: None` is eight bytes shorter than
/// [`PositionV7::max_encoded_len`]; both lengths are accepted so the overdue field is
/// dropped either way.
fn upgraded<BlockNumber: Encode + Decode + MaxEncodedLen>(
    encoded: &[u8],
) -> Option<(Position<BlockNumber>, bool)> {
    let len = encoded.len();
    if len == LegacyPosition::<BlockNumber>::max_encoded_len() {
        LegacyPosition::<BlockNumber>::decode(&mut &encoded[..])
            .ok()
            .map(LegacyPosition::into_current)
    } else if len == PositionV5::<BlockNumber>::max_encoded_len() {
        PositionV5::<BlockNumber>::decode(&mut &encoded[..])
            .ok()
            .map(PositionV5::into_current)
    } else if len == PositionV7::<BlockNumber>::max_encoded_len()
        || len == position_v7_none_len::<BlockNumber>()
    {
        PositionV7::<BlockNumber>::decode(&mut &encoded[..])
            .ok()
            .map(PositionV7::into_current)
    } else {
        None
    }
}

/// Migrates every short of an older layout to the current one (no overdue field). Does
/// not settle: a formerly overdue short is rewritten in place and handled at its next
/// charge under the hook weight budget (normal close first, then force-settle). Returns
/// the positions read and rewritten.
///
/// No-op when the pallet is already at or above [`CURRENT_POSITION_LAYOUT_VERSION`]: a
/// current short with `interest_base: None` shares its byte length with [`PositionV5`], so
/// a second run must not re-decode those bytes as v5.
fn migrate_positions<T: Config>() -> (u64, u64) {
    if StorageVersion::get::<Pallet<T>>() >= StorageVersion::new(CURRENT_POSITION_LAYOUT_VERSION) {
        return (0, 0);
    }
    let mut read: u64 = 0;
    let mut written: u64 = 0;
    for (netuid, who) in Positions::<T>::iter_keys().collect::<Vec<_>>() {
        read = read.saturating_add(1);
        let key = Positions::<T>::hashed_key_for(netuid, &who);
        let Some(encoded) = unhashed::get_raw(&key) else {
            continue;
        };
        let Some((pos, _overdue)) = upgraded::<BlockNumberFor<T>>(&encoded) else {
            continue;
        };
        Positions::<T>::insert(netuid, &who, pos);
        written = written.saturating_add(1);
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

/// Rebuilds [`ShortCapPrincipalTotal`] as the sum of each open short's `opening_tao`.
/// Idempotent. Returns positions read and book writes.
fn migrate_cap_principal_total<T: Config>() -> (u64, u64) {
    let mut sums = BTreeMap::<NetUid, u64>::new();
    let mut read: u64 = 0;
    for (netuid, _, pos) in Positions::<T>::iter() {
        read = read.saturating_add(1);
        let total = sums.entry(netuid).or_default();
        *total = total.saturating_add(pos.opening_tao());
    }
    let mut written: u64 = 0;
    for netuid in ShortCapPrincipalTotal::<T>::iter_keys().collect::<alloc::vec::Vec<_>>() {
        read = read.saturating_add(1);
        if !sums.contains_key(&netuid) {
            ShortCapPrincipalTotal::<T>::remove(netuid);
            written = written.saturating_add(1);
        }
    }
    for (netuid, total) in sums {
        if total == 0 {
            ShortCapPrincipalTotal::<T>::remove(netuid);
        } else {
            ShortCapPrincipalTotal::<T>::insert(netuid, total);
        }
        written = written.saturating_add(1);
    }
    (read, written)
}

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

/// Seeds dissolve-settle averages for every trading-active non-root subnet that lacks a
/// full snapshot. Existing valid history is left alone. Returns (reads, writes).
///
/// Per trading subnet without a full snapshot this is a handful of reads plus up to two
/// writes; a subnet that already has both maps costs two existence reads only. Mainnet
/// scale is ~128 trading subnets.
fn migrate_settle_averages<T: Config>() -> (u64, u64) {
    let mut reads = 0u64;
    let mut writes = 0u64;
    for netuid in pallet_subtensor::Pallet::<T>::get_all_subnet_netuids() {
        // FirstEmission + SubtokenEnabled for the trading gate.
        reads = reads.saturating_add(2);
        if netuid.is_root() || !Pallet::<T>::trading_is_active(netuid) {
            continue;
        }
        reads = reads.saturating_add(2);
        let had_both = ShortSettlePrice::<T>::contains_key(netuid)
            && ShortSettleAlpha::<T>::contains_key(netuid);
        if had_both {
            continue;
        }
        // seed_settle_averages re-checks existence and may read slow/moving/spot + alpha.
        reads = reads.saturating_add(5);
        if Pallet::<T>::seed_settle_averages(netuid) {
            writes = writes.saturating_add(2);
        }
    }
    (reads, writes)
}

/// Rebuilds [`RootStakeLockedTotal`], [`ColdkeyRootStakeLockedTotal`], and
/// [`HolderHotkeyUseCount`] from live [`ShortRootCollateral`], [`LongPositions`], and
/// [`BuyLongPositions`]. Matches the exact counting rules of `try_state` invariants `3r`
/// and `3h`.
///
/// Called from [`initialize`] only when `StorageVersion::get::<Pallet<T>>() < VERSION`
/// (i.e. once on the v8 -> v9 upgrade and on fresh genesis) so subsequent upgrades at v9+
/// do not re-scan position storage.
fn migrate_hotkey_and_root_indexes<T: Config>() -> (u64, u64) {
    let mut locked = BTreeMap::<(T::AccountId, T::AccountId), u64>::new();
    let mut locked_by_coldkey = BTreeMap::<T::AccountId, u64>::new();
    let mut hotkey_uses = BTreeMap::<(T::AccountId, T::AccountId), u32>::new();
    let mut reads: u64 = 0;

    for (_, who, lock) in ShortRootCollateral::<T>::iter() {
        reads = reads.saturating_add(1);
        if lock.locked > 0 {
            let pair_total = locked
                .entry((who.clone(), lock.hotkey.clone()))
                .or_default();
            *pair_total = pair_total.saturating_add(lock.locked);
            let ck_total = locked_by_coldkey.entry(who.clone()).or_default();
            *ck_total = ck_total.saturating_add(lock.locked);
        }
        let uses = hotkey_uses.entry((who, lock.hotkey)).or_default();
        *uses = uses.saturating_add(1);
    }
    for (_, who, pos) in LongPositions::<T>::iter().chain(BuyLongPositions::<T>::iter()) {
        reads = reads.saturating_add(1);
        let uses = hotkey_uses.entry((who, pos.hotkey)).or_default();
        *uses = uses.saturating_add(1);
    }

    let mut writes: u64 = 0;
    for (who, hotkey) in RootStakeLockedTotal::<T>::iter_keys().collect::<Vec<_>>() {
        reads = reads.saturating_add(1);
        if !locked.contains_key(&(who.clone(), hotkey.clone())) {
            RootStakeLockedTotal::<T>::remove(&who, &hotkey);
            writes = writes.saturating_add(1);
        }
    }
    for ((who, hotkey), total) in locked {
        RootStakeLockedTotal::<T>::insert(&who, &hotkey, total);
        writes = writes.saturating_add(1);
    }

    for who in ColdkeyRootStakeLockedTotal::<T>::iter_keys().collect::<Vec<_>>() {
        reads = reads.saturating_add(1);
        if !locked_by_coldkey.contains_key(&who) {
            ColdkeyRootStakeLockedTotal::<T>::remove(&who);
            writes = writes.saturating_add(1);
        }
    }
    for (who, total) in locked_by_coldkey {
        ColdkeyRootStakeLockedTotal::<T>::insert(&who, total);
        writes = writes.saturating_add(1);
    }

    for (who, hotkey) in HolderHotkeyUseCount::<T>::iter_keys().collect::<Vec<_>>() {
        reads = reads.saturating_add(1);
        if !hotkey_uses.contains_key(&(who.clone(), hotkey.clone())) {
            HolderHotkeyUseCount::<T>::remove(&who, &hotkey);
            writes = writes.saturating_add(1);
        }
    }
    for ((who, hotkey), count) in hotkey_uses {
        HolderHotkeyUseCount::<T>::insert(&who, &hotkey, count);
        writes = writes.saturating_add(1);
    }

    (reads, writes)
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
    /// Full settle snapshots present before the upgrade: must be unchanged after.
    settle: alloc::vec::Vec<(NetUid, crate::math::Price, u64)>,
}

/// The storage item of the per-block work budgets, removed with the budgets.
const REMOVED_WORK_BUDGETS: &[u8] = b"WorkBudgetsStore";

/// Initializes missing groups, migrates every short to the current layout (no overdue
/// field), fills [`ShortLiftTotal`] and [`ShortCapPrincipalTotal`] from open shorts,
/// backfills schedule tickets, and seeds settle averages for every trading subnet.
/// Existing parameter values and valid settle snapshots stay unchanged. Repeated upgrades
/// change nothing once storage matches. Formerly overdue shorts stay open until their
/// next charge tries a normal close, then force-settles only if that fails.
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
    let (principal_read, principal_written) = migrate_cap_principal_total::<T>();
    reads = reads.saturating_add(principal_read);
    writes = writes.saturating_add(principal_written);
    // Always backfill ticket lookups. Chains that already reached v5 under
    // Karl's removed excess-burn migration skipped this step; re-running is
    // idempotent (same `(window, place)` for each Schedule key) and is what
    // the clean `main` → 505 path needs when coming from below v5.
    let (ticket_read, ticket_written) = migrate_schedule_tickets::<T>();
    reads = reads.saturating_add(ticket_read);
    writes = writes.saturating_add(ticket_written);
    let (settle_read, settle_written) = migrate_settle_averages::<T>();
    reads = reads.saturating_add(settle_read);
    writes = writes.saturating_add(settle_written);
    reads = reads.saturating_add(1);
    if StorageVersion::get::<Pallet<T>>() < StorageVersion::new(VERSION) {
        let (index_read, index_written) = migrate_hotkey_and_root_indexes::<T>();
        reads = reads.saturating_add(index_read);
        writes = writes.saturating_add(index_written);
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
    let mut settle = alloc::vec::Vec::new();
    for (netuid, price) in ShortSettlePrice::<T>::iter() {
        if let Some(alpha) = ShortSettleAlpha::<T>::get(netuid) {
            settle.push((netuid, price, alpha));
        }
    }
    settle.sort_by_key(|(netuid, _, _)| *netuid);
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
        settle,
    }
}

/// Every stored short that must remain after the upgrade, keyed by its raw storage key,
/// with the encoding it must have: an older layout rewritten without the overdue field, or
/// a current layout unchanged. Formerly overdue shorts remain; the next charge tries a
/// normal close first, then force-settles only if that fails.
#[cfg(feature = "try-runtime")]
fn expected_positions<T: Config>() -> alloc::vec::Vec<(alloc::vec::Vec<u8>, alloc::vec::Vec<u8>)> {
    let mut out = alloc::vec::Vec::new();
    // After the upgrade, storage is already current: do not re-interpret `interest_base:
    // None` bytes as v5 (same length). Before the upgrade, decode older layouts.
    let already_current =
        StorageVersion::get::<Pallet<T>>() >= StorageVersion::new(CURRENT_POSITION_LAYOUT_VERSION);
    for (netuid, who) in Positions::<T>::iter_keys() {
        let key = Positions::<T>::hashed_key_for(netuid, &who);
        let Some(encoded) = unhashed::get_raw(&key) else {
            continue;
        };
        if already_current {
            out.push((key, encoded));
            continue;
        }
        match upgraded::<BlockNumberFor<T>>(&encoded) {
            Some((pos, _)) => out.push((key, pos.encode())),
            None => out.push((key, encoded)),
        }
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
        ShortParamsStore::<T>::try_get()
            .is_ok_and(|p| p.cover_bps >= crate::params::MIN_SHORT_COVER_BPS),
        "lending: ShortParams absent, undecodable, or cover_bps below minimum after the upgrade"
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
        "lending: the position migration did not rewrite every old short as expected"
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
        "lending: the migration did not store its storage version"
    );
    let mut principal = BTreeMap::<NetUid, u128>::new();
    for (netuid, _, pos) in Positions::<T>::iter() {
        let total = principal.entry(netuid).or_default();
        *total = total.saturating_add(u128::from(pos.opening_tao()));
    }
    for (netuid, total) in &principal {
        ensure!(
            u128::from(ShortCapPrincipalTotal::<T>::get(netuid)) == *total,
            "lending: ShortCapPrincipalTotal is not the sum of the shorts' bases after the upgrade"
        );
    }
    for (netuid, total) in ShortCapPrincipalTotal::<T>::iter() {
        ensure!(
            principal.contains_key(&netuid) || total == 0,
            "lending: ShortCapPrincipalTotal is stored for a subnet with no open short"
        );
    }
    for (lane, window, place, (side, netuid, who)) in Schedule::<T>::iter_keys() {
        ensure!(
            ScheduleTicket::<T>::get((lane, side, netuid, &who)) == Some((window, place)),
            "lending: ScheduleTicket was not backfilled from Schedule"
        );
    }
    for (netuid, price, alpha) in before.settle {
        ensure!(
            ShortSettlePrice::<T>::get(netuid) == Some(price)
                && ShortSettleAlpha::<T>::get(netuid) == Some(alpha),
            "lending: the upgrade rewrote an existing settle snapshot"
        );
    }
    for netuid in pallet_subtensor::Pallet::<T>::get_all_subnet_netuids() {
        if netuid.is_root() || !Pallet::<T>::trading_is_active(netuid) {
            continue;
        }
        ensure!(
            ShortSettlePrice::<T>::contains_key(netuid)
                && ShortSettleAlpha::<T>::contains_key(netuid),
            "lending: trading subnet missing settle averages after the upgrade"
        );
    }
    let mut locked = BTreeMap::<(T::AccountId, T::AccountId), u128>::new();
    let mut locked_by_coldkey = BTreeMap::<T::AccountId, u128>::new();
    let mut hotkey_uses = BTreeMap::<(T::AccountId, T::AccountId), u32>::new();
    for (_, who, lock) in ShortRootCollateral::<T>::iter() {
        if lock.locked > 0 {
            let total = locked
                .entry((who.clone(), lock.hotkey.clone()))
                .or_default();
            *total = total.saturating_add(u128::from(lock.locked));
            let ck_total = locked_by_coldkey.entry(who.clone()).or_default();
            *ck_total = ck_total.saturating_add(u128::from(lock.locked));
        }
        let uses = hotkey_uses.entry((who, lock.hotkey)).or_default();
        *uses = uses.saturating_add(1);
    }
    for (_, who, pos) in LongPositions::<T>::iter().chain(BuyLongPositions::<T>::iter()) {
        let uses = hotkey_uses.entry((who, pos.hotkey)).or_default();
        *uses = uses.saturating_add(1);
    }
    for (who, hotkey, total) in RootStakeLockedTotal::<T>::iter() {
        ensure!(
            locked.remove(&(who, hotkey)) == Some(u128::from(total)),
            "lending: RootStakeLockedTotal does not match ShortRootCollateral after the upgrade"
        );
    }
    ensure!(
        locked.is_empty(),
        "lending: RootStakeLockedTotal is missing an entry after the upgrade"
    );
    for (who, total) in ColdkeyRootStakeLockedTotal::<T>::iter() {
        ensure!(
            total > 0 && locked_by_coldkey.remove(&who) == Some(u128::from(total)),
            "lending: ColdkeyRootStakeLockedTotal does not match ShortRootCollateral after the upgrade"
        );
    }
    ensure!(
        locked_by_coldkey.is_empty(),
        "lending: ColdkeyRootStakeLockedTotal is missing an entry after the upgrade"
    );
    for (who, hotkey, count) in HolderHotkeyUseCount::<T>::iter() {
        ensure!(
            count > 0 && hotkey_uses.remove(&(who, hotkey)) == Some(count),
            "lending: HolderHotkeyUseCount does not match live positions after the upgrade"
        );
    }
    ensure!(
        hotkey_uses.is_empty(),
        "lending: HolderHotkeyUseCount is missing an entry after the upgrade"
    );
    Ok(())
}
