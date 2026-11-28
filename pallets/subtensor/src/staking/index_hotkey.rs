//! Index hotkeys: one keyless hotkey per subnet that spreads its stake weight over the
//! subnet's leading validators.
//!
//! Staking to a subnet's index hotkey is ordinary staking: `add_stake`, `remove_stake`, the
//! same share pool. What differs is where the stake weight goes. An index hotkey has no key
//! and no UID, so it cannot validate. It lends all of its stake weight to children that a
//! fixed rule picks from the subnet's last epoch ([`Pallet::index_children`]), and what those
//! children earn on it flows back into its pool as the dividend of any parent does. Nobody
//! chooses the validators, and no stake moves when they change.
//!
//! An index hotkey differs from an ordinary hotkey in exactly these ways:
//!
//! - it may have [`MAX_INDEX_CHILDREN`] children rather than five;
//! - its delegate take is zero and cannot change, so its pool keeps all it is paid;
//! - the protocol sets its children: no owner signs, and no stake threshold applies;
//! - nobody can register it, own it by registration, swap to it or make it a child.

use super::*;
use crate::staking::set_children::MAX_PARENTS_PER_CHILD;
use crate::subnets::mechanism::NULL_UID_BUDGET;
use crate::weights::WeightInfo;
use frame_support::{PalletId, weights::Weight};
use sp_runtime::{PerU16, traits::AccountIdConversion};
use subtensor_runtime_common::NetUid;

/// Marks an account of the pallet as an index hotkey.
pub const INDEX_HOTKEY_TAG: [u8; 4] = *b"idx/";

/// The most children an index hotkey lends its stake weight to.
pub const MAX_INDEX_CHILDREN: usize = 8;

/// The largest part of its stake weight an index hotkey lends to one child: a quarter.
pub const MAX_INDEX_CHILD_PROPORTION: u64 = u64::MAX / 4;

/// How many of a subnet's validators the rule looks at, best first, before it stops.
pub const MAX_INDEX_CANDIDATES: usize = 32;

/// The most subnets that can have an index hotkey.
pub const MAX_INDEX_SUBNETS: u32 = 1_024;

/// The storage reads of the idle step when the index on turn is not due: the list of
/// index subnets, the subnet, the time of the last refresh and the cooldown.
pub const INDEX_SCAN_READS: u64 = 4;

/// The storage reads of the idle step at its worst, by count: the four of the look, the
/// two vectors of the epoch, the index's children and the highest delegate take, five
/// for each candidate (its key, its list of parents, its take and the two lowest takes),
/// and four for each child that leaves or joins.
pub const INDEX_REFRESH_READS: u64 =
    INDEX_SCAN_READS + 4 + 5 * MAX_INDEX_CANDIDATES as u64 + 4 * MAX_INDEX_CHILDREN as u64;

/// The storage writes of the idle step at its worst: the index's lists of children and of
/// parents, the time of the refresh, and the list of parents of each child that leaves
/// and of each that joins.
pub const INDEX_REFRESH_WRITES: u64 = 3 + 2 * MAX_INDEX_CHILDREN as u64;

/// What the benchmark tool allows for the trie path of one storage read, in bytes: five
/// branch nodes of 495 bytes, as in a map of a million entries.
pub const PROOF_PATH_BYTES: u64 = 5 * 495;

/// The bytes of one entry of a list of children or of parents: a proportion and an
/// account of 32 bytes.
const RELATION_BYTES: u64 = 8 + 32;

/// The bytes of a list of parents at its limit.
const PARENTS_BYTES: u64 = 4 + MAX_PARENTS_PER_CHILD as u64 * RELATION_BYTES;

/// The bytes of the list of index subnets at its longest: two for each netuid.
const INDEX_SUBNETS_BYTES: u64 = 4 + 2 * MAX_INDEX_SUBNETS as u64;

/// The most bytes of storage proof that the idle step needs when the index on turn is
/// not due: the values that it reads, at their largest, and the trie path of each read.
pub const INDEX_SCAN_PROOF_BOUND: u64 =
    INDEX_SUBNETS_BYTES + 3 * 8 + INDEX_SCAN_READS * PROOF_PATH_BYTES;

/// The most bytes of storage proof that the idle step needs at its worst: every value
/// that it reads, at its largest, and the trie path of each read.
///
/// - the list of index subnets, at its longest;
/// - the dividends (two bytes for each UID) and the permits (one) of a subnet with the
///   most UIDs;
/// - the key (32 bytes) and the take of each candidate;
/// - a list of parents at its limit for each candidate and for each child that the index
///   has. The step rewrites no longer list, and of a longer list of a candidate it
///   decodes the length only;
/// - the index's list of children, and the small values: the takes and the times.
pub const INDEX_REFRESH_PROOF_BOUND: u64 = INDEX_SUBNETS_BYTES
    + (4 + 2 * NULL_UID_BUDGET as u64)
    + (4 + NULL_UID_BUDGET as u64)
    + MAX_INDEX_CANDIDATES as u64 * (32 + 2)
    + (MAX_INDEX_CANDIDATES + MAX_INDEX_CHILDREN) as u64 * PARENTS_BYTES
    + (4 + MAX_INDEX_CHILDREN as u64 * RELATION_BYTES)
    + 8 * 8
    + INDEX_REFRESH_READS * PROOF_PATH_BYTES;

