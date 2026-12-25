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
//!
//! One more hotkey is an index hotkey of this kind: the TAO hotkey of the rails
//! ([`rails::TAO_HOTKEY_ACCOUNT`]). The hub stakes the bridges' TAO there on root. Root has
//! no children, but root stake counts on every subnet: so the TAO hotkey lends its weight
//! on each subnet that has an index hotkey, to the children that the same rule picks
//! there, and is refreshed on that subnet's turn.

use super::*;
use crate::staking::set_children::MAX_PARENTS_PER_CHILD;
use crate::weights::WeightInfo;
use frame_support::{PalletId, weights::Weight};
use sp_runtime::{PerU16, traits::AccountIdConversion};
use subtensor_runtime_common::{NetUid, rails};

/// Marks an account of the pallet as an index hotkey.
pub const INDEX_HOTKEY_TAG: [u8; 4] = *b"idx/";

/// The most children an index hotkey lends its stake weight to.
pub const MAX_INDEX_CHILDREN: usize = 10;

/// The largest part of its stake weight an index hotkey lends to one child: a quarter.
pub const MAX_INDEX_CHILD_PROPORTION: u64 = u64::MAX / 4;

/// How many of a subnet's validators the rule looks at, best first, before it stops.
pub const MAX_INDEX_CANDIDATES: usize = 32;

/// The most subnets that can have an index hotkey.
pub const MAX_INDEX_SUBNETS: u32 = 1_024;

/// The longest list of parents that an index hotkey reads.
///
/// A list of parents holds at most [`MAX_PARENTS_PER_CHILD`] entries, and no write makes
/// a list longer than that. But a list that was stored before that limit existed can hold
/// more, and it stays as it is until its parents leave it. The index reads the list of
/// each of its candidates, so the weight of that work must cover the longest list on the
/// chain. The upgrade that brings index hotkeys starts a measurement of that list, which
/// runs once in the idle time of the blocks that follow ([`LongestParentKeys`]). No index
/// opens or refreshes on a chain where the list is longer than this constant, or where it
/// is not measured yet. When this was written, the longest list on a public network had
/// 129 entries (testnet); mainnet had none above the limit.
pub const MAX_LEGACY_PARENTS: usize = 256;

// A list at the limit is one that the index reads.
const _: () = assert!(MAX_PARENTS_PER_CHILD <= MAX_LEGACY_PARENTS);

/// The storage reads of the idle step when the index on turn is not due: the list of
/// index subnets, the subnet, the time of the last refresh, the cooldown, and the length
/// of the chain's longest list of parents.
pub const INDEX_SCAN_READS: u64 = 5;

/// The storage reads of the idle step at its worst. Every access counts, also one that
/// reads a key again:
///
/// - the five of the look;
/// - the rule: the index's children, the two vectors of the epoch and the highest
///   delegate take, and five for each candidate (its key, its take, the two lowest
///   takes, and the length of its list of parents);
/// - the change: the index's own list of parents three times and its children once more,
///   and three for each place of a child (the list of the child that leaves it, and
///   twice the list of the child that takes it).
pub const INDEX_REFRESH_READS: u64 =
    INDEX_SCAN_READS + 4 + 5 * MAX_INDEX_CANDIDATES as u64 + 4 + 3 * MAX_INDEX_CHILDREN as u64;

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

/// The bytes of a list of parents with `entries` entries.
pub const fn parents_bytes(entries: u64) -> u64 {
    entries.saturating_mul(RELATION_BYTES).saturating_add(4)
}

/// The bytes of the longest list of parents that the index reads.
const PARENTS_BYTES: u64 = parents_bytes(MAX_LEGACY_PARENTS as u64);

/// The bytes of the list of index subnets at its longest: two for each netuid.
const INDEX_SUBNETS_BYTES: u64 = 4 + 2 * MAX_INDEX_SUBNETS as u64;

/// The most UIDs that a vector of the epoch can have an entry for: a UID is a `u16`.
const UIDS: u64 = 1 << 16;

/// The most bytes of storage proof that the idle step needs when the index on turn is
/// not due: the values that it reads, at their largest, and the trie path of each read.
pub const INDEX_SCAN_PROOF_BOUND: u64 =
    INDEX_SUBNETS_BYTES + 4 * 8 + INDEX_SCAN_READS * PROOF_PATH_BYTES;

