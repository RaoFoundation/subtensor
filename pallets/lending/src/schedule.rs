//! When the chain acts on a position by itself: its interest charges and its end.
//!
//! The rule. "Once per window, at a random block, decided at that block." A window is a
//! run of blocks. At each block inside it, a position that has not fired in the window
//! fires with probability one over the blocks the window has left, this block included.
//! So it fires exactly once in the window, every block of the window is equally likely,
//! and it has fired by the window's last block, where the probability is one. The coin of
//! a block reads the hash of the parent block, which no one knows before that block is
//! made, mixed with the position's id and the window. Nothing about the block a position
//! will fire at is stored, and nothing on chain can compute it ahead of time.
//!
//! The coin ([`fires`]). Think of a circle of 2^64 places. A position stands on one place
//! for one window: its ticket, a hash of the window and of the position's id
//! ([`ticket`]). A block points at one place: its draw, the first eight bytes of the hash
//! of its parent block ([`draw`]). The position fires at the block if its ticket is on the
//! arc that starts at the draw and covers one part in `blocks left` of the circle
//! ([`arc`]). The ticket is fixed for the window and says nothing about the block: every
//! block points at a fresh place.
//!
//! Why tickets. The chain must not toss a coin for every open position in every block:
//! that is one storage read per position per block. `Schedule` keeps the positions of a
//! window in the order of their tickets. The positions that fire at a block are those on
//! one arc, so the hook reads them with one walk of that arc and reads no position that
//! does not fire. The work of a block is bounded by the windows in play and the per-block
//! budgets, whatever the number of open positions.
//!
//! Positions of one window must count the same blocks left, so they share the window's
//! last block. That fixes how the windows are laid out:
//!
//! * Charges ([`Lane::Charge`]). The chain's blocks are cut into windows of
//!   `charge_interval_blocks`, the same for every position: window `n` is the blocks
//!   `n * interval` to `(n + 1) * interval - 1`. A position is charged once in each window
//!   after the one it was opened in, and after a charge its next one is in the next
//!   window. An entry is keyed by the last block of its window.
//! * Ends ([`Lane::ShortEnd`], [`Lane::LongEnd`]). Nothing ends a position before its
//!   maximum duration. Its end window starts at `opened_at + duration` and runs for at
//!   most [`END_WINDOW_BLOCKS`], one day. Positions opened in the same
//!   [`END_SET_BLOCKS`] blocks are one set and share the last block of their window: the
//!   last block of the day of the first block of the set. So the window of a position is
//!   its day 8, cut short at its end by less than [`END_SET_BLOCKS`] blocks. An entry is
//!   keyed by its set, and the duration is read when the hook runs: a change of the
//!   duration moves the windows of open positions, as it moved their expiry before.
//!
//! Budgets. A block runs at most `max_charges_per_block` charges and
//! `max_expiries_per_block` ends. The positions of an arc that the budget did not reach
//! fire first in the next block ([`CarriedArc`]). A window that has ended with positions
//! left in it, because of the budget or because root changed a parameter, is taken whole,
//! oldest first.

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{storage::StoragePrefixedMap, traits::Get, weights::Weight};
use frame_system::pallet_prelude::BlockNumberFor;
use scale_info::TypeInfo;
use sp_core::hashing::blake2_256;
use sp_runtime::SaturatedConversion;
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::NetUid;

use crate::{Carried, Config, LendingParamsStore, Pallet, Schedule, types::Side};

/// The length of the window in which the chain ends a position that has reached its
/// maximum duration, in blocks: one day.
pub const END_WINDOW_BLOCKS: u64 = 7_200;

/// Positions opened within this many blocks of each other, counted from block zero, are
/// one set: they share the last block of their end window. The window of a position is
/// shorter than [`END_WINDOW_BLOCKS`] by its opening block's place in its set, so by less
/// than this. A smaller value makes the windows more even and gives the hook more sets to
/// visit in a block: at most `END_WINDOW_BLOCKS / END_SET_BLOCKS + 1` of each end lane.
pub const END_SET_BLOCKS: u64 = 600;

/// The most windows of one lane the hook visits in a block.
pub const MAX_WINDOWS_PER_BLOCK: u32 = 32;

/// The proof size of one read of `Schedule`, in bytes: its largest key, 68 bytes, and the
/// trie path to it.
pub const SCHEDULE_READ_PROOF_SIZE: u64 = 2_543;