impl<T: Config> Pallet<T> {
    /// The index hotkey of `netuid`: an account of this pallet that has no key.
    pub fn index_hotkey(netuid: NetUid) -> T::AccountId {
        T::SubtensorPalletId::get().into_sub_account_truncating((INDEX_HOTKEY_TAG, netuid))
    }

    /// The subnet `account` is the index hotkey of, if it is one. Reads no storage.
    pub fn index_hotkey_netuid(account: &T::AccountId) -> Option<NetUid> {
        match PalletId::try_from_sub_account::<([u8; 4], NetUid)>(account) {
            Some((pallet_id, (tag, netuid)))
                if pallet_id == T::SubtensorPalletId::get() && tag == INDEX_HOTKEY_TAG =>
            {
                Some(netuid)
            }
            _ => None,
        }
    }

    /// Whether `account` is an index hotkey. Reads no storage.
    pub fn is_index_hotkey(account: &T::AccountId) -> bool {
        Self::index_hotkey_netuid(account).is_some()
    }

    /// Whether `hotkey` is an account of the protocol that no coldkey may register or swap to.
    pub fn is_system_hotkey(hotkey: &T::AccountId) -> bool {
        Self::is_subnet_account_id(hotkey).is_some() || Self::is_index_hotkey(hotkey)
    }

    /// The most children `hotkey` may have on a subnet.
    pub fn max_children(hotkey: &T::AccountId) -> usize {
        if Self::is_index_hotkey(hotkey) {
            MAX_INDEX_CHILDREN
        } else {
            crate::MAX_CHILDREN
        }
    }

    /// Opens the index hotkey of `netuid` for staking, owned by `owner`, and sets its first
    /// children. Opening it again for the same owner changes nothing.
    ///
    /// The owner earns nothing by owning it: the take is zero. Ownership only exempts the
    /// owner's position from the sweep of small nominations, which matters to an owner that
    /// holds stake for others. An index hotkey has one owner for ever.
    pub fn do_open_index(netuid: NetUid, owner: &T::AccountId) -> DispatchResult {
        ensure!(
            !netuid.is_root() && Self::if_subnet_exist(netuid),
            Error::<T>::SubnetNotExists
        );
        let hotkey = Self::index_hotkey(netuid);
        match Owner::<T>::try_get(&hotkey) {
            Ok(current) => ensure!(current == *owner, Error::<T>::NonAssociatedColdKey),
            Err(_) => {
                Self::ensure_hotkey_owner_policy(owner, &hotkey)?;
                Owner::<T>::insert(&hotkey, owner);
                OwnedHotkeys::<T>::mutate(owner, |hotkeys| {
                    if !hotkeys.contains(&hotkey) {
                        hotkeys.push(hotkey.clone());
                    }
                });
            }
        }
        Delegates::<T>::insert(&hotkey, PerU16::zero());
        IndexSubnets::<T>::try_mutate(|subnets| {
            if !subnets.contains(&netuid) {
                subnets
                    .try_push(netuid)
                    .map_err(|_| Error::<T>::TooManyIndexSubnets)?;
            }
            Ok::<(), Error<T>>(())
        })?;
        Self::refresh_index(netuid);
        Ok(())
    }

