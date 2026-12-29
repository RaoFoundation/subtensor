use super::*;
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::weights::WeightMeter;
use pallet_alpha_assets::AlphaAssetsInterface;
use safe_math::FixedExt;
use scale_info::TypeInfo;
use sp_std::collections::btree_map::BTreeMap;
use sp_std::collections::btree_set::BTreeSet;
use sp_std::ops::Neg;
use substrate_fixed::transcendental::exp;
use substrate_fixed::types::{I64F64, U64F64};
use subtensor_runtime_common::NetUid;

pub const ONE_YEAR: u64 = 7200 * 365 + 1800;
pub const LOCK_STATE_ZERO_THRESHOLD: u64 = 100;

/// Exponential lock state for a coldkey on a subnet.
#[crate::freeze_struct("1f6be20a66128b8d")]
#[derive(Encode, Decode, DecodeWithMemTracking, Clone, PartialEq, Eq, Debug, TypeInfo)]
pub struct LockState {
    /// Exponentially decaying locked amount.
    pub locked_mass: AlphaBalance,
    /// Matured decaying score (integral of locked_mass over time).
    pub conviction: U64F64,
    /// Block number of last roll-forward.
    pub last_update: u64,
}

// All fields have fixed-width SCALE encodings; the representation is unchanged.
impl MaxEncodedLen for LockState {
    fn max_encoded_len() -> usize {
        AlphaBalance::max_encoded_len()
            .saturating_add(U64F64::max_encoded_len())
            .saturating_add(u64::max_encoded_len())
    }
}

impl LockState {
    pub fn is_zero(&self) -> bool {
        self.locked_mass < AlphaBalance::from(LOCK_STATE_ZERO_THRESHOLD)
            && self.conviction < U64F64::saturating_from_num(LOCK_STATE_ZERO_THRESHOLD)
    }
}

/// Change produced by rolling a lock forward. Locked mass only ever
/// decreases, but conviction can move either way (it matures upward from
/// locked mass and decays downward once the mass is gone), so its change is
/// carried as separate unsigned growth/decay components.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RollDelta {
    pub locked_mass_delta: AlphaBalance,
    pub conviction_decay: U64F64,
    pub conviction_growth: U64F64,
}

impl RollDelta {
    pub fn zero() -> Self {
        Self {
            locked_mass_delta: AlphaBalance::ZERO,
            conviction_decay: U64F64::saturating_from_num(0),
            conviction_growth: U64F64::saturating_from_num(0),
        }
    }

    pub fn is_zero(&self) -> bool {
        self.locked_mass_delta.is_zero()
            && self.conviction_decay == U64F64::saturating_from_num(0)
            && self.conviction_growth == U64F64::saturating_from_num(0)
    }
}

/// A struct that incapsulates Lock primitives such as adding, removing,
/// rolling, and updating aggregates.
///
/// This model has one individual lock state, which relates to the stake owner
/// (locking coldkey) lock and 2 aggregates that are maintained in operations.
pub struct ConvictionModel {
    /// Whether this model's individual lock targets the subnet owner hotkey.
    owner_lock: bool,
    /// Last block at which this hotkey stopped being the subnet owner hotkey, if any
    /// (used for O(1) lazy settlement when `owner_lock == false`).
    owner_lost_at: Option<u64>,
    /// Whether this model's individual lock uses the non-decaying lock mode.
    perpetual_lock: bool,
    /// Individual stake owner coldkey lock
    individual_lock: LockState,
    individual_lock_dirty: bool,
    /// Perpetual aggregate
    agg_perpetual_general: LockState,
    agg_perpetual_general_dirty: bool,
    /// Decaying aggregate
    agg_decaying_general: LockState,
    agg_decaying_general_dirty: bool,
}

impl ConvictionModel {
    pub fn new(
        owner_lock: bool,
        perpetual_lock: bool,
        individual_lock: LockState,
        agg_perpetual_general: LockState,
        agg_decaying_general: LockState,
    ) -> Self {
        Self {
            owner_lock,
            owner_lost_at: None,
            perpetual_lock,
            individual_lock,
            individual_lock_dirty: false,
            agg_perpetual_general,
            agg_perpetual_general_dirty: false,
            agg_decaying_general,
            agg_decaying_general_dirty: false,
        }
    }

    pub fn with_owner_lost_at(mut self, owner_lost_at: Option<u64>) -> Self {
        self.owner_lost_at = owner_lost_at;
        self
    }

    pub fn individual_lock(&self) -> &LockState {
        &self.individual_lock
    }

    pub fn agg_perpetual_general(&self) -> &LockState {
        &self.agg_perpetual_general
    }

    pub fn agg_decaying_general(&self) -> &LockState {
        &self.agg_decaying_general
    }

    pub fn aggregate_lock(&self) -> &LockState {
        if self.perpetual_lock {
            &self.agg_perpetual_general
        } else {
            &self.agg_decaying_general
        }
    }

    pub fn individual_lock_dirty(&self) -> bool {
        self.individual_lock_dirty
    }

    pub fn agg_perpetual_general_dirty(&self) -> bool {
        self.agg_perpetual_general_dirty
    }

    pub fn agg_decaying_general_dirty(&self) -> bool {
        self.agg_decaying_general_dirty
    }

    pub fn merge(&mut self, conv: &ConvictionModel) {
        self.merge_individual_lock(&conv.individual_lock);
        self.add_to_aggregate(&conv.agg_perpetual_general);
        self.add_to_decaying_aggregate(&conv.agg_decaying_general);
    }

    /// Merge an exact individual lock into the aggregate bucket belonging to this hotkey.
    /// Lending uses this when collateral moves to an already-used destination hotkey.
    pub fn merge_individual_lock(&mut self, lock: &LockState) {
        self.individual_lock = Self::merge_lock(&self.individual_lock, lock);
        self.individual_lock_dirty = true;
    }

    pub fn add_to_decaying_aggregate(&mut self, added: &LockState) {
        self.agg_decaying_general = Self::merge_lock(&self.agg_decaying_general, added);
        self.agg_decaying_general_dirty = true;
    }

    pub fn set_individual_lock(&mut self, lock: LockState) {
        self.individual_lock = lock;
        self.individual_lock_dirty = true;
    }

    pub fn roll_forward(&mut self, now: u64, unlock_rate: u64, maturity_rate: u64) {
        let mut rolled_individual_lock =
            Self::roll_forward_lock_without_dust_cleanup_with_owner_lost(
                self.individual_lock.clone(),
                now,
                unlock_rate,
                maturity_rate,
                self.owner_lock,
                self.perpetual_lock,
                self.owner_lost_at,
            );
        // Each state advances from its own timestamp. The aggregate may already
        // include part of this individual's growth, and also contains other
        // individuals whose clocks must not be advanced by this member's delta.
        self.roll_forward_aggregate(now, unlock_rate, maturity_rate);
        if rolled_individual_lock.is_zero() {
            // Dust removal is an actual reduction, unlike time progression.
            // Remove only the residual at `now`, never the stale member's mass.
            self.reduce_aggregate(
                rolled_individual_lock.locked_mass,
                rolled_individual_lock.conviction,
            );
            rolled_individual_lock.locked_mass = AlphaBalance::ZERO;
            rolled_individual_lock.conviction = U64F64::saturating_from_num(0);
        }
        self.individual_lock = rolled_individual_lock;
        self.individual_lock_dirty = true;
    }

    pub fn roll_forward_aggregate(&mut self, now: u64, unlock_rate: u64, maturity_rate: u64) {
        let owner_lock = self.owner_lock;
        let perpetual_lock = self.perpetual_lock;
        let (aggregate, aggregate_dirty) = self.aggregate_mut();
        *aggregate = Self::roll_forward_lock(
            aggregate.clone(),
            now,
            unlock_rate,
            maturity_rate,
            owner_lock,
            perpetual_lock,
        )
        .0;
        *aggregate_dirty = true;
    }

    pub fn add_to_aggregate(&mut self, added: &LockState) {
        let (aggregate, aggregate_dirty) = self.aggregate_mut();
        *aggregate = Self::merge_lock(aggregate, added);
        *aggregate_dirty = true;
    }

    pub fn reduce_aggregate(&mut self, locked_mass: AlphaBalance, conviction: U64F64) {
        let (aggregate, aggregate_dirty) = self.aggregate_mut();
        *aggregate = Self::reduce_lock(aggregate, locked_mass, conviction);
        *aggregate_dirty = true;
    }

    pub fn reduce(&mut self, locked_mass: AlphaBalance, conviction: U64F64) {
        self.individual_lock = Self::reduce_lock(&self.individual_lock, locked_mass, conviction);
        self.individual_lock_dirty = true;

        let (aggregate, aggregate_dirty) = self.aggregate_mut();
        *aggregate = Self::reduce_lock(aggregate, locked_mass, conviction);
        *aggregate_dirty = true;
    }

    fn aggregate_mut(&mut self) -> (&mut LockState, &mut bool) {
        if self.perpetual_lock {
            (
                &mut self.agg_perpetual_general,
                &mut self.agg_perpetual_general_dirty,
            )
        } else {
            (
                &mut self.agg_decaying_general,
                &mut self.agg_decaying_general_dirty,
            )
        }
    }

    fn merge_lock(lhs: &LockState, rhs: &LockState) -> LockState {
        LockState {
            locked_mass: lhs.locked_mass.saturating_add(rhs.locked_mass),
            conviction: lhs.conviction.saturating_add(rhs.conviction),
            last_update: lhs.last_update.max(rhs.last_update),
        }
    }

    fn reduce_lock(lock: &LockState, locked_mass: AlphaBalance, conviction: U64F64) -> LockState {
        LockState {
            locked_mass: lock.locked_mass.saturating_sub(locked_mass),
            conviction: lock.conviction.saturating_sub(conviction),
            last_update: lock.last_update,
        }
    }

    pub fn exp_decay(dt: u64, tau: u64) -> U64F64 {
        if tau == 0 || dt == 0 {
            if dt == 0 {
                return U64F64::saturating_from_num(1);
            }
            return U64F64::saturating_from_num(0);
        }
        let min_ratio = I64F64::saturating_from_num(-40);
        let neg_ratio = I64F64::saturating_from_num((dt as i128).neg())
            .checked_div(I64F64::saturating_from_num(tau))
            .unwrap_or(min_ratio);
        let clamped = neg_ratio.max(min_ratio);
        let decay: I64F64 = exp(clamped).unwrap_or(I64F64::saturating_from_num(0));
        if decay < I64F64::saturating_from_num(0) {
            U64F64::saturating_from_num(0)
        } else {
            U64F64::saturating_from_num(decay)
        }
    }

    fn calculate_decayed_mass_and_conviction(
        locked_mass: AlphaBalance,
        conviction: U64F64,
        dt: u64,
        unlock_rate: u64,
        maturity_rate: u64,
        perpetual_lock: bool,
    ) -> (AlphaBalance, U64F64) {
        let unlock_decay = Self::exp_decay(dt, unlock_rate);
        let maturity_decay = Self::exp_decay(dt, maturity_rate);
        let mass_fixed = U64F64::saturating_from_num(locked_mass);
        let new_locked_mass = if perpetual_lock {
            locked_mass
        } else {
            unlock_decay
                .saturating_mul(mass_fixed)
                .saturating_to_num::<u64>()
                .into()
        };

        let conviction_from_existing = maturity_decay.saturating_mul(conviction);
        let conviction_from_mass = if perpetual_lock {
            mass_fixed.saturating_mul(U64F64::saturating_from_num(1).saturating_sub(maturity_decay))
        } else if unlock_rate == maturity_rate {
            let dt_fixed = U64F64::saturating_from_num(dt);
            let maturity_rate_fixed = U64F64::saturating_from_num(maturity_rate);
            mass_fixed.saturating_mul(
                dt_fixed
                    .safe_div(maturity_rate_fixed)
                    .saturating_mul(maturity_decay),
            )
        } else if unlock_rate == 0 || maturity_rate == 0 {
            U64F64::saturating_from_num(0)
        } else {
            let tau_x = I64F64::saturating_from_num(unlock_rate);
            let tau_delta = I64F64::saturating_from_num(
                (unlock_rate as i128).saturating_sub(maturity_rate as i128),
            );
            let decay_delta = I64F64::saturating_from_num(unlock_decay)
                .saturating_sub(I64F64::saturating_from_num(maturity_decay));
            let gamma = tau_x
                .saturating_mul(decay_delta)
                .checked_div(tau_delta)
                .unwrap_or(I64F64::saturating_from_num(0));
            if gamma <= I64F64::saturating_from_num(0) {
                U64F64::saturating_from_num(0)
            } else {
                mass_fixed.saturating_mul(U64F64::saturating_from_num(gamma))
            }
        };
        let new_conviction = conviction_from_existing.saturating_add(conviction_from_mass);
        (new_locked_mass, new_conviction)
    }

