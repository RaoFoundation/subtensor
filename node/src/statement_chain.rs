//! Finalized-block chain state adapter for the statement store.

use crate::client::FullClient;
use sp_api::ProvideRuntimeApi;
use sp_blockchain::HeaderBackend;
use sp_core::H256;
use sp_runtime::AccountId32;
use std::{
    collections::{HashMap, HashSet},
    hash::Hash as StdHash,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use subtensor_custom_rpc_runtime_api::MessagingRuntimeApi;
use subtensor_runtime_common::NetUid;
use subtensor_statement::{AccountId, SpaceId};
use subtensor_statement_store::{ChainError, ChainSnapshot};

const MAX_CACHE_ENTRIES: usize = 16_384;

struct SpaceEntry {
    netuid: Option<NetUid>,
    channels: HashSet<u16>,
    moderators: HashSet<AccountId>,
}

#[derive(Default)]
struct FinalizedCache {
    at: H256,
    spaces: Option<Arc<HashMap<SpaceId, SpaceEntry>>>,
    can_sign: HashMap<(AccountId, AccountId), bool>,
    budgets: HashMap<AccountId, u64>,
    can_post: HashMap<(AccountId, Option<NetUid>, u16), bool>,
}

pub struct Chain {
    client: Arc<FullClient>,
    genesis: [u8; 32],
    cache: Mutex<FinalizedCache>,
}

impl Chain {
    pub fn new(client: Arc<FullClient>) -> Self {
        let genesis = client.info().genesis_hash.0;
        Self {
            client,
            genesis,
            cache: Mutex::new(FinalizedCache::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, FinalizedCache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn finalized(&self) -> MutexGuard<'_, FinalizedCache> {
        let at = self.client.info().finalized_hash;
        let mut cache = self.lock();
        if cache.at != at {
            cache.spaces = match self.client.runtime_api().messaging_spaces(at) {
                Ok(list) => Some(Arc::new(
                    list.into_iter()
                        .map(|sp| {
                            let mut moderators: HashSet<AccountId> =
                                sp.moderators.into_iter().map(|m| *m.as_ref()).collect();
                            if let Some(owner) = sp.owner {
                                moderators.insert(*owner.as_ref());
                            }
                            (
                                sp.id.0,
                                SpaceEntry {
                                    netuid: sp.netuid,
                                    channels: sp.channels.into_iter().map(|c| c.id).collect(),
                                    moderators,
                                },
                            )
                        })
                        .collect(),
                )),
                Err(err) => {
                    log::warn!(
                        target: "statement-store",
                        "messaging_spaces failed at {at:?}: {err:?}"
                    );
                    None
                }
            };
            cache.at = at;
            cache.can_sign.clear();
            cache.budgets.clear();
            cache.can_post.clear();
        }
        cache
    }
}

struct Snapshot<'a> {
    chain: &'a Chain,
    at: H256,
    spaces: Option<Arc<HashMap<SpaceId, SpaceEntry>>>,
}

impl Snapshot<'_> {
    fn cached_query<K, V>(
        &self,
        key: K,
        map_of: impl Fn(&mut FinalizedCache) -> &mut HashMap<K, V>,
        fetch: impl FnOnce(H256) -> Result<V, ChainError>,
    ) -> Result<V, ChainError>
    where
        K: Eq + StdHash + Copy,
        V: Copy,
    {
        {
            let mut cache = self.chain.lock();
            if cache.at == self.at
                && let Some(&val) = map_of(&mut cache).get(&key)
            {
                return Ok(val);
            }
        }
        let val = fetch(self.at)?;
        let mut cache = self.chain.lock();
        if cache.at == self.at {
            let map = map_of(&mut cache);
            if map.len() >= MAX_CACHE_ENTRIES {
                map.clear();
            }
            map.insert(key, val);
        }
        Ok(val)
    }
}

impl subtensor_statement_store::Chain for Chain {
    fn genesis(&self) -> [u8; 32] {
        self.genesis
    }

    fn snapshot(&self) -> Box<dyn ChainSnapshot + '_> {
        let (at, spaces) = {
            let cache = self.finalized();
            (cache.at, cache.spaces.clone())
        };
        Box::new(Snapshot {
            chain: self,
            at,
            spaces,
        })
    }
}

impl ChainSnapshot for Snapshot<'_> {
    fn is_moderator(&self, space: &SpaceId, author: &AccountId) -> Result<bool, ChainError> {
        let spaces = self.spaces.as_ref().ok_or(ChainError)?;
        Ok(spaces
            .get(space)
            .is_some_and(|e| e.moderators.contains(author)))
    }

    fn messaging_can_sign(
        &self,
        author: &AccountId,
        signer: &AccountId,
    ) -> Result<bool, ChainError> {
        self.cached_query(
            (*author, *signer),
            |c| &mut c.can_sign,
            |at| {
                self.chain
                    .client
                    .runtime_api()
                    .messaging_can_sign(at, AccountId32::new(*author), AccountId32::new(*signer))
                    .map_err(|_| ChainError)
            },
        )
    }

    fn messaging_budget(&self, author: &AccountId) -> Result<u64, ChainError> {
        self.cached_query(
            *author,
            |c| &mut c.budgets,
            |at| {
                self.chain
                    .client
                    .runtime_api()
                    .messaging_budget(at, AccountId32::new(*author))
                    .map_err(|_| ChainError)
            },
        )
    }

    fn messaging_can_post(
        &self,
        author: &AccountId,
        space: &SpaceId,
        channel_id: u16,
    ) -> Result<bool, ChainError> {
        let spaces = self.spaces.as_ref().ok_or(ChainError)?;
        let Some(entry) = spaces.get(space) else {
            return Ok(false);
        };
        if !entry.channels.contains(&channel_id) {
            return Ok(false);
        }
        let netuid = entry.netuid;
        self.cached_query(
            (*author, netuid, channel_id),
            |c| &mut c.can_post,
            |at| {
                self.chain
                    .client
                    .runtime_api()
                    .messaging_can_post(at, AccountId32::new(*author), netuid, channel_id)
                    .map_err(|_| ChainError)
            },
        )
    }
}
