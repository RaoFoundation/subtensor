//! The markets of subnets that the hub opens and lists by itself.
//!
//! Every block, [`Pallet::walk_markets`] looks at a few netuids, from where it stopped. A
//! subnet that qualifies by the [`MarketRules`] and has no market gets one. A market that
//! takes purchases is listed on every started bridge that lacks it: the hub queues
//! `RegisterToken` to the bridge's portal, which creates the token. A token whose
//! subnet published another name is renamed: the hub queues `RenameToken`.
//!
//! The hub queues at most [`MarketRules::per_block`] such messages a block, and only into
//! a bridge's queue that keeps room for the bridge's order slots and the message that
//! brings more. Listings never fill a queue and stop a bridge.
//!
//! A subnet that stops qualifying keeps its market for its holders: they can sell. Only
//! purchases stop ([`Pallet::takes_purchases`]).

use alloc::vec::Vec;
use frame_support::{pallet_prelude::*, weights::Weight};
use sp_core::H160;
use subtensor_runtime_common::{
    AlphaBalance, NetUid, Token,
    rails::{BridgeId, OriginChain, RailsStaking, SubnetStatus},
};

use crate::{
    AlphaTokenCode, Config, Error, Event, Market, MarketBlocklist, MarketRules, MarketRulesOf,
    MarketStatus, MarketView, MarketWalk, Markets, Message, Pallet, Pending, SpokeAsset, TokenInfo,
    Tokens, weights::WeightInfo,
};

/// The most netuids that one block looks at.
const NETUIDS_PER_BLOCK: u16 = 8;

impl<T: Config> Pallet<T> {
    /// Whether the subnet at `netuid` qualifies for a market that the hub opens itself.
    pub fn qualifies(netuid: NetUid, rules: &MarketRules) -> bool {
        if netuid.is_root() || MarketBlocklist::<T>::contains_key(netuid) {
            return false;
        }
        if !matches!(T::Staking::subnet_status(netuid), SubnetStatus::Live { .. }) {
            return false;
        }
        let now: u64 = frame_system::Pallet::<T>::block_number()
            .try_into()
            .unwrap_or(u64::MAX);
        let age = now.saturating_sub(T::Staking::subnet_registered_at(netuid));
        age >= rules.min_age && T::Staking::pool_reserves(netuid).0 >= rules.min_pool_tao
    }

    /// Whether the market of `netuid` sells its token now. The admin's blocklist holds
    /// every purchase; with the automatic rules on, so does a pool below the least.
    pub fn takes_purchases(netuid: NetUid) -> bool {
        if MarketBlocklist::<T>::contains_key(netuid) {
            return false;
        }
        let rules = MarketRulesOf::<T>::get();
        !rules.automatic || T::Staking::pool_reserves(netuid).0 >= rules.min_pool_tao
    }

    /// What the market of `netuid` takes now, if it has one.
    pub fn market_status(netuid: NetUid) -> Option<MarketStatus> {
        let market = Markets::<T>::get(netuid)?;
        Some(match T::Staking::subnet_status(netuid) {
            SubnetStatus::Live { generation } if generation == market.generation => {
                if Self::takes_purchases(netuid) {
                    MarketStatus::Open
                } else {
                    MarketStatus::SalesOnly
                }
            }
            _ => MarketStatus::WindingDown,
        })
    }

    /// The alpha tokens listed on `bridge`, with what their markets take.
    pub fn markets_of(bridge: BridgeId) -> Vec<MarketView> {
        Tokens::<T>::iter_prefix(bridge)
            .filter_map(|(asset, token)| match asset {
                SpokeAsset::Alpha(netuid) => Some(MarketView {
                    netuid,
                    token,
                    status: Self::market_status(netuid)?,
                }),
                _ => None,
            })
            .collect()
    }

