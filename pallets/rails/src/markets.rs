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
use frame_support::{pallet_prelude::*, storage::with_storage_layer, weights::Weight};
use sp_core::H160;
use subtensor_runtime_common::{
    AlphaBalance, NetUid, Token, TusdBalance,
    rails::{BridgeId, OriginChain, RailsStaking, SubnetStatus},
};

/// The fewest blocks between two renames of a market's token on one bridge: a day.
pub const RENAME_INTERVAL: u32 = 7_200;

use crate::{
    AlphaTokenCode, Config, CurrentMarket, DissolvedPot, EarlyMarketBlocks, EarlyNetuidLimits,
    Error, Event, Market, MarketBlocklist, MarketRules, MarketRulesOf, MarketStatus, MarketSubnet,
    MarketView, MarketWalk, Markets, Message, NextMarketId, Pallet, SpokeAsset, TokenInfo,
    TokenRenamedAt, Tokens, weights::WeightInfo,
};

/// The most netuids that one block looks at.
const NETUIDS_PER_BLOCK: u16 = 8;

impl<T: Config> Pallet<T> {
    /// The netuid of the subnet that the market `market` was opened for.
    pub fn market_subnet(market: NetUid) -> NetUid {
        MarketSubnet::<T>::get(market).unwrap_or(market)
    }

    /// The market of the latest registration of `netuid` that has one, or the netuid
    /// itself, the id of its first market.
    pub fn market_of(netuid: NetUid) -> NetUid {
        CurrentMarket::<T>::get(netuid).unwrap_or(netuid)
    }

    /// The generation of the subnet that lives at `netuid` now, if its market is still to
    /// open under a new id: the netuid was registered again and the market there is the
    /// old subnet's.
    pub fn awaited_market(netuid: NetUid) -> Option<u64> {
        let SubnetStatus::Live { generation } = T::Staking::subnet_status(netuid) else {
            return None;
        };
        Markets::<T>::get(Self::market_of(netuid))
            .is_some_and(|market| market.generation != generation)
            .then_some(generation)
    }

    /// Whether the subnet that lives at `netuid` now has a market.
    pub fn has_live_market(netuid: NetUid) -> bool {
        let SubnetStatus::Live { generation } = T::Staking::subnet_status(netuid) else {
            return false;
        };
        Markets::<T>::get(Self::market_of(netuid))
            .is_some_and(|market| market.generation == generation)
    }