/// A block number, or the number of a set, as a key of `Schedule`: its big-endian bytes,
/// so the map iterates in number order.
pub type BlockKey = [u8; 8];

/// A ticket as a key of `Schedule`: its big-endian bytes, so a window iterates in ticket
/// order.
pub type TicketKey = [u8; 8];

/// What the chain does to a position by itself, each with its own windows.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub enum Lane {
    /// The interest charges of every position.
    Charge,
    /// The ends of the shorts: the chain's full close.
    ShortEnd,
    /// The ends of the longs of both kinds, which share one maximum duration: the default.
    LongEnd,
}

impl Lane {
    /// The lane of the end of a position of `side`.
    #[must_use]
    pub fn end_of(side: Side) -> Self {
        match side {
            Side::Short => Self::ShortEnd,
            Side::Long | Side::BuyLong => Self::LongEnd,
        }
    }
}

/// The part of an arc that a block's budget did not reach: the positions on it fire first
/// in the next block.
#[freeze_struct("8a02c154f7f18de6")]
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct CarriedArc {
    /// The window of the arc.
    pub window: BlockKey,
    /// The first place of the part that is left.
    pub from: u64,
    /// Its length, in places.
    pub places: u64,
}

/// Where a window stands at a block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// The window has not started: nothing in it fires.
    NotYet,
    /// The window is in play and has this many blocks left, this block included.
    Left(u64),
    /// The window has ended: everything left in it fires.
    Ended,
}

/// The place of a position on the circle for one window: a hash of the lane, the window
/// and the position's id (its side, its subnet and the encoded account of its holder).
#[must_use]
pub fn ticket(lane: Lane, window: u64, side: Side, netuid: NetUid, who: &[u8]) -> u64 {
    let hash = blake2_256(&(b"lending/ticket", lane, window, side, netuid, who).encode());
    first_u64(&hash)
}

/// The place a block points at: the first eight bytes of the hash of its parent block.
#[must_use]
pub fn draw(parent_hash: &[u8]) -> u64 {
    first_u64(parent_hash)
}

fn first_u64(bytes: &[u8]) -> u64 {
    let mut first = [0u8; 8];
    for (to, from) in first.iter_mut().zip(bytes) {
        *to = *from;
    }
    u64::from_be_bytes(first)
}

/// The length of the arc of a block of a window with `blocks_left` blocks left, this block
/// included: one part in `blocks_left` of the circle, in places. `None` is the whole
/// circle: the last block of a window.
#[must_use]
pub fn arc(blocks_left: u64) -> Option<u64> {
    if blocks_left <= 1 {
        None
    } else {
        u64::MAX.checked_div(blocks_left)
    }
}

/// Whether a place is on the arc of `places` places that starts at `from`. The arc goes
/// around the end of the circle.
#[must_use]
pub fn on_arc(place: u64, from: u64, places: Option<u64>) -> bool {
    places.is_none_or(|places| place.wrapping_sub(from) < places)
}

/// The coin of the rule: whether a position with `ticket` fires at a block with `draw`
/// when its window has `blocks_left` blocks left, this block included. Over the draws it
/// is true with probability one in `blocks_left`, and always at the last block.
#[must_use]
pub fn fires(ticket: u64, draw: u64, blocks_left: u64) -> bool {
    on_arc(ticket, draw, arc(blocks_left))
}

/// The last block of the charge window that holds `now`: the windows are the blocks
/// `n * interval` to `(n + 1) * interval - 1`. An `interval` of zero is read as one block;
/// the setter refuses such a value.
#[must_use]
pub fn window_end(now: u64, interval: u32) -> u64 {
    let step = u64::from(interval.max(1));
    now.checked_div(step)
        .unwrap_or(0)
        .saturating_add(1)
        .saturating_mul(step)
        .saturating_sub(1)
}

/// One position that fires at a block.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FiredEntry<AccountId> {
    /// Its window: the last block of a charge window, or the set of an end window.
    pub window: u64,
    /// Its ticket.
    pub ticket: u64,
    /// The position.
    pub side: Side,
    pub netuid: NetUid,
    pub who: AccountId,
    /// The part of its arc from its own place on, if the budget stops before it.
    pub rest: Option<CarriedArc>,
}

/// The positions of one lane that fire at a block, in the order the hook takes them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Fired<AccountId> {
    /// At most the budget.
    pub entries: Vec<FiredEntry<AccountId>>,
    /// The part of an arc that the budget did not reach.
    pub cut: Option<CarriedArc>,
    /// `Schedule` keys read.
    pub reads: u32,
}

