use super::*;
use frame_system::{ensure_root, ensure_signed, pallet_prelude::BlockNumberFor};
use sp_core::{ConstU32, H256, hashing::blake2_256};
use sp_runtime::{BoundedVec, traits::Zero};
use sp_std::vec::Vec;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{NetUid, TaoBalance};

/// One TAO in RAO.
const RAO_PER_TAO: u128 = 1_000_000_000;
/// Cap on `(hotkey, netuid)` stake reads per runtime API call.
const MAX_STAKE_SCANS: usize = 256;

/// Who may post in a public messaging channel (moderators satisfy every rule in their space).
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub enum PostRule {
    /// Any account with `>= 0.1 TAO` staked (in scope) or a registered neuron (in scope).
    Staked,
    /// Minimum stake in TAO (on the subnet for subnet spaces, or across root + active subnets for general).
    MinStake(TaoBalance),
    /// Registered neuron on the subnet (or on any active subnet including root for general).
    Neurons,
    /// Active validator permit on the subnet (or on any active subnet including root for general).
    Validators,
    /// Space owner or listed moderator only.
    Moderators,
}

/// A channel inside a public messaging space.
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct MessagingChannel {
    pub id: u16,
    pub name: BoundedVec<u8, ConstU32<MESSAGING_MAX_CHANNEL_NAME>>,
    pub post: PostRule,
}

/// On-chain configuration of a public messaging space.
#[derive(Encode, Decode, DecodeWithMemTracking, TypeInfo, Clone, PartialEq, Eq, Debug)]
pub struct MessagingSpaceConfig<AccountId: TypeInfo + Encode + Decode> {
    pub channels: BoundedVec<MessagingChannel, ConstU32<MESSAGING_MAX_CHANNELS>>,
    pub moderators: BoundedVec<AccountId, ConstU32<MESSAGING_MAX_MODERATORS>>,
}

/// Public messaging space summary returned by the runtime API.
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct MessagingSpaceInfo<AccountId: TypeInfo + Encode + Decode> {
    pub netuid: Option<NetUid>,
    pub id: H256,
    pub owner: Option<AccountId>,
    pub channels: Vec<MessagingChannel>,
    pub moderators: Vec<AccountId>,
}

impl<T: Config> Pallet<T> {
    pub fn do_set_messaging_space(
        origin: OriginFor<T>,
        netuid: Option<NetUid>,
        config: MessagingSpaceConfig<T::AccountId>,
    ) -> DispatchResult {
        match netuid {
            None => ensure_root(origin)?,
            Some(netuid) => {
                let who = ensure_signed(origin)?;
                ensure!(
                    Self::has_messaging_space(netuid),
                    Error::<T>::SubnetNotExists
                );
                ensure!(
                    who == Self::messaging_owner(netuid),
                    Error::<T>::NotSubnetOwner
                );
            }
        }
        Self::validate_messaging_space(&config)?;
        MessagingSpaces::<T>::insert(netuid, config);
        Self::deposit_event(Event::MessagingSpaceSet { netuid });
        Ok(())
    }

    fn validate_messaging_space(config: &MessagingSpaceConfig<T::AccountId>) -> DispatchResult {
        ensure!(
            !config.channels.is_empty(),
            Error::<T>::InvalidMessagingSpace
        );
        let mut prev_id: Option<u16> = None;
        for ch in &config.channels {
            if let Some(prev) = prev_id {
                ensure!(ch.id > prev, Error::<T>::InvalidMessagingSpace);
            }
            prev_id = Some(ch.id);
            ensure!(!ch.name.is_empty(), Error::<T>::InvalidMessagingSpace);
            let name =
                core::str::from_utf8(&ch.name).map_err(|_| Error::<T>::InvalidMessagingSpace)?;
            ensure!(
                !name.chars().any(char::is_control),
                Error::<T>::InvalidMessagingSpace
            );
        }
        let mut mods = config.moderators.as_slice();
        while let Some((first, rest)) = mods.split_first() {
            ensure!(!rest.contains(first), Error::<T>::InvalidMessagingSpace);
            mods = rest;
        }
        Ok(())
    }