    /// Where the portal of `bridge` creates the alpha token of `netuid`: the CREATE2
    /// address from the portal, the netuid as salt and the hash of the token's creation
    /// code ([`AlphaTokenCode`]). None while the admin has not set the hash.
    pub fn alpha_token_address(bridge: BridgeId, netuid: NetUid) -> Option<H160> {
        let code = AlphaTokenCode::<T>::get(bridge)?;
        let portal = pallet_tusd::Bridges::<T>::get(bridge)?.route.portal;
        // 0xff, the portal's 20 bytes, the salt (the netuid as a word), the code's hash.
        let mut preimage = Vec::with_capacity(85);
        preimage.push(0xff);
        preimage.extend(portal.as_bytes().iter().skip(12));
        preimage.extend([0u8; 30]);
        preimage.extend(u16::from(netuid).to_be_bytes());
        preimage.extend(code.as_bytes());
        let hash = sp_io::hashing::keccak_256(&preimage);
        let mut address = H160::zero();
        for (byte, from) in address.as_bytes_mut().iter_mut().zip(hash.iter().skip(12)) {
            *byte = *from;
        }
        Some(address)
    }

    /// Opens the market of `netuid` for its live subnet. `automatic` says whether the hub
    /// opened it by itself.
    pub fn do_open_market(netuid: NetUid, cap: AlphaBalance, automatic: bool) -> DispatchResult {
        ensure!(
            !Markets::<T>::contains_key(netuid),
            Error::<T>::MarketExists
        );
        let SubnetStatus::Live { generation } = T::Staking::subnet_status(netuid) else {
            return Err(Error::<T>::SubnetUnknown.into());
        };
        T::Staking::open_index(netuid, &Self::alpha_vault())?;
        Markets::<T>::insert(
            netuid,
            Market {
                generation,
                shares: 0,
                cap,
            },
        );
        Self::deposit_event(Event::MarketOpened {
            netuid,
            generation,
            automatic,
        });
        Ok(())
    }

    /// Lists the alpha token of `netuid` on `bridge` at `address`, and queues its
    /// creation to the portal.
    pub fn do_list_market(netuid: NetUid, bridge: BridgeId, address: H160) -> DispatchResult {
        ensure!(
            Markets::<T>::contains_key(netuid),
            Error::<T>::MarketUnknown
        );
        Self::ensure_bridge_enabled(bridge)?;
        let asset = SpokeAsset::Alpha(netuid);
        ensure!(
            !Tokens::<T>::contains_key(bridge, asset),
            Error::<T>::MarketExists
        );
        let (name, symbol) = Self::token_identity(netuid);
        let token = TokenInfo {
            address,
            name: name.clone(),
            symbol: symbol.clone(),
        };
        Tokens::<T>::insert(bridge, asset, token.clone());
        Self::enqueue(
            bridge,
            Message::RegisterToken {
                netuid,
                token: address,
                name,
                symbol,
            },
        )?;
        Self::deposit_event(Event::TokenRegistered {
            bridge,
            asset,
            token,
        });
        Ok(())
    }

    /// Whether the queue of `bridge` has room for one more message of the markets: room
    /// stays for every order slot that is out and for the message that grants more.
    pub(crate) fn has_room(bridge: BridgeId) -> bool {
        let used = u64::from(Pending::<T>::get(bridge)).saturating_add(Self::order_slots(bridge));
        u64::from(T::MaxOutbox::get()) > used.saturating_add(1)
    }

    /// The bridges that the hub lists markets on: started, and on another chain than
    /// Bittensor.
    pub(crate) fn listing_bridges() -> Vec<BridgeId> {
        pallet_tusd::Bridges::<T>::iter()
            .filter(|(_, terms)| terms.enabled && terms.route.origin != OriginChain::Bittensor)
            .map(|(bridge, _)| bridge)
            .collect()
    }

    /// What looking at one netuid can cost at most, besides the messages it queues: the
    /// reads of the rules, the market, the subnet and its pool, and for each bridge its
    /// token, its queue and its code.
    fn look_weight(bridges: u32) -> Weight {
        T::DbWeight::get().reads(12u64.saturating_add(u64::from(bridges).saturating_mul(5)))
    }