impl<T: Config> Pallet<T> {
    /// The place this block points at.
    fn draw_of_block() -> u64 {
        draw(frame_system::Pallet::<T>::parent_hash().as_ref())
    }

    /// The `Schedule` key of a position in a window.
    #[allow(clippy::type_complexity)]
    fn schedule_key(
        lane: Lane,
        window: u64,
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
    ) -> (Lane, BlockKey, TicketKey, (Side, NetUid, T::AccountId)) {
        let place = who.using_encoded(|who| ticket(lane, window, side, netuid, who));
        (
            lane,
            window.to_be_bytes(),
            place.to_be_bytes(),
            (side, netuid, who.clone()),
        )
    }

    /// The last block of the window of the next charge of a position that is opened or
    /// charged at `now`: the last block of the charge window after the one that holds
    /// `now`.
    #[must_use]
    pub fn next_charge_by(now: BlockNumberFor<T>, interval: u32) -> BlockNumberFor<T> {
        window_end(now.saturated_into(), interval)
            .saturating_add(u64::from(interval.max(1)))
            .saturated_into()
    }

    /// Adds the charge of a position to the window that ends at `charge_by`.
    pub(crate) fn schedule_charge(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        charge_by: BlockNumberFor<T>,
    ) {
        let window: u64 = charge_by.saturated_into();
        Schedule::<T>::insert(
            Self::schedule_key(Lane::Charge, window, side, netuid, who),
            (),
        );
    }

    /// Removes the charge of a position from the window that ends at `charge_by`.
    pub(crate) fn unschedule_charge(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        charge_by: BlockNumberFor<T>,
    ) {
        let window: u64 = charge_by.saturated_into();
        Schedule::<T>::remove(Self::schedule_key(Lane::Charge, window, side, netuid, who));
    }

    /// Whether the position has its charge in the window that ends at `charge_by`.
    #[must_use]
    pub fn charge_is_scheduled(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        charge_by: BlockNumberFor<T>,
    ) -> bool {
        let window: u64 = charge_by.saturated_into();
        Schedule::<T>::contains_key(Self::schedule_key(Lane::Charge, window, side, netuid, who))
    }

    /// The set of a position opened at `opened_at`: positions of one set share the last
    /// block of their end window.
    #[must_use]
    pub fn end_set(opened_at: BlockNumberFor<T>) -> u64 {
        let opened: u64 = opened_at.saturated_into();
        opened.checked_div(END_SET_BLOCKS).unwrap_or(0)
    }

    /// The first block of the end window of a position of `side` opened at `opened_at`,
    /// under the duration in force now: `opened_at + duration`. Nothing ends the position
    /// before it.
    #[must_use]
    pub fn ends_from(side: Side, opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        let opened: u64 = opened_at.saturated_into();
        opened
            .saturating_add(u64::from(Self::max_duration_blocks(side)))
            .saturated_into()
    }

    /// The last block of the end window of a position of `side` opened at `opened_at`,
    /// under the duration in force now: the chain has ended the position by this block,
    /// unless the per-block budget made it wait.
    #[must_use]
    pub fn ends_by(side: Side, opened_at: BlockNumberFor<T>) -> BlockNumberFor<T> {
        Self::end_set_last_block(Lane::end_of(side), Self::end_set(opened_at)).saturated_into()
    }

    /// The first block at which a position of the set can end: the start of the window of
    /// a position opened in the first block of the set.
    fn end_set_first_block(lane: Lane, set: u64) -> u64 {
        let duration = match lane {
            Lane::ShortEnd => Self::max_duration_blocks(Side::Short),
            Lane::Charge | Lane::LongEnd => Self::max_duration_blocks(Side::Long),
        };
        set.saturating_mul(END_SET_BLOCKS)
            .saturating_add(u64::from(duration))
    }

    /// The last block of the end windows of a set: one day from its first block.
    fn end_set_last_block(lane: Lane, set: u64) -> u64 {
        Self::end_set_first_block(lane, set)
            .saturating_add(END_WINDOW_BLOCKS)
            .saturating_sub(1)
    }