    pub fn roll_forward_lock(
        lock: LockState,
        now: u64,
        unlock_rate: u64,
        maturity_rate: u64,
        owner_lock: bool,
        perpetual_lock: bool,
    ) -> (LockState, RollDelta) {
        Self::roll_forward_lock_with_owner_lost(
            lock,
            now,
            unlock_rate,
            maturity_rate,
            owner_lock,
            perpetual_lock,
            None,
        )
    }

    pub fn roll_forward_lock_with_owner_lost(
        lock: LockState,
        now: u64,
        unlock_rate: u64,
        maturity_rate: u64,
        owner_lock: bool,
        perpetual_lock: bool,
        owner_lost_at: Option<u64>,
    ) -> (LockState, RollDelta) {
        let previous_locked_mass = lock.locked_mass;
        let previous_conviction = lock.conviction;
        let mut rolled = Self::roll_forward_lock_without_dust_cleanup_with_owner_lost(
            lock,
            now,
            unlock_rate,
            maturity_rate,
            owner_lock,
            perpetual_lock,
            owner_lost_at,
        );

        if rolled.is_zero() {
            rolled.locked_mass = AlphaBalance::ZERO;
            rolled.conviction = U64F64::saturating_from_num(0);
        }

        let roll_delta = RollDelta {
            locked_mass_delta: previous_locked_mass.saturating_sub(rolled.locked_mass),
            conviction_decay: previous_conviction.saturating_sub(rolled.conviction),
            conviction_growth: rolled.conviction.saturating_sub(previous_conviction),
        };

        (rolled, roll_delta)
    }

    fn roll_forward_lock_without_dust_cleanup_with_owner_lost(
        lock: LockState,
        now: u64,
        unlock_rate: u64,
        maturity_rate: u64,
        owner_lock: bool,
        perpetual_lock: bool,
        owner_lost_at: Option<u64>,
    ) -> LockState {
        if !owner_lock
            && let Some(lost_at) = owner_lost_at
            && lock.last_update < lost_at
            && lost_at <= now
        {
            let at_lost = Self::roll_forward_lock_without_dust_cleanup(
                lock,
                lost_at,
                unlock_rate,
                maturity_rate,
                true,
                perpetual_lock,
            );
            return Self::roll_forward_lock_without_dust_cleanup(
                at_lost,
                now,
                unlock_rate,
                maturity_rate,
                false,
                perpetual_lock,
            );
        }
        Self::roll_forward_lock_without_dust_cleanup(
            lock,
            now,
            unlock_rate,
            maturity_rate,
            owner_lock,
            perpetual_lock,
        )
    }

    fn roll_forward_lock_without_dust_cleanup(
        lock: LockState,
        now: u64,
        unlock_rate: u64,
        maturity_rate: u64,
        owner_lock: bool,
        perpetual_lock: bool,
    ) -> LockState {
        let mut rolled = if now > lock.last_update {
            let dt = now.saturating_sub(lock.last_update);
            let (new_locked_mass, new_conviction) = Self::calculate_decayed_mass_and_conviction(
                lock.locked_mass,
                lock.conviction,
                dt,
                unlock_rate,
                maturity_rate,
                perpetual_lock,
            );

            LockState {
                locked_mass: new_locked_mass,
                conviction: new_conviction,
                last_update: now,
            }
        } else {
            lock
        };

        if owner_lock {
            rolled.conviction = U64F64::saturating_from_num(u64::from(rolled.locked_mass));
        }

        rolled
    }
}

impl<T: Config> Pallet<T> {
    pub fn add_locking_coldkey(hotkey: &T::AccountId, netuid: NetUid, coldkey: &T::AccountId) {
        LockingColdkeys::<T>::insert((netuid, hotkey, coldkey), ());
    }

    pub fn maybe_remove_locking_coldkey(
        hotkey: &T::AccountId,
        netuid: NetUid,
        coldkey: &T::AccountId,
    ) {
        LockingColdkeys::<T>::remove((netuid, hotkey, coldkey));
    }

    pub fn account_rejects_locked_alpha(coldkey: &T::AccountId) -> bool {
        // An account of the hub never takes locked alpha, whatever flag it came to have
        // (as by a swap of a coldkey into it before its accounts were protected): its
        // stake must stay free to redeem.
        subtensor_runtime_common::rails::is_hub_account(coldkey)
            || AccountFlags::<T>::get(coldkey) & crate::ACCOUNT_FLAGS_ACCEPT_LOCKED_ALPHA != 1
    }

    pub fn set_accept_locked_alpha(coldkey: &T::AccountId, enabled: bool) {
        AccountFlags::<T>::mutate_exists(coldkey, |maybe_flags| {
            let mut flags = maybe_flags.unwrap_or_default();
            if enabled {
                flags |= crate::ACCOUNT_FLAGS_ACCEPT_LOCKED_ALPHA;
            } else {
                flags &= !crate::ACCOUNT_FLAGS_ACCEPT_LOCKED_ALPHA;
            }
            *maybe_flags = if flags == 0 { None } else { Some(flags) };
        });
    }

    pub fn ensure_can_receive_locked_alpha(
        coldkey: &T::AccountId,
        amount: AlphaBalance,
    ) -> DispatchResult {
        let rejects_locked_alpha = Self::account_rejects_locked_alpha(coldkey);
        Self::ensure_can_receive_locked_alpha_with_flag(rejects_locked_alpha, amount)
    }