    /// Looks at the next netuids, as far as `remaining` allows: opens the markets of
    /// subnets that qualify, lists open markets on the started bridges that lack them,
    /// and renames tokens whose subnet published another name. Returns the weight used.
    pub fn walk_markets(remaining: Weight) -> Weight {
        let db = T::DbWeight::get();
        let mut used = db.reads(3);
        if remaining.any_lt(used) {
            return Weight::zero();
        }
        let rules = MarketRulesOf::<T>::get();
        if !rules.automatic {
            return db.reads(1);
        }
        let bridges = Self::listing_bridges();
        let count = u32::try_from(bridges.len()).unwrap_or(u32::MAX);
        used = used.saturating_add(db.reads(u64::from(count)));
        let look = Self::look_weight(count);
        let open = <T as Config>::WeightInfo::open_market()
            .saturating_add(T::Staking::open_index_weight());
        let list_weight = <T as Config>::WeightInfo::list_market();
        let bound = T::Staking::netuid_bound().max(2);
        let mut netuid = MarketWalk::<T>::get();
        let mut messages = rules.per_block;
        for _ in 0..NETUIDS_PER_BLOCK {
            // Room to look at the netuid and to act on it in the worst case.
            let worst = look.saturating_add(open).saturating_add(
                list_weight.saturating_mul(u64::from(rules.per_block.min(count.saturating_add(1)))),
            );
            if remaining.any_lt(used.saturating_add(worst)) {
                break;
            }
            netuid = if netuid == 0 || netuid >= bound {
                1
            } else {
                netuid
            };
            used = used.saturating_add(look);
            let id = NetUid::from(netuid);
            if !Markets::<T>::contains_key(id) && Self::qualifies(id, &rules) {
                let alpha = T::Staking::pool_reserves(id).1;
                let cap = AlphaBalance::from(rules.cap_share.mul_floor(alpha.to_u64()));
                if Self::do_open_market(id, cap, true).is_ok() {
                    used = used.saturating_add(open);
                }
            }
            // Whether the netuid still needs a message that this block has no room for: the
            // next block starts here.
            let mut unfinished = false;
            if let Some(status) = Self::market_status(id) {
                let list = status == MarketStatus::Open;
                // A token keeps the last name of its subnet once the subnet is gone: its
                // holders still sell it under that name.
                let rename = status != MarketStatus::WindingDown;
                for bridge in bridges.iter().copied() {
                    if !Self::has_room(bridge) || !Self::needs_message(id, bridge, list, rename) {
                        continue;
                    }
                    if messages == 0 {
                        unfinished = true;
                        break;
                    }
                    if Self::list_or_rename(id, bridge, list, rename) {
                        used = used.saturating_add(list_weight);
                        messages = messages.saturating_sub(1);
                    }
                }
            }
            if unfinished {
                break;
            }
            netuid = netuid.saturating_add(1);
        }
        MarketWalk::<T>::put(netuid);
        used.saturating_add(db.writes(1))
    }

    /// Whether [`Pallet::list_or_rename`] would queue a message for `netuid` on `bridge`.
    fn needs_message(netuid: NetUid, bridge: BridgeId, list: bool, rename: bool) -> bool {
        match Tokens::<T>::get(bridge, SpokeAsset::Alpha(netuid)) {
            None => list && AlphaTokenCode::<T>::contains_key(bridge),
            Some(token) => rename && Self::token_identity(netuid).0 != token.name,
        }
    }

    /// Lists the market of `netuid` on `bridge` if it is not listed there and `list`
    /// allows, or renames its token there if the subnet published another name and
    /// `rename` allows. Returns whether it queued a message.
    fn list_or_rename(netuid: NetUid, bridge: BridgeId, list: bool, rename: bool) -> bool {
        let asset = SpokeAsset::Alpha(netuid);
        match Tokens::<T>::get(bridge, asset) {
            None if !list => false,
            None => match Self::alpha_token_address(bridge, netuid) {
                Some(address) => Self::do_list_market(netuid, bridge, address).is_ok(),
                None => false,
            },
            Some(_) if !rename => false,
            Some(mut token) => {
                let (name, _) = Self::token_identity(netuid);
                if name == token.name {
                    return false;
                }
                if Self::enqueue(
                    bridge,
                    Message::RenameToken {
                        netuid,
                        name: name.clone(),
                    },
                )
                .is_err()
                {
                    return false;
                }
                token.name = name.clone();
                Tokens::<T>::insert(bridge, asset, token);
                Self::deposit_event(Event::TokenRenamed {
                    bridge,
                    netuid,
                    name,
                });
                true
            }
        }
    }
}