    /// The children the index hotkey of `netuid` should have now, with their proportions.
    ///
    /// The rule, on the outputs of the subnet's last epoch:
    ///
    /// 1. take the UIDs that hold a validator permit and earned a dividend;
    /// 2. order them by dividend, highest first, then by UID;
    /// 3. walk at most [`MAX_INDEX_CANDIDATES`] of them and keep those whose childkey take
    ///    is no higher than the highest delegate take, and that can accept another parent;
    /// 4. stop at [`MAX_INDEX_CHILDREN`];
    /// 5. lend each the same proportion, at most [`MAX_INDEX_CHILD_PROPORTION`].
    ///
    /// With four children or more all of the stake weight is lent. With fewer, a quarter
    /// goes to each and the rest earns nothing until more validators qualify.
    ///
    /// The rule reads only the length of a candidate's list of parents. A list that was
    /// stored before [`MAX_PARENTS_PER_CHILD`] existed can be long, and the rule must not
    /// do more work for it. A child that the index has already counts the index among
    /// its parents, so it needs no room.
    pub fn index_children(netuid: NetUid) -> Vec<(u64, T::AccountId)> {
        let index = Self::index_hotkey(netuid);
        let current = ChildKeys::<T>::get(&index, netuid);
        let dividends = Dividends::<T>::get(netuid);
        let mut candidates: Vec<(PerU16, u16)> = ValidatorPermit::<T>::get(netuid)
            .into_iter()
            .zip(dividends)
            .enumerate()
            .filter(|(_, (permit, dividend))| *permit && !dividend.is_zero())
            .filter_map(|(uid, (_, dividend))| Some((dividend, u16::try_from(uid).ok()?)))
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        let max_take = MaxDelegateTake::<T>::get().deconstruct();
        let mut children: Vec<T::AccountId> = Vec::new();
        for (_, uid) in candidates.into_iter().take(MAX_INDEX_CANDIDATES) {
            let Ok(hotkey) = Keys::<T>::try_get(netuid, uid) else {
                continue;
            };
            let parents = ParentKeys::<T>::decode_len(&hotkey, netuid).unwrap_or_default();
            let has_room = parents < MAX_PARENTS_PER_CHILD
                || current.iter().any(|(_, child)| *child == hotkey);
            if has_room
                && !Self::is_index_hotkey(&hotkey)
                && !children.contains(&hotkey)
                && Self::get_childkey_take(&hotkey, netuid) <= max_take
            {
                children.push(hotkey);
            }
            if children.len() == MAX_INDEX_CHILDREN {
                break;
            }
        }

        let proportion = u64::MAX
            .checked_div(children.len() as u64)
            .unwrap_or_default()
            .min(MAX_INDEX_CHILD_PROPORTION);
        children
            .into_iter()
            .map(|child| (proportion, child))
            .collect()
    }

    /// Sets the children of the index hotkey of `netuid` to what the rule gives now. They
    /// take effect at once: the rule reads consensus outputs, so there is no owner's choice
    /// for nominators to wait out.
    ///
    /// A change rewrites the list of parents of every child that leaves, stays or joins.
    /// The index takes a child only if the child's list has room, and no list grows
    /// beyond [`MAX_PARENTS_PER_CHILD`], so each of those lists is within the limit. The
    /// refresh does not rely on that: if one of them is longer, it changes nothing.
    pub fn refresh_index(netuid: NetUid) {
        let index = Self::index_hotkey(netuid);
        let children = Self::index_children(netuid);
        let mut current = ChildKeys::<T>::get(&index, netuid);
        let mut wanted = children.clone();
        current.sort();
        wanted.sort();
        let within_the_limit = current.iter().chain(wanted.iter()).all(|(_, child)| {
            ParentKeys::<T>::decode_len(child, netuid).unwrap_or_default() <= MAX_PARENTS_PER_CHILD
        });
        if current != wanted && within_the_limit {
            Self::persist_pending_chidren_ok(netuid, &index, &children);
        }
        IndexRefreshedAt::<T>::insert(netuid, Self::get_current_block_as_u64());
    }

    /// Refreshes at most one index hotkey, if the step fits in `limit`. Each subnet with
    /// an index has its turn every so many blocks as there are such subnets, and is
    /// refreshed on its turn if [`PendingChildKeyCooldown`] has passed since its last
    /// refresh: the same time an ordinary parent waits for a change of children. Returns
    /// the weight used.
    ///
    /// The step has two weights, each with a benchmark, and each counts time and storage
    /// proof: the step at its worst, which reads the epoch's vectors and the parents of
    /// every candidate and replaces every child (`refresh_index`), and the step when the
    /// index on turn is not due (`index_refresh_scan`). The step reads nothing unless
    /// `limit` covers the worst case in both, and it reports one of the two. Until the
    /// reference machine has measured the benchmarks, the two weights are envelopes of
    /// measured calls (see `weights.rs`).
    pub fn process_index_refresh(limit: Weight) -> Weight {
        let scan = <T as Config>::WeightInfo::index_refresh_scan();
        let refresh = <T as Config>::WeightInfo::refresh_index().max(scan);
        if !refresh.all_lte(limit) {
            return Weight::zero();
        }
        let subnets = IndexSubnets::<T>::get();
        let now = Self::get_current_block_as_u64();
        let Some(netuid) = now
            .checked_rem(subnets.len() as u64)
            .and_then(|turn| subnets.get(usize::try_from(turn).ok()?))
            .copied()
        else {
            return scan;
        };
        if !Self::if_subnet_exist(netuid) {
            // Dissolution closes the index. This only guards a list that was left behind.
            IndexSubnets::<T>::mutate(|subnets| subnets.retain(|listed| *listed != netuid));
            IndexRefreshedAt::<T>::remove(netuid);
            return refresh;
        }
        let due =
            IndexRefreshedAt::<T>::get(netuid).saturating_add(PendingChildKeyCooldown::<T>::get());
        if now < due {
            return scan;
        }
        Self::refresh_index(netuid);
        refresh
    }
}
