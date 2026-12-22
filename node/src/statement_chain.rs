//! Finalized-block chain state adapter for the statement store.

use crate::client::FullClient;
use sp_api::ProvideRuntimeApi;
use sp_blockchain::HeaderBackend;
use sp_core::H256;
use sp_runtime::AccountId32;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use subtensor_custom_rpc_runtime_api::MessagingRuntimeApi;
use subtensor_runtime_common::NetUid;
use subtensor_statement::{AccountId, SpaceId};
use subtensor_statement_store::ChainError;

const MAX_CACHE_ENTRIES: usize = 16_384;

#[derive(Default)]
struct FinalizedCache {
    at: H256,
    spaces_ok: bool,
    /// `space_id -> (Option<NetUid>, live channel IDs)`.
    spaces: HashMap<SpaceId, (Option<NetUid>, HashSet<u16>)>,
    /// `space_id -> set of active moderators (owner + listed moderators)`.
    moderators: HashMap<SpaceId, HashSet<AccountId>>,
    /// Per-finalized-block `messaging_can_sign` cache (proxy pairs only; `author == signer` is fast-pathed).
    can_sign: HashMap<(AccountId, AccountId), bool>,
    /// Per-finalized-block `messaging_budget` cache.
    budgets: HashMap<AccountId, u64>,
    /// Per-finalized-block `messaging_can_post` cache.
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
            match self.client.runtime_api().messaging_spaces(at) {
                Ok(list) => {
                    let mut spaces = HashMap::new();
                    let mut moderators = HashMap::new();
                    for sp in list {
                        let sid = sp.id.0;
                        let chs: HashSet<u16> = sp.channels.iter().map(|c| c.id).collect();
                        spaces.insert(sid, (sp.netuid, chs));
                        let mut mods = HashSet::new();
                        if let Some(owner) = sp.owner {
                            mods.insert(*owner.as_ref());
                        }
                        for m in sp.moderators {
                            mods.insert(*m.as_ref());
                        }
                        moderators.insert(sid, mods);
                    }
                    cache.spaces = spaces;
                    cache.moderators = moderators;
                    cache.spaces_ok = true;
                }
                Err(err) => {
                    log::warn!(
                        target: "statement-store",
                        "messaging_spaces failed at {at:?}: {err:?}"
                    );
                    cache.spaces_ok = false;
                }
            }
            cache.at = at;
            cache.can_sign.clear();
            cache.budgets.clear();
            cache.can_post.clear();
        }
        cache
    }
}

impl subtensor_statement_store::Chain for Chain {
    fn genesis(&self) -> [u8; 32] {
        self.genesis
    }

    fn space_channel_exists(&self, space: &SpaceId, channel_id: u16) -> Result<bool, ChainError> {
        let cache = self.finalized();
        if !cache.spaces_ok {
            return Err(ChainError);
        }
        Ok(cache
            .spaces
            .get(space)
            .is_some_and(|(_, chs)| chs.contains(&channel_id)))
    }

    fn space_exists(&self, space: &SpaceId) -> Result<bool, ChainError> {
        let cache = self.finalized();
        if !cache.spaces_ok {
            return Err(ChainError);
        }
        Ok(cache.spaces.contains_key(space))
    }

    fn is_moderator(&self, space: &SpaceId, author: &AccountId) -> Result<bool, ChainError> {
        let cache = self.finalized();
        if !cache.spaces_ok {
            return Err(ChainError);
        }
        Ok(cache
            .moderators
            .get(space)
            .is_some_and(|mods| mods.contains(author)))
    }

    fn messaging_can_sign(
        &self,
        author: &AccountId,
        signer: &AccountId,
    ) -> Result<bool, ChainError> {
        if author == signer {
            return Ok(true);
        }
        let at = {
            let cache = self.finalized();
            if let Some(&allowed) = cache.can_sign.get(&(*author, *signer)) {
                return Ok(allowed);
            }
            cache.at
        };
        let allowed = self
            .client
            .runtime_api()
            .messaging_can_sign(at, AccountId32::new(*author), AccountId32::new(*signer))
            .map_err(|_| ChainError)?;
        let mut cache = self.lock();
        if cache.at == at {
            if cache.can_sign.len() >= MAX_CACHE_ENTRIES {
                cache.can_sign.clear();
            }
            cache.can_sign.insert((*author, *signer), allowed);
        }
        Ok(allowed)
    }

    fn messaging_budget(&self, author: &AccountId) -> Result<u64, ChainError> {
        let at = {
            let cache = self.finalized();
            if let Some(&b) = cache.budgets.get(author) {
                return Ok(b);
            }
            cache.at
        };
        let budget = self
            .client
            .runtime_api()
            .messaging_budget(at, AccountId32::new(*author))
            .map_err(|_| ChainError)?;
        let mut cache = self.lock();
        if cache.at == at {
            if cache.budgets.len() >= MAX_CACHE_ENTRIES {
                cache.budgets.clear();
            }
            cache.budgets.insert(*author, budget);
        }
        Ok(budget)
    }

    fn messaging_can_post(
        &self,
        author: &AccountId,
        space: &SpaceId,
        channel_id: u16,
    ) -> Result<bool, ChainError> {
        let (at, netuid) = {
            let cache = self.finalized();
            if !cache.spaces_ok {
                return Err(ChainError);
            }
            let Some(&(netuid, ref chs)) = cache.spaces.get(space) else {
                return Ok(false);
            };
            if !chs.contains(&channel_id) {
                return Ok(false);
            }
            if let Some(&allowed) = cache.can_post.get(&(*author, netuid, channel_id)) {
                return Ok(allowed);
            }
            (cache.at, netuid)
        };
        let allowed = self
            .client
            .runtime_api()
            .messaging_can_post(at, AccountId32::new(*author), netuid, channel_id)
            .map_err(|_| ChainError)?;
        let mut cache = self.lock();
        if cache.at == at {
            if cache.can_post.len() >= MAX_CACHE_ENTRIES {
                cache.can_post.clear();
            }
            cache
                .can_post
                .insert((*author, netuid, channel_id), allowed);
        }
        Ok(allowed)
    }
}