    /// The account that owns a subnet's messaging space: a leased subnet's beneficiary,
    /// otherwise the subnet owner.
    pub fn messaging_owner(netuid: NetUid) -> T::AccountId {
        SubnetUidToLeaseId::<T>::get(netuid)
            .and_then(SubnetLeases::<T>::get)
            .map_or_else(|| SubnetOwner::<T>::get(netuid), |lease| lease.beneficiary)
    }

    /// Space ID: `H("samp/space", g, netuid_le16, RegisteredSubnetCounter_le64)` or
    /// `H("samp/space", g)` for the general space (`None`).
    pub fn messaging_space_id(netuid: Option<NetUid>) -> H256 {
        let genesis = frame_system::Pallet::<T>::block_hash(BlockNumberFor::<T>::zero());
        let tail = netuid.map_or_else(Vec::new, |netuid| {
            let mut buf = Vec::with_capacity(10);
            buf.extend_from_slice(&u16::from(netuid).to_le_bytes());
            buf.extend_from_slice(&RegisteredSubnetCounter::<T>::get(netuid).to_le_bytes());
            buf
        });
        H256(blake2_256(
            &[b"samp/space", genesis.as_ref(), &tail].concat(),
        ))
    }

    fn has_messaging_space(netuid: NetUid) -> bool {
        !netuid.is_root() && Self::if_subnet_exist(netuid)
    }

    fn default_messaging_space() -> MessagingSpaceConfig<T::AccountId> {
        let general = MessagingChannel {
            id: 0,
            name: BoundedVec::truncate_from(b"general".to_vec()),
            post: PostRule::Staked,
        };
        MessagingSpaceConfig {
            channels: BoundedVec::truncate_from(sp_std::vec![general]),
            moderators: BoundedVec::default(),
        }
    }

    pub fn messaging_space_config(netuid: Option<NetUid>) -> MessagingSpaceConfig<T::AccountId> {
        MessagingSpaces::<T>::get(netuid).unwrap_or_else(Self::default_messaging_space)
    }

    fn messaging_is_moderator(
        account: &T::AccountId,
        netuid: Option<NetUid>,
        config: &MessagingSpaceConfig<T::AccountId>,
    ) -> bool {
        let is_owner = netuid.is_some_and(|n| *account == Self::messaging_owner(n));
        is_owner || config.moderators.contains(account)
    }

    fn messaging_is_neuron(account: &T::AccountId, netuid: Option<NetUid>) -> bool {
        match netuid {
            Some(n) => Self::is_hotkey_registered_on_network(n, account),
            None => Self::is_hotkey_registered_on_any_network(account),
        }
    }

    fn messaging_is_validator(account: &T::AccountId, netuid: Option<NetUid>) -> bool {
        let on_subnet = |n: NetUid| -> bool {
            Uids::<T>::get(n, account).is_some_and(|uid| {
                ValidatorPermit::<T>::get(n)
                    .get(uid as usize)
                    .copied()
                    .unwrap_or(false)
            })
        };
        match netuid {
            Some(n) => on_subnet(n),
            None => Self::get_all_subnet_netuids().into_iter().any(on_subnet),
        }
    }