    /// Adds the end of a position opened at `opened_at` to its set.
    pub(crate) fn schedule_end(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        opened_at: BlockNumberFor<T>,
    ) {
        let (lane, set) = (Lane::end_of(side), Self::end_set(opened_at));
        Schedule::<T>::insert(Self::schedule_key(lane, set, side, netuid, who), ());
    }

    /// Removes the end of a position opened at `opened_at` from its set.
    pub(crate) fn unschedule_end(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        opened_at: BlockNumberFor<T>,
    ) {
        let (lane, set) = (Lane::end_of(side), Self::end_set(opened_at));
        Schedule::<T>::remove(Self::schedule_key(lane, set, side, netuid, who));
    }

    /// Whether the end of a position opened at `opened_at` is still to come: the chain has
    /// not tried to end the position.
    #[must_use]
    pub fn end_is_scheduled(
        side: Side,
        netuid: NetUid,
        who: &T::AccountId,
        opened_at: BlockNumberFor<T>,
    ) -> bool {
        let (lane, set) = (Lane::end_of(side), Self::end_set(opened_at));
        Schedule::<T>::contains_key(Self::schedule_key(lane, set, side, netuid, who))
    }

    /// Where the window `window` of `lane` stands at `now`.
    ///
    /// A charge window is keyed by its last block. It is in play from the first block of
    /// the charge window, under the interval in force now, that holds that last block. A
    /// set of ends is in play from the first block at which one of its positions can end.
    #[must_use]
    pub fn stage(lane: Lane, window: u64, now: u64, interval: u32) -> Stage {
        let (first, last) = match lane {
            Lane::Charge => ((window <= window_end(now, interval)).then_some(now), window),
            Lane::ShortEnd | Lane::LongEnd => (
                Some(Self::end_set_first_block(lane, window)),
                Self::end_set_last_block(lane, window),
            ),
        };
        if last < now {
            Stage::Ended
        } else if first.is_some_and(|first| first <= now) {
            Stage::Left(last.saturating_sub(now).saturating_add(1))
        } else {
            Stage::NotYet
        }
    }

    /// The raw storage key that sorts before every entry of `lane` from `window` on, and
    /// within `window` from the place `from` on.
    fn raw_key(lane: Lane, window: Option<u64>, from: Option<u64>) -> Vec<u8> {
        let mut key = Schedule::<T>::final_prefix().to_vec();
        key.extend(lane.encode());
        if let Some(window) = window {
            key.extend(window.to_be_bytes());
            if let Some(from) = from {
                key.extend(from.to_be_bytes());
            }
        }
        key
    }

    /// The first window of `lane` at or after `from` that holds an entry. One read.
    fn next_window(lane: Lane, from: u64) -> Option<u64> {
        Schedule::<T>::iter_keys_from(Self::raw_key(lane, Some(from), None))
            .next()
            .filter(|(found, _, _, _)| *found == lane)
            .map(|(_, window, _, _)| u64::from_be_bytes(window))
    }

    /// Reads the entries of one window on the arc of `places` places from `from`, in the
    /// order of the arc, into `fired`, up to `most` entries in all. Returns `false` if it
    /// stopped for the budget: `fired.cut` is then the part of the arc that is left.
    fn read_arc(
        lane: Lane,
        window: u64,
        from: u64,
        places: Option<u64>,
        most: usize,
        fired: &mut Fired<T::AccountId>,
    ) -> bool {
        // The arc goes around the end of the circle: its second part starts at place zero
        // and stops before `from`.
        let wraps = from != 0 && places.is_none_or(|places| from.checked_add(places).is_none());
        for (start, second_part) in [(from, false), (0, true)] {
            if second_part && !wraps {
                break;
            }
            fired.reads = fired.reads.saturating_add(1);
            for (found, found_window, place, (side, netuid, who)) in
                Schedule::<T>::iter_keys_from(Self::raw_key(lane, Some(window), Some(start)))
            {
                let place = u64::from_be_bytes(place);
                if found != lane || u64::from_be_bytes(found_window) != window {
                    // The end of the window.
                    break;
                }
                if (second_part && place >= from) || !on_arc(place, from, places) {
                    // The end of the arc.
                    return true;
                }
                let rest = places.map(|places| CarriedArc {
                    window: window.to_be_bytes(),
                    from: place,
                    places: places.saturating_sub(place.wrapping_sub(from)),
                });
                if fired.entries.len() >= most {
                    fired.cut = rest;
                    return false;
                }
                fired.reads = fired.reads.saturating_add(1);
                fired.entries.push(FiredEntry {
                    window,
                    ticket: place,
                    side,
                    netuid,
                    who,
                    rest,
                });
            }
        }
        true
    }