    fn ensure_can_receive_locked_alpha_with_flag(
        rejects_locked_alpha: bool,
        amount: AlphaBalance,
    ) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        ensure!(!rejects_locked_alpha, Error::<T>::AccountRejectsLockedAlpha);
        Ok(())
    }

    pub fn insert_lock_state(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        lock_state: LockState,
    ) {
        if lock_state.is_zero() {
            if T::Lending::buy_long_lock_hotkey(coldkey, netuid).as_ref() != Some(hotkey) {
                Self::maybe_remove_locking_coldkey(hotkey, netuid, coldkey);
            }
            // If there is no record previously, this is a no-op
            Lock::<T>::remove((coldkey, netuid, hotkey));
        } else {
            Self::add_locking_coldkey(hotkey, netuid, coldkey);
            Lock::<T>::insert((coldkey, netuid, hotkey), lock_state);
        }
    }

    pub fn insert_hotkey_lock_state(netuid: NetUid, hotkey: &T::AccountId, lock_state: LockState) {
        if !lock_state.locked_mass.is_zero()
            || lock_state.conviction > U64F64::saturating_from_num(0)
        {
            HotkeyLock::<T>::insert(netuid, hotkey, lock_state);
        } else {
            HotkeyLock::<T>::remove(netuid, hotkey);
        }
    }

    pub fn insert_decaying_hotkey_lock_state(
        netuid: NetUid,
        hotkey: &T::AccountId,
        lock_state: LockState,
    ) {
        if !lock_state.locked_mass.is_zero()
            || lock_state.conviction > U64F64::saturating_from_num(0)
        {
            DecayingHotkeyLock::<T>::insert(netuid, hotkey, lock_state);
        } else {
            DecayingHotkeyLock::<T>::remove(netuid, hotkey);
        }
    }

    pub(crate) fn is_subnet_owner_hotkey(netuid: NetUid, hotkey: &T::AccountId) -> bool {
        hotkey == &SubnetOwnerHotkey::<T>::get(netuid)
    }

    pub fn is_perpetual_lock(coldkey: &T::AccountId, netuid: NetUid) -> bool {
        DecayingLock::<T>::get(coldkey, netuid) == Some(false)
    }

    pub(crate) fn empty_lock(now: u64) -> LockState {
        LockState {
            locked_mass: AlphaBalance::ZERO,
            conviction: U64F64::saturating_from_num(0),
            last_update: now,
        }
    }

    pub(crate) fn read_conviction_model_for_hotkey(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        now: u64,
    ) -> ConvictionModel {
        Self::read_conviction_model_for_hotkey_with_owner_status(
            coldkey,
            netuid,
            hotkey,
            now,
            Self::is_subnet_owner_hotkey(netuid, hotkey),
        )
    }

    /// Roll an individual lock on `(netuid, hotkey)` forward to `now`, lazily settling
    /// across `LastOwnerHotkeyLostBlock(netuid, hotkey)` when the hotkey is no longer the
    /// subnet owner hotkey.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn roll_forward_lock_for_hotkey(
        netuid: NetUid,
        hotkey: &T::AccountId,
        lock: LockState,
        now: u64,
        unlock_rate: u64,
        maturity_rate: u64,
        owner_lock: bool,
        perpetual_lock: bool,
    ) -> (LockState, RollDelta) {
        let owner_lost_at = if owner_lock {
            None
        } else {
            LastOwnerHotkeyLostBlock::<T>::get(netuid, hotkey)
        };
        ConvictionModel::roll_forward_lock_with_owner_lost(
            lock,
            now,
            unlock_rate,
            maturity_rate,
            owner_lock,
            perpetual_lock,
            owner_lost_at,
        )
    }

    fn read_conviction_model_for_hotkey_with_owner_status(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        now: u64,
        owner_lock: bool,
    ) -> ConvictionModel {
        let owner_lost_at = if owner_lock {
            None
        } else {
            LastOwnerHotkeyLostBlock::<T>::get(netuid, hotkey)
        };
        ConvictionModel::new(
            owner_lock,
            Self::is_perpetual_lock(coldkey, netuid),
            Lock::<T>::get((coldkey, netuid, hotkey)).unwrap_or_else(|| Self::empty_lock(now)),
            HotkeyLock::<T>::get(netuid, hotkey).unwrap_or_else(|| Self::empty_lock(now)),
            DecayingHotkeyLock::<T>::get(netuid, hotkey).unwrap_or_else(|| Self::empty_lock(now)),
        )
        .with_owner_lost_at(owner_lost_at)
    }

    pub(crate) fn read_conviction_model(
        coldkey: &T::AccountId,
        netuid: NetUid,
        now: u64,
    ) -> Option<(T::AccountId, ConvictionModel)> {
        Lock::<T>::iter_prefix((coldkey, netuid))
            .next()
            .map(|(hotkey, _lock)| {
                let model = Self::read_conviction_model_for_hotkey(coldkey, netuid, &hotkey, now);
                (hotkey, model)
            })
    }

    pub(crate) fn save_conviction_model(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        model: ConvictionModel,
    ) {
        if model.individual_lock_dirty() {
            Self::insert_lock_state(coldkey, netuid, hotkey, model.individual_lock().clone());
        }
        if model.agg_perpetual_general_dirty() {
            Self::insert_hotkey_lock_state(netuid, hotkey, model.agg_perpetual_general().clone());
        }
        if model.agg_decaying_general_dirty() {
            Self::insert_decaying_hotkey_lock_state(
                netuid,
                hotkey,
                model.agg_decaying_general().clone(),
            );
        }
    }

    pub fn do_set_perpetual_lock(
        coldkey: &T::AccountId,
        netuid: NetUid,
        enabled: bool,
    ) -> DispatchResult {
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);

        let now = Self::get_current_block_as_u64();
        let current_enabled = Self::is_perpetual_lock(coldkey, netuid);

        let moved_lock =
            if let Some((hotkey, mut model)) = Self::read_conviction_model(coldkey, netuid, now) {
                model.roll_forward(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());
                let rolled = model.individual_lock().clone();
                Self::save_conviction_model(coldkey, netuid, &hotkey, model);

                if current_enabled != enabled {
                    Self::reduce_aggregate_lock(
                        coldkey,
                        &hotkey,
                        netuid,
                        rolled.locked_mass,
                        rolled.conviction,
                    );
                    (!rolled.is_zero()).then_some((hotkey, rolled))
                } else {
                    None
                }
            } else {
                None
            };

        let moved_buy_long = if current_enabled != enabled {
            T::Lending::on_perpetual_lock_change(coldkey, netuid, current_enabled, enabled)
        } else {
            None
        };

        if enabled {
            DecayingLock::<T>::insert(coldkey, netuid, false);
        } else {
            DecayingLock::<T>::remove(coldkey, netuid);
        }

        if let Some((hotkey, rolled)) = moved_lock {
            Self::add_aggregate_lock(coldkey, &hotkey, netuid, rolled);
        }
        if let Some((hotkey, rolled)) = moved_buy_long {
            Self::add_aggregate_lock(coldkey, &hotkey, netuid, rolled);
        }
        Self::deposit_event(Event::PerpetualLockUpdated {
            coldkey: coldkey.clone(),
            netuid,
            enabled,
        });
        Ok(())
    }

    /// Returns the sum of raw alpha shares for a coldkey across all hotkeys on a given subnet.
    pub fn total_coldkey_alpha_on_subnet(coldkey: &T::AccountId, netuid: NetUid) -> AlphaBalance {
        StakingHotkeys::<T>::get(coldkey)
            .into_iter()
            .map(|hotkey| {
                Self::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, coldkey, netuid)
            })
            .fold(AlphaBalance::ZERO, |acc, stake| acc.saturating_add(stake))
    }

    /// Returns the current locked amount for a coldkey on a subnet.
    pub fn get_current_locked(coldkey: &T::AccountId, netuid: NetUid) -> AlphaBalance {
        Self::get_coldkey_lock(coldkey, netuid).map_or(AlphaBalance::ZERO, |lock| lock.locked_mass)
    }

    /// Returns the current conviction for a coldkey on a subnet (rolled forward to now).
    pub fn get_conviction(coldkey: &T::AccountId, netuid: NetUid) -> U64F64 {
        Self::get_coldkey_lock(coldkey, netuid)
            .map(|lock| lock.conviction)
            .unwrap_or_else(|| U64F64::saturating_from_num(0))
    }

    /// Returns the current lock for a coldkey on a subnet, rolled forward to now.
    pub fn get_coldkey_lock(coldkey: &T::AccountId, netuid: NetUid) -> Option<LockState> {
        let now = Self::get_current_block_as_u64();
        let mut lock =
            Self::read_conviction_model(coldkey, netuid, now).map(|(_hotkey, mut model)| {
                model.roll_forward(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());
                model.individual_lock().clone()
            });
        if let Some(hotkey) = T::Lending::buy_long_lock_hotkey(coldkey, netuid) {
            let side = T::Lending::rolled_buy_long_lock(coldkey, netuid, &hotkey);
            lock = Some(match lock {
                Some(main) => LockState {
                    locked_mass: main.locked_mass.saturating_add(side.locked_mass),
                    conviction: main.conviction.saturating_add(side.conviction),
                    last_update: main.last_update.max(side.last_update),
                },
                None => side,
            });
        }
        lock
    }

    /// (total_stake, locked_mass, available_to_unstake) for a coldkey on one subnet.
    ///
    /// The conviction lock is subnet-wide: it blocks unstaking from any hotkey on
    /// that subnet, not from a single hotkey position. Miner registration
    /// collateral is also subtracted here as a coldkey-wide residual; call sites
    /// that know the origin hotkey must additionally call
    /// `ensure_hotkey_covers_collateral` so the bond cannot be covered by free
    /// stake on a sibling hotkey. On root, the root stake that lending shorts lock
    /// as collateral is taken off as well.
    pub fn stake_availability(
        coldkey: &T::AccountId,
        netuid: NetUid,
    ) -> (AlphaBalance, AlphaBalance, AlphaBalance) {
        let total = Self::total_coldkey_alpha_on_subnet(coldkey, netuid);
        let off_stake_collateral = T::Lending::buy_long_lock_hotkey(coldkey, netuid)
            .map(|hotkey| T::Lending::rolled_buy_long_lock(coldkey, netuid, &hotkey).locked_mass)
            .unwrap_or(AlphaBalance::ZERO);
        let locked = Self::get_current_locked(coldkey, netuid).saturating_sub(off_stake_collateral);
        let collateral = Self::total_miner_collateral_for_coldkey(coldkey, netuid);
        let available = total
            .saturating_sub(locked)
            .saturating_sub(collateral)
            .saturating_sub(Self::lending_root_lock_for_coldkey(coldkey, netuid));
        (total, locked, available)
    }

    /// The root stake of `coldkey` that lending shorts lock, on root; zero elsewhere.
    pub fn lending_root_lock_for_coldkey(coldkey: &T::AccountId, netuid: NetUid) -> AlphaBalance {
        if netuid.is_root() {
            AlphaBalance::from(T::Lending::total_root_stake_locked(coldkey))
        } else {
            AlphaBalance::ZERO
        }
    }

    /// The root stake of `(coldkey, hotkey)` that lending shorts lock, on root; zero
    /// elsewhere.
    pub fn lending_root_lock_for_pair(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> AlphaBalance {
        if netuid.is_root() {
            AlphaBalance::from(T::Lending::root_stake_locked(coldkey, hotkey))
        } else {
            AlphaBalance::ZERO
        }
    }

    /// Alpha the coldkey can still unstake on this subnet right now.
    pub fn available_to_unstake(coldkey: &T::AccountId, netuid: NetUid) -> AlphaBalance {
        let (_, _, available) = Self::stake_availability(coldkey, netuid);
        available
    }

    /// Ensures that the amount can be unstaked
    pub fn ensure_available_to_unstake(
        coldkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
    ) -> Result<(), Error<T>> {
        let alpha_available = Self::available_to_unstake(coldkey, netuid);
        ensure!(alpha_available >= amount, Error::<T>::StakeUnavailable);
        Ok(())
    }

    /// Bound of collateral reconciliation when a conviction lock changes. This is a
    /// database-weight estimate for the new side table and two decay-policy reads.
    pub fn lending_lock_change_weight() -> frame_support::weights::Weight {
        T::DbWeight::get().reads_writes(3, 1)
    }

    /// Actual reserve when this coldkey has a conviction lock on the subnet. The lock-prefix
    /// read is already part of the reserve; an empty prefix performs no collateral callback
    /// and refunds the whole reserve, leaving the pre-existing stake execution weight.
    pub fn lending_lock_actual_weight(
        coldkey: &T::AccountId,
        netuid: NetUid,
    ) -> frame_support::weights::Weight {
        if Lock::<T>::iter_prefix((coldkey, netuid)).next().is_some() {
            Self::lending_lock_change_weight()
        } else {
            Weight::zero()
        }
    }

    /// Storage-free worst-case bound for buy-long bookkeeping on a hotkey swap.
    /// Avoids pre-auth `LockingColdkeys` prefix scans; post-dispatch weight accounts for
    /// actual moved locks via `lock_move_weight`.
    pub fn lending_lock_hotkey_swap_weight_bound() -> frame_support::weights::Weight {
        T::Lending::lock_move_weight_bound()
    }

    /// Locks stake for a coldkey on a subnet to a specific hotkey.
    /// If no lock exists, creates one. If one exists, the hotkey must match.
    /// Top-up adds to locked_mass after rolling forward.
    pub fn do_lock_stake(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        amount: AlphaBalance,
    ) -> dispatch::DispatchResult {
        Self::lock_stake_inner(coldkey, netuid, hotkey, amount, true)
    }
    fn lock_stake_inner(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        amount: AlphaBalance,
        _user_purchase: bool,
    ) -> dispatch::DispatchResult {
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);
        ensure!(!amount.is_zero(), Error::<T>::AmountTooLow);
        ensure!(
            Self::hotkey_account_exists(hotkey),
            Error::<T>::HotKeyAccountNotExists
        );

        let separated = T::Lending::buy_long_lock_hotkey(coldkey, netuid);
        let lockable = Self::total_coldkey_alpha_on_subnet(coldkey, netuid)
            .saturating_sub(Self::total_miner_collateral_for_coldkey(coldkey, netuid))
            .saturating_sub(Self::lending_root_lock_for_coldkey(coldkey, netuid));
        let now = Self::get_current_block_as_u64();

        let mut model = match Self::read_conviction_model(coldkey, netuid, now) {
            Some((existing_hotkey, model)) => {
                ensure!(*hotkey == existing_hotkey, Error::<T>::LockHotkeyMismatch);
                model
            }
            None => {
                ensure!(
                    separated.as_ref().is_none_or(|source| source == hotkey),
                    Error::<T>::LockHotkeyMismatch
                );
                Self::read_conviction_model_for_hotkey(coldkey, netuid, hotkey, now)
            }
        };
        model.roll_forward(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());

        let before = model.individual_lock().clone();
        let new_locked_mass = u64::from(before.locked_mass)
            .checked_add(u64::from(amount))
            .map(AlphaBalance::from)
            .ok_or(Error::<T>::InsufficientStakeForLock)?;
        ensure!(
            new_locked_mass >= AlphaBalance::from(LOCK_STATE_ZERO_THRESHOLD),
            Error::<T>::AmountTooLow
        );
        ensure!(
            lockable >= new_locked_mass,
            Error::<T>::InsufficientStakeForLock
        );

        let conviction_delta = if model.owner_lock {
            U64F64::saturating_from_num(u64::from(amount))
        } else {
            U64F64::saturating_from_num(0)
        };
        model.set_individual_lock(LockState {
            locked_mass: new_locked_mass,
            conviction: before.conviction.saturating_add(conviction_delta),
            last_update: now,
        });
        model.add_to_aggregate(&LockState {
            locked_mass: amount,
            conviction: conviction_delta,
            last_update: now,
        });
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
        T::Lending::on_lock_change(coldkey, netuid, hotkey);

        Self::deposit_event(Event::StakeLocked {
            coldkey: coldkey.clone(),
            hotkey: hotkey.clone(),
            netuid,
            amount,
        });

        Ok(())
    }

    /// Rolls the lock forward to now and persists it if the locked mass is zero. This is used when we want to
    /// update the lock when a user stakes or unstakes.
    pub fn cleanup_lock_if_zero(coldkey: &T::AccountId, netuid: NetUid) {
        let now = Self::get_current_block_as_u64();

        // Cleanup locks for the specific coldkey and hotkey
        let side_hotkey = T::Lending::buy_long_lock_hotkey(coldkey, netuid);
        if let Some((hotkey, mut model)) = Self::read_conviction_model(coldkey, netuid, now) {
            model.roll_forward(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());
            Self::save_conviction_model(coldkey, netuid, &hotkey, model);
            T::Lending::on_lock_change(coldkey, netuid, &hotkey);
        }
        if let Some(hotkey) =
            side_hotkey.filter(|hotkey| !Lock::<T>::contains_key((coldkey, netuid, hotkey)))
        {
            T::Lending::on_lock_change(coldkey, netuid, &hotkey);
        }
    }

    /// Advance the conviction state of one exact source hotkey without selecting another
    /// hotkey's lock. A buying long keeps its source lock while its collateral is off-stake.
    pub fn cleanup_lock_for_hotkey(coldkey: &T::AccountId, netuid: NetUid, hotkey: &T::AccountId) {
        let now = Self::get_current_block_as_u64();
        let mut model = Self::read_conviction_model_for_hotkey(coldkey, netuid, hotkey, now);
        model.roll_forward(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
        T::Lending::on_lock_change(coldkey, netuid, hotkey);
    }

    /// Update the total lock for a hotkey on a subnet or create one if
    /// it doesn't exist.
    ///
    /// Roll the existing hotkey lock forward to now, then add the
    /// latest conviction and locked mass.
    pub fn upsert_aggregate_lock(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
    ) {
        let now = Self::get_current_block_as_u64();
        Self::add_aggregate_lock(
            coldkey,
            hotkey,
            netuid,
            LockState {
                locked_mass: amount,
                conviction: U64F64::saturating_from_num(0),
                last_update: now,
            },
        );
    }

    /// Merges an already-existing lock state into the aggregate lock bucket.
    ///
    /// This is used when lock state moves between keys, such as lock moves, stake
    /// transfers, or coldkey swaps. Unlike `upsert_aggregate_lock`, this preserves
    /// both locked mass and conviction from the moved lock because that conviction
    /// was already earned before the aggregate bucket changed.
    ///
    /// The lock is merged into the destination hotkey's perpetual or decaying bucket.
    pub(crate) fn add_aggregate_lock(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        added: LockState,
    ) {
        let now = Self::get_current_block_as_u64();
        let mut model = Self::read_conviction_model_for_hotkey(coldkey, netuid, hotkey, now);
        model.roll_forward_aggregate(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());
        model.add_to_aggregate(&added);
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
    }

    pub(crate) fn add_aggregate_lock_with_policy(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        added: LockState,
        perpetual: Option<bool>,
    ) {
        let now = Self::get_current_block_as_u64();
        let mut model = ConvictionModel::new(
            Self::is_subnet_owner_hotkey(netuid, hotkey),
            perpetual.unwrap_or_else(|| Self::is_perpetual_lock(coldkey, netuid)),
            Lock::<T>::get((coldkey, netuid, hotkey)).unwrap_or_else(|| Self::empty_lock(now)),
            HotkeyLock::<T>::get(netuid, hotkey).unwrap_or_else(|| Self::empty_lock(now)),
            DecayingHotkeyLock::<T>::get(netuid, hotkey).unwrap_or_else(|| Self::empty_lock(now)),
        );
        model.roll_forward_aggregate(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());
        model.add_to_aggregate(&added);
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
    }

    /// Merge a returned buy-long contribution into its original individual lock. It was
    /// kept in the aggregate while off-stake, so this must not add a second aggregate share.
    pub fn lending_merge_returned_buy_long_lock(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        collateral_lock: LockState,
    ) {
        let now = Self::get_current_block_as_u64();
        let mut model = Self::read_conviction_model_for_hotkey(coldkey, netuid, hotkey, now);
        model.roll_forward(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());
        model.merge_individual_lock(&collateral_lock);
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
    }

    pub(crate) fn roll_lending_lock(
        lock: LockState,
        now: u64,
        unlock_rate: u64,
        maturity_rate: u64,
        owner_lock: bool,
        perpetual_lock: bool,
    ) -> LockState {
        ConvictionModel::roll_forward_lock(
            lock,
            now,
            unlock_rate,
            maturity_rate,
            owner_lock,
            perpetual_lock,
        )
        .0
    }

    /// Reduces locked mass and conviction from exactly one aggregate bucket.
    fn reduce_aggregate_lock(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
        conviction: U64F64,
    ) {
        Self::reduce_aggregate_lock_with_owner_status(
            coldkey,
            hotkey,
            netuid,
            amount,
            conviction,
            Self::is_subnet_owner_hotkey(netuid, hotkey),
        );
    }

    fn reduce_aggregate_lock_with_owner_status(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
        conviction: U64F64,
        owner_lock: bool,
    ) {
        let now = Self::get_current_block_as_u64();
        let mut model = Self::read_conviction_model_for_hotkey_with_owner_status(
            coldkey, netuid, hotkey, now, owner_lock,
        );
        model.roll_forward_aggregate(now, UnlockRate::<T>::get(), MaturityRate::<T>::get());
        model.reduce_aggregate(amount, conviction);
        Self::save_conviction_model(coldkey, netuid, hotkey, model);
    }

    /// Returns the total conviction for a hotkey on a subnet,
    /// summed over all coldkeys that have locked to this hotkey.
    pub fn hotkey_conviction(hotkey: &T::AccountId, netuid: NetUid) -> U64F64 {
        let now = Self::get_current_block_as_u64();
        let unlock_rate = UnlockRate::<T>::get();
        let maturity_rate = MaturityRate::<T>::get();
        let owner_lock = Self::is_subnet_owner_hotkey(netuid, hotkey);
        let perpetual_conviction = HotkeyLock::<T>::get(netuid, hotkey)
            .map(|lock| {
                ConvictionModel::roll_forward_lock(
                    lock,
                    now,
                    unlock_rate,
                    maturity_rate,
                    owner_lock,
                    true,
                )
                .0
                .conviction
            })
            .unwrap_or_else(|| U64F64::saturating_from_num(0));
        let decaying_conviction = DecayingHotkeyLock::<T>::get(netuid, hotkey)
            .map(|lock| {
                ConvictionModel::roll_forward_lock(
                    lock,
                    now,
                    unlock_rate,
                    maturity_rate,
                    owner_lock,
                    false,
                )
                .0
                .conviction
            })
            .unwrap_or_else(|| U64F64::saturating_from_num(0));
        perpetual_conviction.saturating_add(decaying_conviction)
    }

    /// Returns total rolled aggregate conviction across all hotkey locks on a subnet.
    pub fn get_total_conviction(netuid: NetUid) -> U64F64 {
        let now = Self::get_current_block_as_u64();
        let unlock_rate = UnlockRate::<T>::get();
        let maturity_rate = MaturityRate::<T>::get();
        let owner_hotkey = SubnetOwnerHotkey::<T>::get(netuid);
        let hotkey_conviction = HotkeyLock::<T>::iter_prefix(netuid)
            .map(|(hotkey, lock)| {
                ConvictionModel::roll_forward_lock(
                    lock,
                    now,
                    unlock_rate,
                    maturity_rate,
                    hotkey == owner_hotkey,
                    true,
                )
                .0
                .conviction
            })
            .fold(U64F64::saturating_from_num(0), |acc, conviction| {
                acc.saturating_add(conviction)
            });
        let decaying_hotkey_conviction = DecayingHotkeyLock::<T>::iter_prefix(netuid)
            .map(|(hotkey, lock)| {
                ConvictionModel::roll_forward_lock(
                    lock,
                    now,
                    unlock_rate,
                    maturity_rate,
                    hotkey == owner_hotkey,
                    false,
                )
                .0
                .conviction
            })
            .fold(U64F64::saturating_from_num(0), |acc, conviction| {
                acc.saturating_add(conviction)
            });

        hotkey_conviction.saturating_add(decaying_hotkey_conviction)
    }

    /// Finds the hotkey with the highest conviction on a given subnet.
    pub fn subnet_king(netuid: NetUid) -> Option<T::AccountId> {
        Self::subnet_king_with_conviction(netuid).map(|(hotkey, _)| hotkey)
    }

    /// The conviction leader on a subnet together with its rolled aggregate
    /// conviction. Selection and takeover admission share this one computation
    /// so the gate can never disagree with the winner it examined.
    pub(crate) fn subnet_king_with_conviction(netuid: NetUid) -> Option<(T::AccountId, U64F64)> {
        let now = Self::get_current_block_as_u64();
        let unlock_rate = UnlockRate::<T>::get();
        let maturity_rate = MaturityRate::<T>::get();
        let owner_hotkey = SubnetOwnerHotkey::<T>::get(netuid);
        let mut scores: BTreeMap<T::AccountId, U64F64> = BTreeMap::new();

        HotkeyLock::<T>::iter_prefix(netuid).for_each(|(hotkey, lock)| {
            let rolled = ConvictionModel::roll_forward_lock(
                lock,
                now,
                unlock_rate,
                maturity_rate,
                hotkey == owner_hotkey,
                true,
            );
            let entry = scores
                .entry(hotkey)
                .or_insert_with(|| U64F64::saturating_from_num(0));
            *entry = entry.saturating_add(rolled.0.conviction);
        });
        DecayingHotkeyLock::<T>::iter_prefix(netuid).for_each(|(hotkey, lock)| {
            let rolled = ConvictionModel::roll_forward_lock(
                lock,
                now,
                unlock_rate,
                maturity_rate,
                hotkey == owner_hotkey,
                false,
            );
            let entry = scores
                .entry(hotkey)
                .or_insert_with(|| U64F64::saturating_from_num(0));
            *entry = entry.saturating_add(rolled.0.conviction);
        });

        scores
            .into_iter()
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(core::cmp::Ordering::Equal))
    }

    /// Small constant ceiling for opportunistic eager rolling of `old_hotkey` lockers during
    /// `set_subnet_owner_hotkey`. Above this threshold the handover NEVER rejects — it rolls
    /// only the two hotkey aggregates in O(1) and relies on `LastOwnerHotkeyLostBlock` for
    /// lazy individual settlement.
    const MAX_EAGER_OWNER_LOCKER_ROLLS: usize = 8;

    /// O(1) storage-free weight bound for owner-hotkey lock policy transitions in
    /// `set_subnet_owner_hotkey`. Covers at most `MAX_EAGER_OWNER_LOCKER_ROLLS` opportunistic
    /// individual rolls plus the two aggregates on the outgoing and incoming hotkeys.
    pub fn set_sn_owner_hotkey_locks_weight_bound() -> frame_support::weights::Weight {
        let per_locker = Self::lending_lock_change_weight()
            .saturating_add(T::DbWeight::get().reads_writes(5, 2));
        per_locker
            .saturating_mul(Self::MAX_EAGER_OWNER_LOCKER_ROLLS as u64)
            .saturating_add(T::DbWeight::get().reads_writes(
                (Self::MAX_EAGER_OWNER_LOCKER_ROLLS as u64).saturating_add(9),
                7,
            ))
    }

    /// O(1) owner-hotkey policy transition: when `old_hotkey` has at most
    /// `MAX_EAGER_OWNER_LOCKER_ROLLS` lockers, eagerly rolls them (cleaning any dust locks
    /// immediately); otherwise skips individual iteration and relies on
    /// `LastOwnerHotkeyLostBlock(netuid, old_hotkey) = now` for lazy individual settlement.
    /// Always rolls the perpetual and decaying aggregates on `old_hotkey` and `new_hotkey`
    /// and never rejects on locker count.
    pub(crate) fn roll_forward_subnet_owner_aggregates(
        netuid: NetUid,
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
    ) -> frame_support::weights::Weight {
        let now = Self::get_current_block_as_u64();
        let unlock_rate = UnlockRate::<T>::get();
        let maturity_rate = MaturityRate::<T>::get();
        let mut weight = T::DbWeight::get().reads(4);

        let old_lockers: Vec<T::AccountId> =
            LockingColdkeys::<T>::iter_key_prefix((netuid, old_hotkey))
                .take(Self::MAX_EAGER_OWNER_LOCKER_ROLLS.saturating_add(1))
                .collect();
        weight.saturating_accrue(T::DbWeight::get().reads(old_lockers.len() as u64));
        if old_lockers.len() <= Self::MAX_EAGER_OWNER_LOCKER_ROLLS {
            let per_locker = Self::lending_lock_change_weight()
                .saturating_add(T::DbWeight::get().reads_writes(5, 2));
            for coldkey in &old_lockers {
                T::Lending::on_source_lock_policy_change(coldkey, netuid, old_hotkey, true);
                let mut model =
                    Self::read_conviction_model_for_hotkey(coldkey, netuid, old_hotkey, now);
                model.roll_forward(now, unlock_rate, maturity_rate);
                Self::save_conviction_model(coldkey, netuid, old_hotkey, model);
            }
            weight.saturating_accrue(per_locker.saturating_mul(old_lockers.len() as u64));
        }

        if let Some(lock) = HotkeyLock::<T>::get(netuid, old_hotkey) {
            Self::insert_hotkey_lock_state(
                netuid,
                old_hotkey,
                ConvictionModel::roll_forward_lock(
                    lock,
                    now,
                    unlock_rate,
                    maturity_rate,
                    true,
                    true,
                )
                .0,
            );
            weight.saturating_accrue(T::DbWeight::get().writes(1));
        }
        if let Some(lock) = DecayingHotkeyLock::<T>::get(netuid, old_hotkey) {
            Self::insert_decaying_hotkey_lock_state(
                netuid,
                old_hotkey,
                ConvictionModel::roll_forward_lock(
                    lock,
                    now,
                    unlock_rate,
                    maturity_rate,
                    true,
                    false,
                )
                .0,
            );
            weight.saturating_accrue(T::DbWeight::get().writes(1));
        }

        if new_hotkey != old_hotkey {
            LastOwnerHotkeyLostBlock::<T>::insert(netuid, old_hotkey, now);
            weight.saturating_accrue(T::DbWeight::get().reads_writes(2, 1));
            if let Some(lock) = HotkeyLock::<T>::get(netuid, new_hotkey) {
                Self::insert_hotkey_lock_state(
                    netuid,
                    new_hotkey,
                    ConvictionModel::roll_forward_lock(
                        lock,
                        now,
                        unlock_rate,
                        maturity_rate,
                        true,
                        true,
                    )
                    .0,
                );
                weight.saturating_accrue(T::DbWeight::get().writes(1));
            }
            if let Some(lock) = DecayingHotkeyLock::<T>::get(netuid, new_hotkey) {
                Self::insert_decaying_hotkey_lock_state(
                    netuid,
                    new_hotkey,
                    ConvictionModel::roll_forward_lock(
                        lock,
                        now,
                        unlock_rate,
                        maturity_rate,
                        true,
                        false,
                    )
                    .0,
                );
                weight.saturating_accrue(T::DbWeight::get().writes(1));
            }
        }

        weight
    }

    /// Reassigns subnet ownership to the current lock-conviction leader when the subnet
    /// is mature enough and that leader has accumulated enough conviction on its own.
    ///
    /// Ownership can change only after the subnet is at least [`ONE_YEAR`] old and the
    /// hotkey with the highest rolled aggregate conviction holds more than 18% of
    /// `SubnetAlphaOut - SubnetProtocolAlpha - AlphaBurned` in conviction *by itself*.
    /// If those gates pass, that hotkey becomes the subnet owner hotkey and its owning
    /// coldkey becomes the subnet owner coldkey. The new owner hotkey's conviction is
    /// then progressed to its current locked mass so the new owner starts with full
    /// owner conviction.
    ///
    /// The threshold deliberately measures the winning hotkey alone rather than the
    /// subnet-wide total. Admission is decided on one hotkey's conviction and the winner
    /// is decided on the maximum, so gating on the sum let every unrelated locker (the
    /// incumbent owner included) supply a challenger's quorum. Gating on the winner's own
    /// conviction closes that path. Coalitions are unaffected: backers lock to the
    /// challenger's hotkey, so their conviction lands in that hotkey's aggregate.
    pub fn change_subnet_owner_if_needed(netuid: NetUid) {
        let _ = Self::change_subnet_owner_if_needed_weighing(netuid);
    }

    /// Reassigns subnet ownership to the current lock-conviction leader if eligible,
    /// returning any extra `LockingColdkeys` / lending weight consumed by the hand-over.
    pub(crate) fn change_subnet_owner_if_needed_weighing(
        netuid: NetUid,
    ) -> frame_support::weights::Weight {
        // Protocol-owned and burned alpha cannot support a challenger, so exclude both
        // from the ownership threshold. Saturation keeps inconsistent accounting from
        // wrapping the threshold to a very large value.
        let eligible_alpha = SubnetAlphaOut::<T>::get(netuid)
            .saturating_sub(SubnetProtocolAlpha::<T>::get(netuid))
            .saturating_sub(T::AlphaAssets::alpha_burned(netuid));
        if eligible_alpha.is_zero() {
            return Weight::zero();
        }

        // Ownership can only be reassigned after the subnet has aged for one year.
        let now = Self::get_current_block_as_u64();
        let registered_at = NetworkRegisteredAt::<T>::get(netuid);
        if now < registered_at.saturating_add(ONE_YEAR) {
            return Weight::zero();
        }

        // Pick the hotkey with the highest rolled aggregate conviction, keeping the
        // score that selection already computed.
        let Some((king_hotkey, king_conviction)) = Self::subnet_king_with_conviction(netuid) else {
            return Weight::zero();
        };

        // Require that hotkey's own rolled aggregate conviction to be more than 18% of
        // eligible alpha: `conviction * 100 > eligible_alpha * 18`, cross-multiplied in
        // 256-bit integers over the raw U64F64 bits so neither side can saturate (a
        // U64F64 product saturates near u64::MAX and would reject valid high-range
        // takeovers as MAX <= MAX). The winner alone must clear the bar, not the
        // subnet-wide sum. Widths: conviction bits < 2^128 so the left side is below
        // 2^135, and the right side is below 2^64 * 18 * 2^64 < 2^133 — the saturating
        // ops can never actually saturate at U256 width; they only satisfy the
        // arithmetic-side-effects lint.
        let one = sp_core::U256::from(U64F64::saturating_from_num(1u64).to_bits());
        let lhs = sp_core::U256::from(king_conviction.to_bits())
            .saturating_mul(sp_core::U256::from(100u64));
        let rhs = sp_core::U256::from(u64::from(eligible_alpha))
            .saturating_mul(sp_core::U256::from(18u64))
            .saturating_mul(one);
        if lhs <= rhs {
            return Weight::zero();
        }

        // The king hotkey must resolve to a real coldkey owner.
        let new_owner_coldkey = Self::get_owning_coldkey_for_hotkey(&king_hotkey);
        if new_owner_coldkey == DefaultAccount::<T>::get() {
            return Weight::zero();
        }

        // If the winning hotkey already belongs to the current owner, nothing changes.
        let current_owner_coldkey = SubnetOwner::<T>::get(netuid);
        if new_owner_coldkey == current_owner_coldkey {
            return Weight::zero();
        }

        // System hotkeys may only take over a subnet they actively lease; unrelated,
        // expired, or terminated protocol hotkeys are rejected.
        let mut lease_check_weight = Weight::zero();
        if Self::is_system_account(&king_hotkey) {
            lease_check_weight = T::DbWeight::get().reads(4);
            let now_block = frame_system::Pallet::<T>::block_number();
            let active_lease = crate::SubnetUidToLeaseId::<T>::get(netuid)
                .and_then(|lease_id| {
                    crate::SubnetLeases::<T>::get(lease_id).map(|lease| (lease_id, lease))
                })
                .is_some_and(|(lease_id, lease)| {
                    lease.coldkey == new_owner_coldkey
                        && lease.hotkey == king_hotkey
                        && !Self::lease_has_terminated(lease_id, &lease)
                        && lease.end_block.is_none_or(|end| now_block < end)
                });
            if !active_lease {
                return lease_check_weight;
            }
        }

        // Wrap neuron registration + owner handover transactionally so a failed handover
        // can never leak neuron evictions or return zero weight after doing work.
        frame_support::storage::with_transaction(|| {
            let res: Result<Weight, sp_runtime::DispatchError> = (|| {
                // Register new owner as a neuron if not yet registered.
                if Self::get_uid_for_net_and_hotkey(netuid, &king_hotkey).is_err() {
                    Self::register_neuron(netuid, &king_hotkey)?;
                }

                // Reassign subnet owner coldkey before owner hotkey so protocol-owned
                // hotkeys (e.g. lease keys) pass the owner-binding guard.
                SubnetOwner::<T>::insert(netuid, new_owner_coldkey.clone());
                let locks_weight = Self::set_subnet_owner_hotkey_weighing(netuid, &king_hotkey)?;
                Self::deposit_event(Event::SubnetOwnerChanged {
                    netuid,
                    old_coldkey: current_owner_coldkey.clone(),
                    new_coldkey: new_owner_coldkey.clone(),
                });
                Ok(locks_weight)
            })();
            match res {
                Ok(w) => frame_support::storage::TransactionOutcome::Commit(Ok(w)),
                Err(e) => frame_support::storage::TransactionOutcome::Rollback(Err(e)),
            }
        })
        .unwrap_or_else(|_| T::DbWeight::get().reads(10))
        .saturating_add(lease_check_weight)
    }

    /// Ensure the coldkey does not have a blocking lock on any subnet.
    ///
    /// Read-only. A lock blocks when rolled state is not fully exhausted
    /// ([`LockState::is_zero`]): either locked mass or residual conviction above
    /// the dust threshold. Zero-mass / conviction-only rows therefore reject
    /// coldkey-swap admission until a merge can preserve conviction safely —
    /// announce validation must not mutate another account's locks.
    pub fn ensure_no_active_locks(coldkey: &T::AccountId) -> Result<(), Error<T>> {
        Self::ensure_no_active_locks_with_limit(coldkey, u32::MAX).map(|_| ())
    }

    /// Coldkey-swap admission: same as [`Self::ensure_no_active_locks`], but stops after
    /// `limit` lock rows so announce/execute prechecks stay inside their weight envelope.
    /// Exceeding the limit without finding a blocking lock fails as `ColdkeySwapTooHeavy`.
    ///
    /// On success returns the number of lock rows scanned (for weight accounting).
    pub fn ensure_no_active_locks_for_swap(coldkey: &T::AccountId) -> Result<u32, Error<T>> {
        // Pass the declared cap (not cap+1): `ensure_no_active_locks_with_limit`
        // rejects when `scanned > limit`, so `MAX` admits at most
        // `MAX_COLDKEY_SWAP_DEST_LOCKS` rows and the first excess row fails
        // closed inside the declared weight (Auditor fid:9792420a).
        Self::ensure_no_active_locks_with_limit(coldkey, crate::MAX_COLDKEY_SWAP_DEST_LOCKS)
    }

    fn coldkey_swap_dissolving_subnets() -> BTreeSet<NetUid> {
        DissolveCleanupQueue::<T>::get().into_iter().collect()
    }

    fn ensure_no_active_locks_with_limit(
        coldkey: &T::AccountId,
        limit: u32,
    ) -> Result<u32, Error<T>> {
        let now = Self::get_current_block_as_u64();
        let unlock_rate = UnlockRate::<T>::get();
        let maturity_rate = MaturityRate::<T>::get();
        let mut scanned = 0u32;

        for ((netuid, hotkey), lock) in Lock::<T>::iter_prefix((coldkey,)) {
            scanned = scanned.saturating_add(1);
            if scanned > limit {
                return Err(Error::<T>::ColdkeySwapTooHeavy);
            }
            let rolled = Self::roll_forward_lock_for_hotkey(
                netuid,
                &hotkey,
                lock,
                now,
                unlock_rate,
                maturity_rate,
                Self::is_subnet_owner_hotkey(netuid, &hotkey),
                Self::is_perpetual_lock(coldkey, netuid),
            );
            // Reject residual conviction as well as locked mass. Announce
            // admission is unauthenticated w.r.t. the destination, so it must
            // stay read-only and must not treat conviction-only rows as clear.
            if !rolled.0.is_zero() {
                return Err(Error::<T>::ActiveLockExists);
            }
        }

        Ok(scanned)
    }

    /// Remove fully exhausted (`is_zero`) destination lock rows after admission.
    ///
    /// Only safe to call once [`Self::ensure_no_active_locks`] has passed: any
    /// remaining row is dust and cannot back subnet-king conviction. Purging
    /// prevents a later insert from leaving two Lock rows on the same subnet
    /// (`read_conviction_model` only sees the first). Never call this from
    /// unauthenticated announce validation.
    fn purge_exhausted_locks_for_swap(coldkey: &T::AccountId) {
        let now = Self::get_current_block_as_u64();
        let unlock_rate = UnlockRate::<T>::get();
        let maturity_rate = MaturityRate::<T>::get();
        let mut to_purge: Vec<(NetUid, T::AccountId, LockState)> = Vec::new();

        for ((netuid, hotkey), lock) in Lock::<T>::iter_prefix((coldkey,)) {
            let rolled = Self::roll_forward_lock_for_hotkey(
                netuid,
                &hotkey,
                lock,
                now,
                unlock_rate,
                maturity_rate,
                Self::is_subnet_owner_hotkey(netuid, &hotkey),
                Self::is_perpetual_lock(coldkey, netuid),
            )
            .0;
            if rolled.is_zero() {
                to_purge.push((netuid, hotkey, rolled));
            }
        }

        for (netuid, hotkey, rolled) in to_purge {
            Lock::<T>::remove((coldkey.clone(), netuid, hotkey.clone()));
            Self::maybe_remove_locking_coldkey(&hotkey, netuid, coldkey);
            Self::reduce_aggregate_lock(
                coldkey,
                &hotkey,
                netuid,
                rolled.locked_mass,
                rolled.conviction,
            );
        }
    }

    /// Transfers locks between coldkeys, except on subnets undergoing dissolution, when a
    /// user swaps their coldkey and we want to preserve their locks.
    ///
    /// The hotkey and netuid remain the same, only the coldkey changes.
    /// Dissolving subnet rows remain in place for their resumable cleanup.
    ///
    /// The new coldkey must have no active locks, so we can transfer the locks
    /// "as is" without rolling them forward and the
    /// HotkeyLock map does not change (because it only contains totals, not individual coldkey locks).
    pub(crate) fn migrate_coldkey_locks(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
        import_source_policies: bool,
        retain_active_lock_terms: bool,
        reject_conflicting_lock_modes: bool,
    ) -> Result<BTreeMap<NetUid, (bool, bool)>, DispatchError> {
        // Reject residual mass/conviction on the destination before purging fully
        // exhausted rows, including callers that use this migration helper directly.
        Self::ensure_no_active_locks(new_coldkey)?;
        Self::purge_exhausted_locks_for_swap(new_coldkey);

        let mut locks_to_transfer: Vec<(NetUid, T::AccountId, LockState)> = Vec::new();
        let now = Self::get_current_block_as_u64();
        let unlock_rate = UnlockRate::<T>::get();
        let maturity_rate = MaturityRate::<T>::get();
        let decaying_locks_to_transfer: Vec<(NetUid, bool)> =
            DecayingLock::<T>::iter_prefix(old_coldkey).collect();
        let source_policies: BTreeMap<NetUid, bool> = decaying_locks_to_transfer
            .iter()
            .map(|(netuid, decaying)| (*netuid, !*decaying))
            .collect();
        let dissolving_netuids = Self::coldkey_swap_dissolving_subnets();
        let mut migrated_policies = BTreeMap::new();
        let mut retained_lock_terms = BTreeSet::new();
        for netuid in T::Lending::buy_long_lock_netuids(old_coldkey) {
            if dissolving_netuids.contains(&netuid) {
                continue;
            }
            let source_perpetual = source_policies.get(&netuid).copied().unwrap_or(false);
            let destination_perpetual =
                DecayingLock::<T>::get(new_coldkey, netuid).map(|decays| !decays);
            let active = T::Lending::buy_long_lock_hotkey(old_coldkey, netuid)
                .map(|hotkey| {
                    let rolled = T::Lending::rolled_buy_long_lock(old_coldkey, netuid, &hotkey);
                    !rolled.is_zero()
                })
                .unwrap_or(false);
            if active {
                ensure!(
                    !reject_conflicting_lock_modes
                        || destination_perpetual
                            .is_none_or(|perpetual| perpetual == source_perpetual),
                    Error::<T>::AccountRejectsLockedAlpha
                );
                if retain_active_lock_terms {
                    retained_lock_terms.insert(netuid);
                }
            }
            let dest_perpetual = destination_perpetual.unwrap_or(
                (import_source_policies || retained_lock_terms.contains(&netuid))
                    && source_perpetual,
            );
            migrated_policies.insert(netuid, (source_perpetual, dest_perpetual));
        }

        // Gather locks for old coldkey
        for ((netuid, hotkey), lock) in Lock::<T>::iter_prefix((old_coldkey,)) {
            // Dissolution owns these rows; its aggregate cleanup may already have run.
            // Moving them would recreate conviction after that cleanup phase.
            if dissolving_netuids.contains(&netuid) {
                continue;
            }
            locks_to_transfer.push((netuid, hotkey, lock));
        }

        let mut rolled_locks_to_transfer: Vec<(NetUid, T::AccountId, LockState, bool)> = Vec::new();
        for (netuid, hotkey, lock) in locks_to_transfer {
            // Roll the historical interval under the SOURCE policy so a merge into a
            // destination with a different DecayingLock flag cannot re-inflate already
            // decayed mass / conviction (or under-subtract the source aggregate).
            let source_perpetual = source_policies.get(&netuid).copied().unwrap_or(false);
            let (old_lock, _) = Self::roll_forward_lock_for_hotkey(
                netuid,
                &hotkey,
                lock,
                now,
                unlock_rate,
                maturity_rate,
                Self::is_subnet_owner_hotkey(netuid, &hotkey),
                source_perpetual,
            );
            // Admission treats sub-threshold rows as zero and `insert_lock_state`
            // drops them, so only real locks can conflict with the destination's mode.
            let destination_perpetual =
                DecayingLock::<T>::get(new_coldkey, netuid).map(|decays| !decays);
            if !old_lock.is_zero() {
                ensure!(
                    !reject_conflicting_lock_modes
                        || destination_perpetual
                            .is_none_or(|perpetual| perpetual == source_perpetual),
                    Error::<T>::AccountRejectsLockedAlpha
                );
                if retain_active_lock_terms {
                    retained_lock_terms.insert(netuid);
                }
            }
            // Destination policy applies only prospectively after the hand-off.
            let dest_perpetual = destination_perpetual.unwrap_or(
                (import_source_policies || retained_lock_terms.contains(&netuid))
                    && source_perpetual,
            );
            rolled_locks_to_transfer.push((netuid, hotkey, old_lock, dest_perpetual));
            migrated_policies.insert(netuid, (source_perpetual, dest_perpetual));
        }

        // Remove old locks and reduce old aggregate buckets before moving the
        // perpetual-lock flags; aggregate selection depends on the old flag.
        for (netuid, hotkey, old_lock, _) in rolled_locks_to_transfer.iter() {
            Lock::<T>::remove((old_coldkey.clone(), *netuid, hotkey.clone()));
            Self::maybe_remove_locking_coldkey(hotkey, *netuid, old_coldkey);
            Self::reduce_aggregate_lock(
                old_coldkey,
                hotkey,
                *netuid,
                old_lock.locked_mass,
                old_lock.conviction,
            );
        }

        // On merge, an absent destination row still means decaying.
        for (netuid, _) in decaying_locks_to_transfer {
            if dissolving_netuids.contains(&netuid) {
                continue;
            }
            let Some(decaying) = DecayingLock::<T>::take(old_coldkey, netuid) else {
                continue;
            };
            let source_perpetual = !decaying;
            let imported = (import_source_policies || retained_lock_terms.contains(&netuid))
                && !DecayingLock::<T>::contains_key(new_coldkey, netuid);
            if imported {
                DecayingLock::<T>::insert(new_coldkey, netuid, decaying);
            }
            migrated_policies.entry(netuid).or_insert((
                source_perpetual,
                DecayingLock::<T>::get(new_coldkey, netuid)
                    .map_or(source_perpetual && imported, |decaying| !decaying),
            ));
        }

        // AccountFlags are restored by the caller (dest wins on merge; source
        // follows on rename onto a fresh key). Do not overwrite the destination
        // here — only clear the source after locks move.
        AccountFlags::<T>::remove(old_coldkey);

        // Insert locks for the new coldkey and add to the destination aggregate
        // buckets. Aggregate selection uses the destination's DecayingLock.
        for (netuid, hotkey, old_lock, perpetual_lock) in rolled_locks_to_transfer {
            let new_lock = ConvictionModel::roll_forward_lock(
                old_lock.clone(),
                now,
                unlock_rate,
                maturity_rate,
                Self::is_subnet_owner_hotkey(netuid, &hotkey),
                perpetual_lock,
            )
            .0;
            Self::insert_lock_state(new_coldkey, netuid, &hotkey, new_lock.clone());
            if T::Lending::buy_long_uses_hotkey(old_coldkey, netuid, &hotkey) {
                Self::add_locking_coldkey(&hotkey, netuid, new_coldkey);
            }
            Self::add_aggregate_lock(new_coldkey, &hotkey, netuid, new_lock);
        }

        // The caller re-keys lending's side-table rows after this main-lock migration,
        // then passes these source/destination snapshots to its one reconciliation.
        Ok(migrated_policies)
    }

    #[cfg(test)]
    pub(crate) fn swap_coldkey_locks(
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> DispatchResult {
        Self::migrate_coldkey_locks(old_coldkey, new_coldkey, true, false, false).map(|_| ())
    }

    /// Swap all locks made to the old_hotkey to new_hotkey on all netuids
    ///
    /// There is no need to roll the locks, they can be just copied "as is":
    /// The lock relation between coldkeys and hotkey is 1:1, so if old hotkey has a
    /// coldkey locking to it, then the same coldkey cannot lock to the new hotkey.
    /// And in reverse: If a coldkey is locking to the new hotkey, it will not appear
    /// in the transfer list because it does not lock to the old hotkey.
    ///
    /// Conviction is not reset because the hotkey ownership does not change, it's still
    /// the same hotkey owner who will own the new hotkey.
    pub fn swap_hotkey_locks(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
    ) -> (u64, u64, Weight) {
        Self::swap_hotkey_locks_with_keep_stake(old_hotkey, new_hotkey, false)
    }

    pub fn swap_hotkey_locks_with_keep_stake(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        keep_stake: bool,
    ) -> (u64, u64, Weight) {
        Self::swap_hotkey_locks_except_with_keep_stake(
            old_hotkey,
            new_hotkey,
            &BTreeSet::new(),
            keep_stake,
        )
    }

    pub fn swap_hotkey_locks_except_with_keep_stake(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        retained: &BTreeSet<T::AccountId>,
        keep_stake: bool,
    ) -> (u64, u64, Weight) {
        Self::swap_hotkey_locks_for_netuids(
            old_hotkey,
            new_hotkey,
            Self::get_all_subnet_netuids(),
            retained,
            keep_stake,
        )
    }

    /// Swap locks made to the old_hotkey to new_hotkey on one netuid.
    pub fn swap_hotkey_locks_on_subnet(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> (u64, u64, Weight) {
        Self::swap_hotkey_locks_on_subnet_except(old_hotkey, new_hotkey, netuid, &BTreeSet::new())
    }

    pub fn swap_hotkey_locks_on_subnet_except(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: NetUid,
        retained: &BTreeSet<T::AccountId>,
    ) -> (u64, u64, Weight) {
        Self::swap_hotkey_locks_on_subnet_except_with_keep_stake(
            old_hotkey, new_hotkey, netuid, retained, false,
        )
    }

    pub fn swap_hotkey_locks_on_subnet_except_with_keep_stake(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuid: NetUid,
        retained: &BTreeSet<T::AccountId>,
        keep_stake: bool,
    ) -> (u64, u64, Weight) {
        Self::swap_hotkey_locks_for_netuids(
            old_hotkey,
            new_hotkey,
            vec![netuid],
            retained,
            keep_stake,
        )
    }

    fn swap_hotkey_locks_for_netuids(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        netuids: Vec<NetUid>,
        retained: &BTreeSet<T::AccountId>,
        keep_stake: bool,
    ) -> (u64, u64, Weight) {
        // When `keep_stake` is true, stake remains on `old_hotkey`, so ordinary locks and
        // buy-long locks must remain on `old_hotkey` as well. Skipping the `LockingColdkeys`
        // scan keeps `keep_stake = true` bounded to its lightweight weight envelope; any
        // `SubnetOwnerHotkey` handover is still handled by `set_subnet_owner_hotkey`.
        if keep_stake {
            return (0, 0, Weight::zero());
        }
        let mut locks_to_transfer: Vec<(T::AccountId, NetUid, LockState)> = Vec::new();
        let mut netuids_to_transfer: Vec<(NetUid, bool, bool)> = Vec::new();
        let mut reads: u64 = 0;
        let mut writes: u64 = 0;
        let mut lending_weight = Weight::zero();

        for netuid in netuids.iter().copied() {
            let old_is_owner_hotkey = Self::is_subnet_owner_hotkey(netuid, old_hotkey);
            let new_is_owner_hotkey = Self::is_subnet_owner_hotkey(netuid, new_hotkey);
            let has_hotkey_lock = HotkeyLock::<T>::contains_key(netuid, old_hotkey);
            let has_decaying_hotkey_lock =
                DecayingHotkeyLock::<T>::contains_key(netuid, old_hotkey);

            if old_is_owner_hotkey
                || new_is_owner_hotkey
                || has_hotkey_lock
                || has_decaying_hotkey_lock
                || LockingColdkeys::<T>::iter_key_prefix((netuid, old_hotkey))
                    .next()
                    .is_some()
            {
                netuids_to_transfer.push((
                    netuid,
                    old_is_owner_hotkey,
                    old_is_owner_hotkey || new_is_owner_hotkey,
                ));
            }
            reads = reads.saturating_add(6);
        }

        // Build a concrete transfer list from the hotkey-to-coldkey index.
        // The index can contain stale coldkeys, so only locks that still exist
        // are carried forward; missing locks are pruned from the index.
        let mut retained_locks = Vec::new();
        for (netuid, _, _) in &netuids_to_transfer {
            let coldkeys: Vec<T::AccountId> =
                LockingColdkeys::<T>::iter_key_prefix((*netuid, old_hotkey)).collect();
            for coldkey in coldkeys {
                if let Some(lock) = Lock::<T>::get((coldkey.clone(), *netuid, old_hotkey.clone())) {
                    locks_to_transfer.push((coldkey, *netuid, lock));
                } else if T::Lending::buy_long_uses_hotkey(&coldkey, *netuid, old_hotkey) {
                    if retained.contains(&coldkey) {
                        if T::Lending::buy_long_lock_hotkey(&coldkey, *netuid).as_ref()
                            == Some(old_hotkey)
                        {
                            let perpetual_lock = Self::is_perpetual_lock(&coldkey, *netuid);
                            T::Lending::on_lock_change(&coldkey, *netuid, old_hotkey);
                            let side_rolled =
                                T::Lending::rolled_buy_long_lock(&coldkey, *netuid, old_hotkey);
                            if !side_rolled.is_zero() {
                                Self::reduce_aggregate_lock(
                                    &coldkey,
                                    old_hotkey,
                                    *netuid,
                                    side_rolled.locked_mass,
                                    side_rolled.conviction,
                                );
                                retained_locks.push((*netuid, perpetual_lock, side_rolled));
                            }
                            reads = reads.saturating_add(4);
                            writes = writes.saturating_add(2);
                        }
                    } else {
                        // All conviction-backed collateral is in the lending side table. Its
                        // position and aggregate contribution follow the hotkey independently.
                        lending_weight
                            .saturating_accrue(T::Lending::lock_move_weight(&coldkey, *netuid));
                        T::Lending::on_lock_move(&coldkey, old_hotkey, new_hotkey, *netuid);
                        reads = reads.saturating_add(1);
                        if T::Lending::buy_long_lock_hotkey(&coldkey, *netuid).as_ref()
                            == Some(new_hotkey)
                        {
                            Self::add_locking_coldkey(new_hotkey, *netuid, &coldkey);
                            writes = writes.saturating_add(1);
                        }
                        Self::maybe_remove_locking_coldkey(old_hotkey, *netuid, &coldkey);
                        writes = writes.saturating_add(1);
                    }
                } else {
                    Self::maybe_remove_locking_coldkey(old_hotkey, *netuid, &coldkey);
                    writes = writes.saturating_add(1);
                }
                reads = reads.saturating_add(1);
            }
        }

        for (coldkey, netuid, lock) in locks_to_transfer {
            let now = Self::get_current_block_as_u64();
            let unlock_rate = UnlockRate::<T>::get();
            let maturity_rate = MaturityRate::<T>::get();
            let old_owner_lock = netuids_to_transfer
                .iter()
                .any(|(rebuild_netuid, is_owner, _)| *rebuild_netuid == netuid && *is_owner);
            let new_owner_lock = netuids_to_transfer
                .iter()
                .any(|(rebuild_netuid, _, is_owner)| *rebuild_netuid == netuid && *is_owner);
            let perpetual_lock = Self::is_perpetual_lock(&coldkey, netuid);
            let rolled = Self::roll_forward_lock_for_hotkey(
                netuid,
                old_hotkey,
                lock,
                now,
                unlock_rate,
                maturity_rate,
                old_owner_lock,
                perpetual_lock,
            )
            .0;
            let keep_on_old = retained.contains(&coldkey);
            if keep_on_old {
                Self::reduce_aggregate_lock(
                    &coldkey,
                    old_hotkey,
                    netuid,
                    rolled.locked_mass,
                    rolled.conviction,
                );
                Self::insert_lock_state(&coldkey, netuid, old_hotkey, rolled.clone());
                retained_locks.push((netuid, perpetual_lock, rolled));
                if T::Lending::buy_long_lock_hotkey(&coldkey, netuid).as_ref() == Some(old_hotkey) {
                    T::Lending::on_lock_change(&coldkey, netuid, old_hotkey);
                    let side_rolled =
                        T::Lending::rolled_buy_long_lock(&coldkey, netuid, old_hotkey);
                    if !side_rolled.is_zero() {
                        Self::reduce_aggregate_lock(
                            &coldkey,
                            old_hotkey,
                            netuid,
                            side_rolled.locked_mass,
                            side_rolled.conviction,
                        );
                        retained_locks.push((netuid, perpetual_lock, side_rolled));
                    }
                }
                reads = reads.saturating_add(8);
                writes = writes.saturating_add(3);
                continue;
            }
            let moved = ConvictionModel::roll_forward_lock(
                rolled,
                now,
                unlock_rate,
                maturity_rate,
                new_owner_lock,
                perpetual_lock,
            )
            .0;
            Lock::<T>::remove((coldkey.clone(), netuid, old_hotkey.clone()));
            Self::maybe_remove_locking_coldkey(old_hotkey, netuid, &coldkey);
            Self::insert_lock_state(&coldkey, netuid, new_hotkey, moved);
            if T::Lending::buy_long_uses_hotkey(&coldkey, netuid, old_hotkey) {
                Self::add_locking_coldkey(new_hotkey, netuid, &coldkey);
            }
            // A buy-long holder may have no individual stake row left: its
            // collateral is held by the position, while the conviction lock still
            // belongs to this hotkey. Notify lending from the lock index as well,
            // after storing the rolled destination state its side table mirrors.
            lending_weight.saturating_accrue(T::Lending::lock_move_weight(&coldkey, netuid));
            T::Lending::on_lock_move(&coldkey, old_hotkey, new_hotkey, netuid);
            reads = reads.saturating_add(4);
            writes = writes.saturating_add(5);
        }

        for (netuid, old_was_owner, new_is_owner) in netuids_to_transfer {
            let now = Self::get_current_block_as_u64();
            let unlock_rate = UnlockRate::<T>::get();
            let maturity_rate = MaturityRate::<T>::get();
            let roll = |lock, owner_lock, perpetual_lock| {
                ConvictionModel::roll_forward_lock(
                    lock,
                    now,
                    unlock_rate,
                    maturity_rate,
                    owner_lock,
                    perpetual_lock,
                )
                .0
            };

            if let Some(lock) = HotkeyLock::<T>::take(netuid, old_hotkey) {
                let moved = roll(lock, old_was_owner, true);
                let current = HotkeyLock::<T>::get(netuid, new_hotkey)
                    .map(|lock| roll(lock, new_is_owner, true))
                    .unwrap_or_else(|| Self::empty_lock(now));
                Self::insert_hotkey_lock_state(
                    netuid,
                    new_hotkey,
                    roll(
                        ConvictionModel::merge_lock(&current, &moved),
                        new_is_owner,
                        true,
                    ),
                );
            }
            if let Some(lock) = DecayingHotkeyLock::<T>::take(netuid, old_hotkey) {
                let moved = roll(lock, old_was_owner, false);
                let current = DecayingHotkeyLock::<T>::get(netuid, new_hotkey)
                    .map(|lock| roll(lock, new_is_owner, false))
                    .unwrap_or_else(|| Self::empty_lock(now));
                Self::insert_decaying_hotkey_lock_state(
                    netuid,
                    new_hotkey,
                    roll(
                        ConvictionModel::merge_lock(&current, &moved),
                        new_is_owner,
                        false,
                    ),
                );
            }
            writes = writes.saturating_add(6);
        }
        // Aggregate identity follows the validator; only the withheld individual
        // positions contribute to the old hotkey after the swap.
        for (netuid, perpetual, lock) in retained_locks {
            if perpetual {
                let merged = HotkeyLock::<T>::get(netuid, old_hotkey)
                    .map(|current| ConvictionModel::merge_lock(&current, &lock))
                    .unwrap_or(lock);
                Self::insert_hotkey_lock_state(netuid, old_hotkey, merged);
            } else {
                let merged = DecayingHotkeyLock::<T>::get(netuid, old_hotkey)
                    .map(|current| ConvictionModel::merge_lock(&current, &lock))
                    .unwrap_or(lock);
                Self::insert_decaying_hotkey_lock_state(netuid, old_hotkey, merged);
            }
            reads = reads.saturating_add(1);
            writes = writes.saturating_add(1);
        }
        (reads, writes, lending_weight)
    }

    /// Conviction is only preserved when a lock moves between hotkeys owned by
    /// the same coldkey; moving it to a differently owned hotkey forfeits it.
    /// Shared by `do_move_lock` and `transfer_lock`.
    pub fn conviction_survives_hotkey_change(
        source_hotkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
    ) -> bool {
        Self::get_owning_coldkey_for_hotkey(source_hotkey)
            == Self::get_owning_coldkey_for_hotkey(destination_hotkey)
    }

    /// Moves lock from one hotkey to another and clears conviction
    ///
    /// The lock is rolled forward to the current block before switching the
    /// associated hotkey so that the lock stays mathematically correct and
    /// preserves current decayed locked mass.
    ///
    /// The conviction is reset to zero if the destination and source hotkeys
    /// are owned by different coldkeys, otherwise it is preserved.
    pub fn do_move_lock(
        coldkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        netuid: NetUid,
    ) -> DispatchResult {
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);
        ensure!(
            Self::hotkey_account_exists(destination_hotkey),
            Error::<T>::HotKeyAccountNotExists
        );
        if !StakingHotkeys::<T>::get(coldkey).contains(destination_hotkey) {
            ensure!(
                !Self::account_rejects_staking_hotkey_growth(coldkey)
                    || Self::coldkey_owns_hotkey(coldkey, destination_hotkey),
                Error::<T>::AccountRejectsStakingHotkeyGrowth
            );
            Self::ensure_staking_hotkeys_can_grow(coldkey, destination_hotkey)?;
        }
        let now = Self::get_current_block_as_u64();

        // The entire individual contribution of an open buy-long can live in the lending
        // side table. It is still the wallet's lock and follows an explicit hotkey move.
        if let Some(origin_hotkey) = T::Lending::buy_long_lock_hotkey(coldkey, netuid)
            && !Lock::<T>::contains_key((coldkey, netuid, &origin_hotkey))
        {
            let preserve_conviction =
                Self::conviction_survives_hotkey_change(&origin_hotkey, destination_hotkey);
            let moved = T::Lending::move_side_buy_long_lock(
                coldkey,
                netuid,
                &origin_hotkey,
                destination_hotkey,
                preserve_conviction,
            );
            if origin_hotkey != *destination_hotkey || !moved {
                Self::maybe_remove_locking_coldkey(&origin_hotkey, netuid, coldkey);
            }
            if moved {
                Self::add_locking_coldkey(destination_hotkey, netuid, coldkey);
            }
            Self::deposit_event(Event::LockMoved {
                coldkey: coldkey.clone(),
                origin_hotkey,
                destination_hotkey: destination_hotkey.clone(),
                netuid,
            });
            return Ok(());
        }

        match Self::read_conviction_model(coldkey, netuid, now) {
            Some((origin_hotkey, mut model)) => {
                let unlock_rate = UnlockRate::<T>::get();
                let maturity_rate = MaturityRate::<T>::get();
                model.roll_forward(now, unlock_rate, maturity_rate);
                let mut lock = model.individual_lock().clone();
                let removed = lock.clone();

                if !Self::conviction_survives_hotkey_change(&origin_hotkey, destination_hotkey) {
                    lock.conviction = U64F64::saturating_from_num(0);
                }
                lock = ConvictionModel::roll_forward_lock(
                    lock,
                    now,
                    unlock_rate,
                    maturity_rate,
                    Self::is_subnet_owner_hotkey(netuid, destination_hotkey),
                    Self::is_perpetual_lock(coldkey, netuid),
                )
                .0;
                ensure!(
                    removed.is_zero() || removed.locked_mass.is_zero() || !lock.is_zero(),
                    Error::<T>::AmountTooLow
                );

                Lock::<T>::remove((coldkey.clone(), netuid, origin_hotkey.clone()));
                if origin_hotkey != *destination_hotkey {
                    Self::maybe_remove_locking_coldkey(&origin_hotkey, netuid, coldkey);
                }
                Self::insert_lock_state(coldkey, netuid, destination_hotkey, lock.clone());
                let preserve_conviction =
                    Self::conviction_survives_hotkey_change(&origin_hotkey, destination_hotkey);
                let side_moved = T::Lending::move_side_buy_long_lock(
                    coldkey,
                    netuid,
                    &origin_hotkey,
                    destination_hotkey,
                    preserve_conviction,
                );
                if origin_hotkey != *destination_hotkey {
                    Self::maybe_remove_locking_coldkey(&origin_hotkey, netuid, coldkey);
                }
                if side_moved {
                    Self::add_locking_coldkey(destination_hotkey, netuid, coldkey);
                }
                Self::reduce_aggregate_lock(
                    coldkey,
                    &origin_hotkey,
                    netuid,
                    removed.locked_mass,
                    removed.conviction,
                );
                Self::add_aggregate_lock(coldkey, destination_hotkey, netuid, lock);

                Self::deposit_event(Event::LockMoved {
                    coldkey: coldkey.clone(),
                    origin_hotkey,
                    destination_hotkey: destination_hotkey.clone(),
                    netuid,
                });
                Ok(())
            }
            None => Err(Error::<T>::NoExistingLock.into()),
        }
    }

    pub fn auto_lock_owner_cut(netuid: NetUid, amount: AlphaBalance) {
        let _ = Self::auto_lock_owner_cut_weighing(netuid, amount);
    }

    /// Auto-locks the subnet owner's cut when enabled, returning the lending lock-change
    /// weight consumed so `run_coinbase` / `block_step` can account for it.
    pub(crate) fn auto_lock_owner_cut_weighing(
        netuid: NetUid,
        amount: AlphaBalance,
    ) -> frame_support::weights::Weight {
        if !OwnerCutAutoLockEnabled::<T>::get(netuid) {
            return Weight::zero();
        }

        let subnet_owner_coldkey = Self::get_subnet_owner(netuid);

        // Determine the lock hotkey. If no locks exist, assign subnet owner's hotkey, otherwise
        // auto-lock to existing lock hotkey (including a buy-long-only lock).
        let lock_hotkey = if let Some((existing_hotkey, _model)) = Self::read_conviction_model(
            &subnet_owner_coldkey,
            netuid,
            Self::get_current_block_as_u64(),
        ) {
            existing_hotkey
        } else if let Some(buy_long_hotkey) =
            T::Lending::buy_long_lock_hotkey(&subnet_owner_coldkey, netuid)
        {
            buy_long_hotkey
        } else {
            SubnetOwnerHotkey::<T>::get(netuid)
        };

        // Ignore the result. It may only fail if amount is zero, which is OK to ignore because nothing
        // needs to happen in that case
        let _ = Self::lock_stake_inner(&subnet_owner_coldkey, netuid, &lock_hotkey, amount, false);
        Self::lending_lock_change_weight()
    }

    /// When locked stake is transfered, the lock should follow the stake
    ///
    /// First, this function rolls the lock forward and checks if amount is over available
    /// stake and if it is, the stake that's over the available amount on the destination
    /// coldkey is locked in the same way as the original stake: the lock follows the stake
    /// to `destination_hotkey` (which, for plain stake transfers, is the same hotkey the
    /// stake was locked to). Conviction is moved proportionally to the moved locked amount
    /// of alpha. For example, if 20% of locked alpha is moved, then also 20% of conviction
    /// is moved. If the source and destination hotkeys are owned by different coldkeys,
    /// the moved conviction is reset to zero, mirroring `do_move_lock`.
    pub fn transfer_lock(
        origin_coldkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
    ) -> DispatchResult {
        Self::transfer_lock_with_policy(
            origin_coldkey,
            destination_coldkey,
            destination_hotkey,
            netuid,
            amount,
            None,
            false,
        )
        .map(|_| ())
    }

    /// Return the pre-transfer total so flow attribution needs no third walk.
    /// Lease beneficiaries consent to locked alpha by signing terminate_lease.
    pub fn transfer_lock_with_policy(
        origin_coldkey: &T::AccountId,
        destination_coldkey: &T::AccountId,
        destination_hotkey: &T::AccountId,
        netuid: NetUid,
        amount: AlphaBalance,
        source_owner_lock: Option<bool>,
        destination_consented_to_locked_alpha: bool,
    ) -> Result<AlphaBalance, DispatchError> {
        let now = Self::get_current_block_as_u64();

        // If no actual transfer happens, this is ok
        if origin_coldkey == destination_coldkey || amount.is_zero() {
            return Ok(AlphaBalance::ZERO);
        }

        // Defense in depth: reserved swap destinations cannot receive locks from
        // another coldkey during the announcement delay (same rule as stake
        // transitions). Stake transitions already guard via
        // `validate_stake_transition`; keep this path closed if called directly.
        Self::ensure_account_not_reserved_as_coldkey_swap_destination(destination_coldkey)?;

        // Read total alpha of the coldkey on this netuid. Do not check if total alpha is
        // lower than amount transferred, this is responsibility of a higher level, this
        // function needs to act protectively.
        let total_alpha = Self::total_coldkey_alpha_on_subnet(origin_coldkey, netuid);
        let mut remaining_to_transfer = amount;

        // Read the locks for source and destination coldkey (if exist) and roll forward
        let Some((source_hotkey, _)) = Lock::<T>::iter_prefix((origin_coldkey, netuid)).next()
        else {
            return Ok(total_alpha);
        };
        let source_owner_lock = source_owner_lock
            .unwrap_or_else(|| Self::is_subnet_owner_hotkey(netuid, &source_hotkey));
        let mut source_model = Self::read_conviction_model_for_hotkey_with_owner_status(
            origin_coldkey,
            netuid,
            &source_hotkey,
            now,
            source_owner_lock,
        );

        let unlock_rate = UnlockRate::<T>::get();
        let maturity_rate = MaturityRate::<T>::get();
        source_model.roll_forward(now, unlock_rate, maturity_rate);
        let mut source_lock = source_model.individual_lock().clone();
        let maybe_destination_lock = Self::read_conviction_model(destination_coldkey, netuid, now)
            .map(|(hotkey, mut model)| {
                model.roll_forward(now, unlock_rate, maturity_rate);
                (hotkey, model.individual_lock().clone())
            });

        let destination_lock_hotkey = maybe_destination_lock
            .as_ref()
            .map(|(hotkey, _)| hotkey.clone())
            .unwrap_or_else(|| destination_hotkey.clone());
        let mut destination_lock = maybe_destination_lock
            .as_ref()
            .map(|(_, lock)| lock.clone())
            .unwrap_or(LockState {
                locked_mass: AlphaBalance::ZERO,
                conviction: U64F64::saturating_from_num(0),
                last_update: now,
            });

        // Exclude locked mass, bonded miner collateral, and lending root-stake short
        // collateral from transferable free stake (same set as stake_availability /
        // do_lock_stake / ensure_transfer_respects_collateral). Omitting the short lock
        // would treat short-locked root as free and leave the conviction lock behind
        // while unlocked stake moves to the destination.
        let collateral = Self::total_miner_collateral_for_coldkey(origin_coldkey, netuid);
        let unavailable = source_lock
            .locked_mass
            .saturating_add(collateral)
            .saturating_add(Self::lending_root_lock_for_coldkey(origin_coldkey, netuid));
        let available_stake = total_alpha.saturating_sub(unavailable);

        // Reduce remaining_to_transfer by min(remaining_to_transfer, available stake)
        let available_transfer = remaining_to_transfer.min(available_stake);
        remaining_to_transfer = remaining_to_transfer.saturating_sub(available_transfer);

        // If result is non-zero, check the hotkey match between source and destination coldkey locks
        // (if destination coldkey lock exists). If no match, error out with LockHotkeyMismatch, otherwise,
        // reduce remaining_to_transfer by min(remaining_to_transfer, locked_mass), reduce locked_mass on
        // the source coldkey by the same amount, increase locked_mass on the destination coldkey by the
        // same amount, reduce conviction on the source coldkey proportionally, and increase conviction
        // on the destination coldkey proportionally.
        let mut locked_transfer = AlphaBalance::ZERO;
        let mut conviction_transfer = U64F64::saturating_from_num(0);
        let mut received_conviction = U64F64::saturating_from_num(0);
        if !remaining_to_transfer.is_zero() {
            if let Some((existing_hotkey, _)) = maybe_destination_lock.as_ref() {
                ensure!(
                    existing_hotkey == destination_hotkey,
                    Error::<T>::LockHotkeyMismatch
                );
            }
            if let Some(buy_long_hotkey) =
                T::Lending::buy_long_lock_hotkey(destination_coldkey, netuid)
            {
                ensure!(
                    buy_long_hotkey == *destination_hotkey,
                    Error::<T>::LockHotkeyMismatch
                );
            }

            locked_transfer = remaining_to_transfer.min(source_lock.locked_mass);
            conviction_transfer = if locked_transfer.is_zero() || source_lock.locked_mass.is_zero()
            {
                U64F64::saturating_from_num(0)
            } else {
                let locked_transfer = U64F64::saturating_from_num(locked_transfer.to_u64());
                let source_locked = U64F64::saturating_from_num(source_lock.locked_mass.to_u64());
                let transferred_proportion = locked_transfer.safe_div(source_locked);
                source_lock
                    .conviction
                    .saturating_mul(transferred_proportion)
            };

            // Conviction only follows the lock when the destination hotkey is owned
            // by the same coldkey as the source hotkey; otherwise it is forfeited,
            // mirroring `do_move_lock`.
            received_conviction = if Self::conviction_survives_hotkey_change(
                &source_hotkey,
                &destination_lock_hotkey,
            ) {
                conviction_transfer
            } else {
                U64F64::saturating_from_num(0)
            };

            source_lock.locked_mass = source_lock.locked_mass.saturating_sub(locked_transfer);
            source_lock.conviction = source_lock.conviction.saturating_sub(conviction_transfer);
            destination_lock.locked_mass =
                destination_lock.locked_mass.saturating_add(locked_transfer);
            destination_lock.conviction = destination_lock
                .conviction
                .saturating_add(received_conviction);
        }
        if !destination_consented_to_locked_alpha {
            Self::ensure_can_receive_locked_alpha(destination_coldkey, locked_transfer)?;
        }

        let source_emptied = source_lock.locked_mass.is_zero();
        source_lock = ConvictionModel::roll_forward_lock(
            source_lock,
            now,
            unlock_rate,
            maturity_rate,
            source_owner_lock,
            Self::is_perpetual_lock(origin_coldkey, netuid),
        )
        .0;
        destination_lock = ConvictionModel::roll_forward_lock(
            destination_lock,
            now,
            unlock_rate,
            maturity_rate,
            Self::is_subnet_owner_hotkey(netuid, &destination_lock_hotkey),
            Self::is_perpetual_lock(destination_coldkey, netuid),
        )
        .0;

        if !destination_consented_to_locked_alpha && !locked_transfer.is_zero() {
            let min_mass = AlphaBalance::from(LOCK_STATE_ZERO_THRESHOLD);
            ensure!(
                destination_lock.locked_mass >= min_mass
                    && (source_emptied || source_lock.locked_mass >= min_mass),
                Error::<T>::AmountTooLow
            );
        }

        // Upsert updated locks (only once per this fn) even if there were no updates because
        // of roll-forward
        Self::insert_lock_state(origin_coldkey, netuid, &source_hotkey, source_lock);
        Self::insert_lock_state(
            destination_coldkey,
            netuid,
            &destination_lock_hotkey,
            destination_lock,
        );
        if !locked_transfer.is_zero() {
            Self::reduce_aggregate_lock_with_owner_status(
                origin_coldkey,
                &source_hotkey,
                netuid,
                locked_transfer,
                conviction_transfer,
                source_owner_lock,
            );
            Self::add_aggregate_lock(
                destination_coldkey,
                &destination_lock_hotkey,
                netuid,
                LockState {
                    locked_mass: locked_transfer,
                    conviction: received_conviction,
                    last_update: now,
                },
            );
        }

        Ok(total_alpha)
    }

    /// Removes `Lock` entries for `netuid`, resuming from `LastKeptRawKey` when weight is limited.
    pub fn remove_network_lock(
        netuid: NetUid,
        weight_meter: &mut WeightMeter,
        last_key: Option<Vec<u8>>,
    ) -> (bool, Option<Vec<u8>>) {
        let iter = match last_key {
            Some(key) => Lock::<T>::iter_from(key),
            None => Lock::<T>::iter(),
        };

        let (read_all, last_item) = Self::remove_storage_entries_for_netuid(
            weight_meter,
            iter,
            |((_, this_netuid, _), _)| *this_netuid == netuid,
            |((coldkey, _this_netuid, hotkey), _)| (coldkey, hotkey),
            |(coldkey, hotkey)| Lock::<T>::remove((coldkey.clone(), netuid, hotkey.clone())),
            1,
        );

        (
            read_all,
            last_item.map(|((coldkey, nu, hotkey), _)| {
                Lock::<T>::hashed_key_for((&coldkey, nu, &hotkey))
            }),
        )
    }

    /// Removes `DecayingLock` entries for `netuid`, resuming from `LastKeptRawKey` when weight is limited.
    pub fn remove_network_decaying_lock(
        netuid: NetUid,
        weight_meter: &mut WeightMeter,
        last_key: Option<Vec<u8>>,
    ) -> (bool, Option<Vec<u8>>) {
        let iter = match last_key {
            Some(raw_key) => DecayingLock::<T>::iter_from(raw_key),
            None => DecayingLock::<T>::iter(),
        };

        let (read_all, last_item) = Self::remove_storage_entries_for_netuid(
            weight_meter,
            iter,
            |(_, nu, _)| *nu == netuid,
            |(cold, nu, _)| (cold, nu),
            |(cold, netuid)| DecayingLock::<T>::remove(cold, netuid),
            1,
        );

        (
            read_all,
            last_item.map(|(cold, nu, _)| DecayingLock::<T>::hashed_key_for(&cold, nu)),
        )
    }
}