/// The most bytes of storage proof that the idle step needs at its worst: every value
/// that it reads, at its largest, and the trie path of each read. No term rests on what
/// the chain's state happens to be:
///
/// - the list of index subnets, at its longest;
/// - the dividends (two bytes for each UID) and the permits (one) of a subnet that has
///   every UID;
/// - the key (32 bytes) and the take of each candidate;
/// - a list of parents of [`MAX_LEGACY_PARENTS`] entries for each candidate, for each
///   child that the index has, and for the index itself. The step runs only on a chain
///   that has no longer list;
/// - the index's list of children, and the small values: the takes and the times.
pub const INDEX_REFRESH_PROOF_BOUND: u64 = INDEX_SUBNETS_BYTES
    + (4 + 2 * UIDS)
    + (4 + UIDS)
    + MAX_INDEX_CANDIDATES as u64 * (32 + 2)
    + (MAX_INDEX_CANDIDATES + MAX_INDEX_CHILDREN + 1) as u64 * PARENTS_BYTES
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

    /// Whether `account` is an index hotkey: of a subnet, or the TAO hotkey of the rails.
    /// Reads no storage.
    pub fn is_index_hotkey(account: &T::AccountId) -> bool {
        Self::index_hotkey_netuid(account).is_some() || rails::is_tao_hotkey(account)
    }

    /// The TAO hotkey of the rails ([`rails::TAO_HOTKEY_ACCOUNT`]).
    pub fn tao_hotkey() -> T::AccountId {
        T::AccountId::decode(&mut &rails::TAO_HOTKEY_ACCOUNT[..])
            .unwrap_or_else(|_| Self::index_hotkey(NetUid::ROOT))
    }

    /// Opens the TAO hotkey of the rails for staking on root, owned by `owner`. Opening it
    /// again for the same owner changes nothing. Its children come on each subnet's turn
    /// ([`Pallet::process_index_refresh`]).
    pub fn do_open_tao_index(owner: &T::AccountId) -> DispatchResult {
        let hotkey = Self::tao_hotkey();
        if Self::take_index_hotkey(&hotkey, owner, TaoIndexOpen::<T>::get())? {
            Delegates::<T>::insert(&hotkey, PerU16::zero());
        }
        TaoIndexOpen::<T>::put(true);
        Ok(())
    }

    /// Makes `owner` the owner of the index hotkey `hotkey`. Returns whether it was not
    /// the owner before. Once the index is `open`, no other owner can take it.
    ///
    /// An index hotkey has no key, and its address is public. A runtime before the index
    /// hotkeys let any coldkey associate one with itself, and let a validator name one as
    /// its child. No such claim is anyone's: the owner of the index takes the hotkey from
    /// whoever claimed it, and the child relations that name it end. Stake that another
    /// coldkey put at the hotkey stays that coldkey's.
    fn take_index_hotkey(
        hotkey: &T::AccountId,
        owner: &T::AccountId,
        open: bool,
    ) -> Result<bool, DispatchError> {
        let taken = match Owner::<T>::try_get(hotkey) {
            Ok(current) if current == *owner => false,
            Ok(_) if open => return Err(Error::<T>::NonAssociatedColdKey.into()),
            Ok(current) => {
                OwnedHotkeys::<T>::mutate(&current, |hotkeys| hotkeys.retain(|h| h != hotkey));
                true
            }
            Err(_) => {
                Self::ensure_hotkey_owner_policy(owner, hotkey)?;
                true
            }
        };
        if taken {
            Owner::<T>::insert(hotkey, owner);
            OwnedHotkeys::<T>::mutate(owner, |hotkeys| {
                if !hotkeys.contains(hotkey) {
                    hotkeys.push(hotkey.clone());
                }
            });
        }
        // The children that a squatter gave the hotkey: the index sets its own. Also when
        // the owner has the hotkey already, as after a swap of the squatter's coldkey into
        // the vault: until the index is open, no child of the hotkey is the index's.
        if taken || !open {
            Self::clear_index_children(hotkey);
        }
        // What a squatter left before the upgrade, even for the owner that has the hotkey
        // already: the hotkey as a child of a validator, and the suspension of its child
        // relations, which the threshold no longer checks for an index hotkey.
        let named: Vec<(NetUid, Vec<(u64, T::AccountId)>)> =
            ParentKeys::<T>::iter_prefix(hotkey).collect();
        for (netuid, parents) in named {
            for (_, parent) in parents {
                ChildKeys::<T>::mutate(&parent, netuid, |children| {
                    children.retain(|(_, child)| child != hotkey)
                });
            }
            ParentKeys::<T>::remove(hotkey, netuid);
        }
        ChildkeyThresholdSuspended::<T>::remove(hotkey);
        ChildkeyThresholdChecks::<T>::remove(hotkey);
        Ok(taken)
    }

    /// Ends the child relations of `hotkey` as a parent, and the children it waits for.
    fn clear_index_children(hotkey: &T::AccountId) {
        let given: Vec<(NetUid, Vec<(u64, T::AccountId)>)> =
            ChildKeys::<T>::iter_prefix(hotkey).collect();
        for (netuid, children) in given {
            for (_, child) in children {
                // A child left with no parent keeps no empty row.
                ParentKeys::<T>::mutate_exists(&child, netuid, |parents| {
                    if let Some(list) = parents {
                        list.retain(|(_, parent)| parent != hotkey);
                        if list.is_empty() {
                            *parents = None;
                        }
                    }
                });
            }
            ChildKeys::<T>::remove(hotkey, netuid);
        }
        for netuid in Self::get_all_subnet_netuids() {
            PendingChildKeys::<T>::remove(netuid, hotkey);
        }
    }

    /// Sets the children of the TAO hotkey on `netuid` to what the rule of the index
    /// hotkeys gives there now, if the hotkey is open.
    pub fn refresh_tao_index(netuid: NetUid) {
        let hotkey = Self::tao_hotkey();
        // Only an index that the hub opened: an owner alone is not one.
        if !TaoIndexOpen::<T>::get() || !Owner::<T>::contains_key(&hotkey) {
            return;
        }
        let mut current = ChildKeys::<T>::get(&hotkey, netuid);
        let children = Self::index_children_after(netuid, &current);
        let mut wanted = children.clone();
        current.sort();
        wanted.sort();
        if current != wanted {
            Self::persist_pending_chidren_ok(netuid, &hotkey, &children);
        }
    }

    /// Whether `hotkey` is an account of the protocol that no coldkey may register or swap to.
    pub fn is_system_hotkey(hotkey: &T::AccountId) -> bool {
        Self::is_subnet_account_id(hotkey).is_some() || Self::is_index_hotkey(hotkey)
    }

    /// Whether `hotkey` takes the root share of the dividends that its stake earns: a
    /// hotkey registered on root, or the TAO hotkey of the rails. The TAO hotkey holds root
    /// stake only and validates nothing, so it has no root uid; it earns as a parent of the
    /// validators that it lends its weight to, and the TAO vault claims what it earned.
    pub fn earns_root_dividends(hotkey: &T::AccountId) -> bool {
        Uids::<T>::contains_key(NetUid::ROOT, hotkey) || rails::is_tao_hotkey(hotkey)
    }

    /// The most children `hotkey` may have on a subnet.
    pub fn max_children(hotkey: &T::AccountId) -> usize {
        if Self::is_index_hotkey(hotkey) {
            MAX_INDEX_CHILDREN
        } else {
            crate::MAX_CHILDREN
        }
    }

    /// Whether an index hotkey can read the lists of parents of this chain: they were
    /// measured, and none was longer than [`MAX_LEGACY_PARENTS`]. None grows beyond
    /// [`MAX_PARENTS_PER_CHILD`] after that.
    pub fn index_can_read_parents() -> bool {
        LongestParentKeys::<T>::get().is_some_and(|longest| longest <= MAX_LEGACY_PARENTS as u32)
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
        ensure!(
            Self::index_can_read_parents(),
            Error::<T>::ParentKeysTooLong
        );
        let hotkey = Self::index_hotkey(netuid);
        Self::take_index_hotkey(&hotkey, owner, IndexSubnets::<T>::get().contains(&netuid))?;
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
    pub fn index_children(netuid: NetUid) -> Vec<(u64, T::AccountId)> {
        let current = ChildKeys::<T>::get(Self::index_hotkey(netuid), netuid);
        Self::index_children_after(netuid, &current)
    }

    /// The rule of [`Self::index_children`], for an index whose children are `current`.
    ///
    /// The rule reads only the length of a candidate's list of parents, and it reads the
    /// same storage for a candidate whether the list has room or not. A child that the
    /// index has already counts the index among its parents, so it needs no room.
    fn index_children_after(
        netuid: NetUid,
        current: &[(u64, T::AccountId)],
    ) -> Vec<(u64, T::AccountId)> {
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
            if Self::is_index_hotkey(&hotkey)
                || children.contains(&hotkey)
                || Self::get_childkey_take(&hotkey, netuid) > max_take
            {
                continue;
            }
            let parents = ParentKeys::<T>::decode_len(&hotkey, netuid).unwrap_or_default();
            if parents < MAX_PARENTS_PER_CHILD || current.iter().any(|(_, child)| *child == hotkey)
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
    /// beyond [`MAX_PARENTS_PER_CHILD`], so each of those lists is within that limit.
    pub fn refresh_index(netuid: NetUid) {
        let index = Self::index_hotkey(netuid);
        let mut current = ChildKeys::<T>::get(&index, netuid);
        let children = Self::index_children_after(netuid, &current);
        let mut wanted = children.clone();
        current.sort();
        wanted.sort();
        if current != wanted {
            Self::persist_pending_chidren_ok(netuid, &index, &children);
        }
        IndexRefreshedAt::<T>::insert(netuid, Self::get_current_block_as_u64());
    }

    /// The weight of the idle step when the index on turn is not due: what its benchmark
    /// gives (`index_refresh_scan`), and never less than the step's own bound, which is
    /// its reads by count and the storage proof of what they read at its largest.
    pub fn index_scan_weight() -> Weight {
        <T as Config>::WeightInfo::index_refresh_scan().max(
            Weight::from_parts(0, INDEX_SCAN_PROOF_BOUND)
                .saturating_add(T::DbWeight::get().reads(INDEX_SCAN_READS)),
        )
    }

    /// The weight of the idle step at its worst: it reads the epoch's vectors and the
    /// parents of every candidate, and replaces every child. It is what the benchmark
    /// gives (`refresh_index`), and never less than the step's own bound, which is its
    /// storage accesses by count and the storage proof of every value that it reads at its
    /// largest. It covers [`Pallet::index_scan_weight`].
    ///
    /// The bound is a floor under the measured weight, because a benchmark measures one
    /// state: its storage proof has the trie of a small chain, and it counts a key that is
    /// read twice one time. The bound holds in every state.
    ///
    /// A subnet's turn refreshes two hotkeys there: the subnet's index hotkey and the TAO
    /// hotkey of the rails. So this is twice the worst case of one.
    pub fn index_refresh_weight() -> Weight {
        <T as Config>::WeightInfo::refresh_index()
            .max(
                Weight::from_parts(0, INDEX_REFRESH_PROOF_BOUND).saturating_add(
                    T::DbWeight::get().reads_writes(INDEX_REFRESH_READS, INDEX_REFRESH_WRITES),
                ),
            )
            .max(Self::index_scan_weight())
            .saturating_mul(2)
    }

    /// Refreshes at most one index hotkey, if the step fits in `limit`. Each subnet with
    /// an index has its turn every so many blocks as there are such subnets, and is
    /// refreshed on its turn if [`PendingChildKeyCooldown`] has passed since its last
    /// refresh: the same time an ordinary parent waits for a change of children. Returns
    /// the weight used.
    ///
    /// The step has two weights, each with a benchmark, and each counts time and storage
    /// proof: the step at its worst ([`Pallet::index_refresh_weight`]), and the step when
    /// the index on turn is not due ([`Pallet::index_scan_weight`]). The step reads nothing
    /// unless `limit` covers the worst case in both, and it reports one of the two. Until
    /// the reference machine has measured the benchmarks, a measured call stands in for
    /// each (see `weights.rs`). Measured or not, neither weight is below the step's own
    /// bound above.
    ///
    /// The step reads a list of parents only on a chain that has none longer than
    /// [`MAX_LEGACY_PARENTS`], which is what its weights cover. No index opens on another
    /// chain, so the check here guards a state that no call makes.
    pub fn process_index_refresh(limit: Weight) -> Weight {
        let scan = Self::index_scan_weight();
        let refresh = Self::index_refresh_weight();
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
        if !Self::index_can_read_parents() || now < due {
            return scan;
        }
        Self::refresh_index(netuid);
        Self::refresh_tao_index(netuid);
        refresh
    }
}