    /// The positions of `lane` that fire at `now`, at most `most`, in the order the hook
    /// takes them: the windows oldest first; in a window, the arc from its start.
    ///
    /// * A window that has ended is taken whole.
    /// * A window in play gives the positions on this block's arc of it. If the block
    ///   before left a part of an arc of the window, that part is read and the window gets
    ///   no new arc in this block.
    /// * The walk stops at the first window that has not started: no later one has.
    ///
    /// It removes nothing. The caller takes the entries, or some of them, and keeps the
    /// part of an arc it did not reach ([`Self::carry`]).
    pub(crate) fn fired(lane: Lane, now: BlockNumberFor<T>, most: u32) -> Fired<T::AccountId> {
        let now: u64 = now.saturated_into();
        let most = usize::try_from(most).unwrap_or(usize::MAX);
        let mut fired = Fired {
            entries: Vec::new(),
            cut: None,
            reads: 1,
        };
        let carried = Carried::<T>::get(lane);
        let interval = LendingParamsStore::<T>::get().charge_interval_blocks;
        let mut from = 0u64;
        for _ in 0..MAX_WINDOWS_PER_BLOCK {
            fired.reads = fired.reads.saturating_add(1);
            let Some(window) = Self::next_window(lane, from) else {
                break;
            };
            let whole = match Self::stage(lane, window, now, interval) {
                Stage::NotYet => break,
                Stage::Ended => Self::read_arc(lane, window, 0, None, most, &mut fired),
                Stage::Left(blocks_left) => {
                    match carried.filter(|arc| arc.window == window.to_be_bytes()) {
                        Some(arc) => Self::read_arc(
                            lane,
                            window,
                            arc.from,
                            Some(arc.places),
                            most,
                            &mut fired,
                        ),
                        None => Self::read_arc(
                            lane,
                            window,
                            Self::draw_of_block(),
                            arc(blocks_left),
                            most,
                            &mut fired,
                        ),
                    }
                }
            };
            if !whole {
                break;
            }
            let Some(next) = window.checked_add(1) else {
                break;
            };
            from = next;
        }
        fired
    }

    /// Keeps the part of an arc of `lane` that this block did not reach, for the next
    /// block, or forgets the one the block before left.
    pub(crate) fn carry(lane: Lane, rest: Option<CarriedArc>) {
        if Carried::<T>::get(lane) != rest {
            Carried::<T>::set(lane, rest);
        }
    }

    /// Takes a fired position out of `Schedule`.
    pub(crate) fn take_fired(lane: Lane, entry: &FiredEntry<T::AccountId>) {
        Schedule::<T>::remove((
            lane,
            entry.window.to_be_bytes(),
            entry.ticket.to_be_bytes(),
            (entry.side, entry.netuid, entry.who.clone()),
        ));
    }

    /// The weight of `reads` reads of `Schedule` keys by the walks of a block: the
    /// database weight. It is not a measurement.
    #[must_use]
    pub fn schedule_reads_weight(reads: u32) -> Weight {
        T::DbWeight::get()
            .reads(reads.into())
            .saturating_add(Weight::from_parts(
                0,
                SCHEDULE_READ_PROOF_SIZE.saturating_mul(reads.into()),
            ))
    }

    /// The most `Schedule` reads the walks of one block can make with the budgets in
    /// force ([`Self::max_schedule_reads_with`]).
    #[must_use]
    pub fn max_schedule_reads() -> u32 {
        let budgets = Self::work_budgets();
        Self::max_schedule_reads_with(
            budgets.max_charges_per_block,
            budgets.max_expiries_per_block,
        )
    }

    /// The most `Schedule` reads the walks of one block can make with a budget of
    /// `charges` charges and of `expiries` ends: for each lane the carried arc, one read
    /// to find each window and two to start its arc, and one read for each position
    /// taken and the one after the last. The two end lanes each read up to the budget of
    /// the ends.
    #[must_use]
    pub fn max_schedule_reads_with(charges: u32, expiries: u32) -> u32 {
        let lane = |budget: u32| {
            budget
                .saturating_add(2)
                .saturating_add(MAX_WINDOWS_PER_BLOCK.saturating_mul(3))
        };
        lane(charges).saturating_add(lane(expiries).saturating_mul(2))
    }
}