    /// Stake of `account` valued in RAO at the moving alpha price, stopping early once `stop_at`
    /// is reached: alpha held as coldkey across its staking hotkeys, plus alpha its owning coldkey
    /// staked on `account` as a hotkey (avoiding double count if self-owned).
    fn messaging_stake_rao(
        account: &T::AccountId,
        netuid: Option<NetUid>,
        stop_at: U64F64,
    ) -> U64F64 {
        let mut total = U64F64::from_num(0);
        let mut scans = 0usize;
        let mut add_pair = |hotkey: &T::AccountId, coldkey: &T::AccountId| -> bool {
            let mut visited_any = false;
            match netuid {
                Some(n) => {
                    if scans >= MAX_STAKE_SCANS {
                        return true;
                    }
                    scans = scans.saturating_add(1);
                    let alpha =
                        Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, n);
                    if !alpha.is_zero() {
                        total = total.saturating_add(
                            U64F64::saturating_from_num(alpha.to_u64())
                                .saturating_mul(Self::get_moving_alpha_price(n)),
                        );
                        if total >= stop_at {
                            return true;
                        }
                    }
                }
                None => {
                    for (n, _) in Self::alpha_iter_prefix((hotkey, coldkey)) {
                        if scans >= MAX_STAKE_SCANS {
                            return true;
                        }
                        scans = scans.saturating_add(1);
                        visited_any = true;
                        if !n.is_root() && !Self::if_subnet_exist(n) {
                            continue;
                        }
                        let alpha =
                            Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, n);
                        if !alpha.is_zero() {
                            total = total.saturating_add(
                                U64F64::saturating_from_num(alpha.to_u64())
                                    .saturating_mul(Self::get_moving_alpha_price(n)),
                            );
                            if total >= stop_at {
                                return true;
                            }
                        }
                    }
                    if !visited_any {
                        if scans >= MAX_STAKE_SCANS {
                            return true;
                        }
                        scans = scans.saturating_add(1);
                    }
                }
            }
            scans >= MAX_STAKE_SCANS
        };

        for hotkey in StakingHotkeys::<T>::get(account) {
            if add_pair(&hotkey, account) {
                return total;
            }
        }
        if let Ok(owner) = Owner::<T>::try_get(account)
            && owner != *account
        {
            let _ = add_pair(account, &owner);
        }
        total
    }

    /// In-window byte quota for `account` at the queried block (`0` unless staked >= 0.1 TAO or registered neuron).
    pub fn messaging_budget(account: &T::AccountId) -> u64 {
        let max_rao = U64F64::from_num(
            (MESSAGING_BUDGET_CAP / MESSAGING_BUDGET_PER_TAO).saturating_mul(RAO_PER_TAO as u64),
        );
        let stake_rao = Self::messaging_stake_rao(account, None, max_rao);
        let stake_rao_u64: u64 = stake_rao.to_num();
        let stake_bytes = if stake_rao_u64 >= MESSAGING_MIN_STAKE.to_u64() {
            u64::try_from(
                u128::from(stake_rao_u64).saturating_mul(u128::from(MESSAGING_BUDGET_PER_TAO))
                    / RAO_PER_TAO,
            )
            .unwrap_or(MESSAGING_BUDGET_CAP)
        } else {
            0
        };
        let neuron_floor = if Self::messaging_is_neuron(account, None) {
            MESSAGING_BUDGET_NEURON
        } else {
            0
        };
        stake_bytes.max(neuron_floor).min(MESSAGING_BUDGET_CAP)
    }

    /// Whether `account` satisfies `PostRule` for `channel_id` in space `netuid` (space owners and
    /// listed moderators always pass).
    pub fn messaging_can_post(
        account: &T::AccountId,
        netuid: Option<NetUid>,
        channel_id: u16,
    ) -> bool {
        if let Some(n) = netuid
            && !Self::has_messaging_space(n)
        {
            return false;
        }
        let config = Self::messaging_space_config(netuid);
        let Some(ch) = config.channels.iter().find(|c| c.id == channel_id) else {
            return false;
        };
        if Self::messaging_is_moderator(account, netuid, &config) {
            return true;
        }
        match ch.post {
            PostRule::Moderators => false,
            PostRule::Neurons => Self::messaging_is_neuron(account, netuid),
            PostRule::Validators => Self::messaging_is_validator(account, netuid),
            PostRule::MinStake(min) => {
                let threshold = U64F64::saturating_from_num(min.to_u64());
                Self::messaging_stake_rao(account, netuid, threshold) >= threshold
            }
            PostRule::Staked => {
                let threshold = U64F64::saturating_from_num(MESSAGING_MIN_STAKE.to_u64());
                Self::messaging_is_neuron(account, netuid)
                    || Self::messaging_stake_rao(account, netuid, threshold) >= threshold
            }
        }
    }

    /// The general space (`owner: None`), then every active non-root subnet's space.
    pub fn messaging_spaces() -> Vec<MessagingSpaceInfo<T::AccountId>> {
        let subnets = Self::get_all_subnet_netuids()
            .into_iter()
            .filter(|netuid| Self::has_messaging_space(*netuid))
            .map(|netuid| (Some(netuid), Some(Self::messaging_owner(netuid))));
        sp_std::iter::once((None, None))
            .chain(subnets)
            .map(|(netuid, owner)| {
                let config = Self::messaging_space_config(netuid);
                MessagingSpaceInfo {
                    netuid,
                    id: Self::messaging_space_id(netuid),
                    owner,
                    channels: config.channels.into_inner(),
                    moderators: config.moderators.into_inner(),
                }
            })
            .collect()
    }
}