    /// Whether the subnet at `netuid` qualifies for a market that the hub opens itself.
    /// The admin's blocklist holds a netuid that has had no market, and the market of
    /// the subnet that lives at it; a subnet registered again at the netuid starts free.
    pub fn qualifies(netuid: NetUid, rules: &MarketRules) -> bool {
        let market = Self::market_of(netuid);
        let blocked = (MarketBlocklist::<T>::contains_key(market)
            && (!Markets::<T>::contains_key(market) || Self::has_live_market(netuid)))
            || Self::awaited_market(netuid)
                .is_some_and(|generation| EarlyMarketBlocks::<T>::get(netuid) == Some(generation));
        if netuid.is_root() || blocked {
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

    /// Whether the market `market` sells its token now. The admin's blocklist holds
    /// every purchase; with the automatic rules on, so does a pool below the least.
    pub fn takes_purchases(market: NetUid) -> bool {
        if MarketBlocklist::<T>::contains_key(market) {
            return false;
        }
        let rules = MarketRulesOf::<T>::get();
        !rules.automatic
            || T::Staking::pool_reserves(Self::market_subnet(market)).0 >= rules.min_pool_tao
    }

    /// What the market `market` takes now, if there is one.
    pub fn market_status(id: NetUid) -> Option<MarketStatus> {
        let market = Markets::<T>::get(id)?;
        Some(match T::Staking::subnet_status(Self::market_subnet(id)) {
            SubnetStatus::Live { generation } if generation == market.generation => {
                if Self::takes_purchases(id) {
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
                SpokeAsset::Alpha(market) => Some(MarketView {
                    netuid: market,
                    token,
                    status: Self::market_status(market)?,
                    subnet: Self::market_subnet(market),
                }),
                _ => None,
            })
            .collect()
    }

    /// Where the portal of `bridge` creates the alpha token of the market `netuid`: the
    /// CREATE2 address from the portal, the market's id as salt and the hash of the token's creation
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

    /// Opens the market of the subnet that lives at `netuid`. `automatic` says whether the
    /// hub opened it by itself.
    ///
    /// The first market of a netuid has the netuid as its id. A subnet registered again at
    /// a netuid whose market was for an earlier registration gets a market of a new id,
    /// and so a new token on each spoke: the old token winds down on its own, and what the
    /// dissolution of the old subnet paid the vault stays with it.
    pub fn do_open_market(netuid: NetUid, cap: AlphaBalance, automatic: bool) -> DispatchResult {
        let SubnetStatus::Live { generation } = T::Staking::subnet_status(netuid) else {
            return Err(Error::<T>::SubnetUnknown.into());
        };
        // A netuid that a market id took is no netuid of a subnet the hub serves.
        ensure!(
            MarketSubnet::<T>::get(netuid).is_none_or(|subnet| subnet == netuid),
            Error::<T>::NoMarketId
        );
        let previous = Self::market_of(netuid);
        let id = match Markets::<T>::get(previous) {
            None => previous,
            Some(market) if market.generation == generation => {
                return Err(Error::<T>::MarketExists.into());
            }
            Some(_) => {
                let id = NextMarketId::<T>::get();
                ensure!(
                    id > T::Staking::netuid_bound() && id > u16::from(netuid),
                    Error::<T>::NoMarketId
                );
                T::Staking::open_index(netuid, &Self::alpha_vault())?;
                // The old subnet's dissolution paid the vault for the old market's stake.
                DissolvedPot::<T>::mutate(previous, |pot| {
                    *pot = pot.saturating_add(T::Staking::take_dissolved_tao(netuid))
                });
                NextMarketId::<T>::put(id.saturating_sub(1));
                let id = NetUid::from(id);
                MarketSubnet::<T>::insert(id, netuid);
                CurrentMarket::<T>::insert(netuid, id);
                Self::insert_market(netuid, id, generation, cap, automatic);
                Self::apply_early_rules(netuid, id, generation);
                return Ok(());
            }
        };
        T::Staking::open_index(netuid, &Self::alpha_vault())?;
        Self::insert_market(netuid, id, generation, cap, automatic);
        Ok(())
    }

    /// Gives the market `id` of the subnet at `netuid` the block and the rates that the
    /// admin set before it opened.
    fn apply_early_rules(netuid: NetUid, id: NetUid, generation: u64) {
        if EarlyMarketBlocks::<T>::take(netuid) == Some(generation) {
            MarketBlocklist::<T>::insert(id, ());
            Self::deposit_event(Event::MarketBlocked {
                netuid: id,
                blocked: true,
            });
        }
        let early: Vec<(OriginChain, (u64, Option<TusdBalance>))> =
            EarlyNetuidLimits::<T>::drain_prefix(netuid).collect();
        for (chain, (set_for, hourly)) in early {
            if set_for != generation {
                continue;
            }
            Self::put_netuid_limit(chain, id, hourly);
        }
    }

    fn insert_market(
        netuid: NetUid,
        id: NetUid,
        generation: u64,
        cap: AlphaBalance,
        automatic: bool,
    ) {
        Markets::<T>::insert(
            id,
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
            market: id,
        });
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
        let (name, symbol) = Self::token_identity(Self::market_subnet(netuid));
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
        let used = Self::queue_used(bridge).saturating_add(Self::order_slots(bridge));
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
            let subnet = NetUid::from(netuid);
            if !Self::has_live_market(subnet) && Self::qualifies(subnet, &rules) {
                let alpha = T::Staking::pool_reserves(subnet).1;
                let cap = AlphaBalance::from(rules.cap_share.mul_floor(alpha.to_u64()));
                // An opening that fails part way leaves nothing behind.
                if with_storage_layer(|| Self::do_open_market(subnet, cap, true)).is_ok() {
                    used = used.saturating_add(open);
                }
            }
            let id = Self::market_of(subnet);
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
            Some(token) => {
                rename
                    && Self::may_rename(bridge, netuid)
                    && Self::token_identity(Self::market_subnet(netuid)).0 != token.name
            }
        }
    }

    /// Whether the hub may rename the token of the market `netuid` on `bridge` now: at most
    /// once a [`RENAME_INTERVAL`].
    fn may_rename(bridge: BridgeId, netuid: NetUid) -> bool {
        TokenRenamedAt::<T>::get(bridge, netuid)
            .is_none_or(|at| Self::now().saturating_sub(at) >= RENAME_INTERVAL)
    }

    /// Lists the market of `netuid` on `bridge` if it is not listed there and `list`
    /// allows, or renames its token there if the subnet published another name and
    /// `rename` allows. Returns whether it queued a message.
    fn list_or_rename(netuid: NetUid, bridge: BridgeId, list: bool, rename: bool) -> bool {
        let asset = SpokeAsset::Alpha(netuid);
        match Tokens::<T>::get(bridge, asset) {
            None if !list => false,
            None => match Self::alpha_token_address(bridge, netuid) {
                Some(address) => {
                    with_storage_layer(|| Self::do_list_market(netuid, bridge, address)).is_ok()
                }
                None => false,
            },
            Some(_) if !rename || !Self::may_rename(bridge, netuid) => false,
            Some(mut token) => {
                let (name, _) = Self::token_identity(Self::market_subnet(netuid));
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
                TokenRenamedAt::<T>::insert(bridge, netuid, Self::now());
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
