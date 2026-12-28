#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use crate::{
    Chain, ChainError, ChainSnapshot, Config, SUBSCRIBER_QUEUE_CAP, Store,
    sync::{
        BuildStorageError, MAX_FETCH_HASHES, MAX_RANGE_SPLITS, RangeSession, SyncRequest,
        SyncResponse, full_time_range, handle_request, handle_request_with_limit, split_sync_range,
    },
};
use codec::{DecodeAll, Encode};
use parking_lot::Mutex;
use sp_core::{Pair, ed25519, sr25519};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use subtensor_statement::{
    AccountId, Channel, Filter, Hash, HexBytes32, ModAction, RETENTION_MS, RefusalReason, Scope,
    SpaceId, Statement, StatementBody, StatementSignature, StatementSource, SubmitResult,
    blake2_256,
};

struct MockChain {
    genesis: [u8; 32],
    spaces: Mutex<HashMap<SpaceId, HashSet<u16>>>,
    moderators: Mutex<HashMap<SpaceId, HashSet<AccountId>>>,
    proxies: Mutex<HashMap<AccountId, HashSet<[u8; 32]>>>,
    budgets: Mutex<HashMap<AccountId, u64>>,
    can_post: Mutex<HashSet<(AccountId, SpaceId, u16)>>,
    fail_chain: Mutex<bool>,
}

impl MockChain {
    fn new() -> Self {
        Self {
            genesis: [0x11; 32],
            spaces: Mutex::new(HashMap::new()),
            moderators: Mutex::new(HashMap::new()),
            proxies: Mutex::new(HashMap::new()),
            budgets: Mutex::new(HashMap::new()),
            can_post: Mutex::new(HashSet::new()),
            fail_chain: Mutex::new(false),
        }
    }

    fn register_account(&self, author: AccountId, proxy: [u8; 32], budget: u64) {
        let mut set = HashSet::new();
        if proxy != author {
            set.insert(proxy);
        }
        self.proxies.lock().insert(author, set);
        self.budgets.lock().insert(author, budget);
    }

    fn add_space(&self, space: SpaceId, channels: &[u16], mods: &[AccountId]) {
        self.spaces
            .lock()
            .insert(space, channels.iter().copied().collect());
        self.moderators
            .lock()
            .insert(space, mods.iter().copied().collect());
    }

    fn allow_post(&self, author: AccountId, space: SpaceId, channel_id: u16) {
        self.can_post.lock().insert((author, space, channel_id));
    }

    fn revoke_post(&self, author: AccountId, space: SpaceId, channel_id: u16) {
        self.can_post.lock().remove(&(author, space, channel_id));
    }
}

impl Chain for MockChain {
    fn genesis(&self) -> [u8; 32] {
        self.genesis
    }

    fn snapshot(&self) -> Box<dyn ChainSnapshot + '_> {
        Box::new(self)
    }
}

impl ChainSnapshot for &MockChain {
    fn is_moderator(&self, space: &SpaceId, author: &AccountId) -> Result<bool, ChainError> {
        if !self.spaces.lock().contains_key(space) {
            return Ok(false);
        }
        Ok(self
            .moderators
            .lock()
            .get(space)
            .is_some_and(|m| m.contains(author)))
    }
    fn messaging_can_sign(
        &self,
        author: &AccountId,
        signer: &AccountId,
    ) -> Result<bool, ChainError> {
        if *self.fail_chain.lock() {
            return Err(ChainError);
        }
        if author == signer {
            return Ok(true);
        }
        Ok(self
            .proxies
            .lock()
            .get(author)
            .is_some_and(|set| set.contains(signer)))
    }
    fn messaging_budget(&self, author: &AccountId) -> Result<u64, ChainError> {
        Ok(self.budgets.lock().get(author).copied().unwrap_or(0))
    }
    fn messaging_can_post(
        &self,
        author: &AccountId,
        space: &SpaceId,
        channel_id: u16,
    ) -> Result<bool, ChainError> {
        if !self
            .spaces
            .lock()
            .get(space)
            .is_some_and(|chs| chs.contains(&channel_id))
        {
            return Ok(false);
        }
        Ok(self
            .can_post
            .lock()
            .contains(&(*author, *space, channel_id))
            || self.is_moderator(space, author).unwrap_or(false))
    }
}

fn make_stmt(
    genesis: &[u8; 32],
    pair: &sr25519::Pair,
    author: AccountId,
    scope: Scope,
    channel: Option<Channel>,
    time: u64,
    data: Vec<u8>,
) -> Vec<u8> {
    let body = StatementBody {
        author,
        scope,
        channel,
        time,
        data,
    };
    let msg = Statement::signing_message(genesis, &body);
    let sig = pair.sign(&msg);
    Statement {
        body,
        signer: pair.public().0,
        signature: StatementSignature::Sr25519(sig.0),
    }
    .encode()
}

#[test]
fn per_author_budget_retention_converges_across_random_orders() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let author = [0xA1; 32];
    let pair = sr25519::Pair::from_seed(&[1; 32]);
    let budget: u64 = 1_800;
    chain.register_account(author, pair.public().0, budget);

    let now = 1_800_000_000_000u64;
    let topic = blake2_256(&[b"prop-topic"]);
    let scope = Scope::Private { topic };

    let mut rng_state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u64 = || {
        rng_state = rng_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng_state
    };

    let mut all_raw: Vec<(bool, u64, Hash, Vec<u8>)> = Vec::new();
    for i in 0..12u64 {
        let slotted = i < 2;
        let ch = slotted.then(|| blake2_256(&[b"slot", &i.to_le_bytes()]));
        let payload_len = 50 + (next_u64() % 400) as usize;
        let raw = make_stmt(
            &chain.genesis,
            &pair,
            author,
            scope,
            ch,
            now - 10_000 + i * 500,
            vec![i as u8; payload_len],
        );
        let id = Statement::hash_encoded(&raw);
        all_raw.push((slotted, now - 10_000 + i * 500, id, raw));
    }

    // Exact reference set under `bytes_before < budget`.
    let mut ref_order = all_raw.clone();
    ref_order.sort_by(|a, b| (b.0, b.1, b.2).cmp(&(a.0, a.1, a.2)));
    let mut expected_ids: HashSet<Hash> = HashSet::new();
    let mut bytes_before = 0u64;
    for (_, _, id, raw) in &ref_order {
        if bytes_before < budget {
            expected_ids.insert(*id);
            bytes_before += Statement::effective_size(raw.len()) as u64;
        }
    }
    assert!(!expected_ids.is_empty() && expected_ids.len() < all_raw.len());

    // 10 full parity-db store trials across random arrival permutations.
    for trial in 0..10 {
        let sub = dir.path().join(format!("t{trial}"));
        let store = Store::open(&sub, Config::default(), chain.clone()).unwrap();
        let mut perm = all_raw.clone();
        for i in (1..perm.len()).rev() {
            let j = (next_u64() as usize) % (i + 1);
            perm.swap(i, j);
        }
        for (_, _, _, raw) in &perm {
            let _ = store.submit_bytes_at(raw.clone(), StatementSource::Sync, now);
        }
        let page = store
            .read(&Filter::Scopes {
                scopes: vec![scope],
                authors: None,
                since: None,
                before: None,
                limit: Some(100),
            })
            .unwrap();
        let got: HashSet<Hash> = page
            .statements
            .iter()
            .map(|b| Statement::hash_encoded(&b.0))
            .collect();
        assert_eq!(got, expected_ids, "divergence on DB trial {trial}");
    }
}

#[test]
fn moderation_remove_ban_shared_unban_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let (space_a, space_b) = ([0xAA; 32], [0xBB; 32]);
    let (mod1, mod2, user) = ([0x01; 32], [0x02; 32], [0x03; 32]);
    let p_mod1 = sr25519::Pair::from_seed(&[1; 32]);
    let p_mod2 = sr25519::Pair::from_seed(&[2; 32]);
    let p_user = sr25519::Pair::from_seed(&[3; 32]);

    chain.add_space(space_a, &[0], &[mod1, mod2]);
    chain.add_space(space_b, &[0], &[mod2]);
    chain.register_account(mod1, p_mod1.public().0, 1024 * 1024);
    chain.register_account(mod2, p_mod2.public().0, 1024 * 1024);
    chain.register_account(user, p_user.public().0, 1024 * 1024);
    chain.allow_post(user, space_a, 0);
    chain.allow_post(user, space_b, 0);

    let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
    let now = 1_800_000_000_000u64;

    let msg_a = make_stmt(
        &chain.genesis,
        &p_user,
        user,
        Scope::Public {
            space: space_a,
            channel_id: 0,
        },
        None,
        now,
        b"\x01hello a".to_vec(),
    );
    let msg_b = make_stmt(
        &chain.genesis,
        &p_user,
        user,
        Scope::Public {
            space: space_b,
            channel_id: 0,
        },
        None,
        now,
        b"\x01hello b".to_vec(),
    );
    let id_a = Statement::hash_encoded(&msg_a);
    let id_b = Statement::hash_encoded(&msg_b);

    assert_eq!(
        store.submit_bytes_at(msg_a.clone(), StatementSource::Local, now),
        SubmitResult::New
    );
    assert_eq!(
        store.submit_bytes_at(msg_b.clone(), StatementSource::Local, now),
        SubmitResult::New
    );

    // Cross-space removal does not affect space_b.
    let cross_rm = ModAction::Remove { target: id_b };
    let cross_stmt = make_stmt(
        &chain.genesis,
        &p_mod1,
        mod1,
        Scope::Moderation { space: space_a },
        Some(cross_rm.expected_channel()),
        now + 1,
        cross_rm.encode(),
    );
    assert_eq!(
        store.submit_bytes_at(cross_stmt, StatementSource::Local, now + 1),
        SubmitResult::New
    );
    assert!(store.has_statement_id(&id_b));

    // Same-space removal deletes msg_a and blocks re-admission.
    let rm_a = ModAction::Remove { target: id_a };
    let rm_stmt = make_stmt(
        &chain.genesis,
        &p_mod1,
        mod1,
        Scope::Moderation { space: space_a },
        Some(rm_a.expected_channel()),
        now + 2,
        rm_a.encode(),
    );
    assert_eq!(
        store.submit_bytes_at(rm_stmt, StatementSource::Local, now + 2),
        SubmitResult::New
    );
    assert!(!store.has_statement_id(&id_a));
    assert_eq!(
        store.submit_bytes_at(msg_a, StatementSource::Network, now + 3),
        SubmitResult::Refused(RefusalReason::Removed)
    );

    // Ban blocks posting; shared slot allows mod2 to unban.
    let ban = ModAction::Ban {
        account: user,
        active: true,
    };
    let ban_stmt = make_stmt(
        &chain.genesis,
        &p_mod1,
        mod1,
        Scope::Moderation { space: space_a },
        Some(ban.expected_channel()),
        now + 4,
        ban.encode(),
    );
    assert_eq!(
        store.submit_bytes_at(ban_stmt, StatementSource::Local, now + 4),
        SubmitResult::New
    );

    let msg_a2 = make_stmt(
        &chain.genesis,
        &p_user,
        user,
        Scope::Public {
            space: space_a,
            channel_id: 0,
        },
        None,
        now + 5,
        b"\x01blocked".to_vec(),
    );
    assert_eq!(
        store.submit_bytes_at(msg_a2.clone(), StatementSource::Local, now + 5),
        SubmitResult::Refused(RefusalReason::Banned)
    );

    let unban = ModAction::Ban {
        account: user,
        active: false,
    };
    let unban_stmt = make_stmt(
        &chain.genesis,
        &p_mod2,
        mod2,
        Scope::Moderation { space: space_a },
        Some(unban.expected_channel()),
        now + 6,
        unban.encode(),
    );
    assert_eq!(
        store.submit_bytes_at(unban_stmt, StatementSource::Local, now + 6),
        SubmitResult::New
    );
    assert_eq!(
        store.submit_bytes_at(msg_a2, StatementSource::Local, now + 7),
        SubmitResult::New
    );

    // Re-ban and let the ban expire past RETENTION_MS: ban must NOT outlive its statement.
    let ban2 = make_stmt(
        &chain.genesis,
        &p_mod1,
        mod1,
        Scope::Moderation { space: space_a },
        Some(ban.expected_channel()),
        now + 10,
        ban.encode(),
    );
    assert_eq!(
        store.submit_bytes_at(ban2, StatementSource::Local, now + 10),
        SubmitResult::New
    );
    let after_expiry = now + RETENTION_MS + 1_000;
    store.maintain_at(after_expiry).unwrap();
    let msg_after = make_stmt(
        &chain.genesis,
        &p_user,
        user,
        Scope::Public {
            space: space_a,
            channel_id: 0,
        },
        None,
        after_expiry,
        b"\x01after ban expiry".to_vec(),
    );
    assert_eq!(
        store.submit_bytes_at(msg_after, StatementSource::Local, after_expiry),
        SubmitResult::New
    );
}

#[test]
fn multi_scope_heap_paging_and_empty_author_page_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let (a1, a2) = ([0x11; 32], [0x22; 32]);
    let p1 = sr25519::Pair::from_seed(&[11; 32]);
    let p2 = sr25519::Pair::from_seed(&[22; 32]);
    chain.register_account(a1, p1.public().0, 64 * 1024 * 1024);
    chain.register_account(a2, p2.public().0, 64 * 1024 * 1024);

    let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
    let now = 1_800_000_000_000u64;
    let scopes: Vec<Scope> = (0u8..10)
        .map(|i| Scope::Private {
            topic: blake2_256(&[b"ms", &[i]]),
        })
        .collect();

    let mut expected = HashSet::new();
    for i in 0..120u64 {
        let scope = scopes[(i as usize) % scopes.len()];
        let (author, pair) = if i == 5 { (a2, &p2) } else { (a1, &p1) };
        let raw = make_stmt(
            &chain.genesis,
            pair,
            author,
            scope,
            None,
            now - 1_000 + i / 3,
            i.to_le_bytes().to_vec(),
        );
        expected.insert(Statement::hash_encoded(&raw));
        assert_eq!(
            store.submit_bytes_at(raw, StatementSource::Sync, now),
            SubmitResult::New
        );
    }

    // Page across all 10 scopes with limit = 17: must recover all 120 in strict descending order.
    let mut collected = HashSet::new();
    let mut prev_order: Option<(u64, Hash)> = None;
    let mut cursor: Option<(u64, HexBytes32)> = None;
    loop {
        let page = store
            .read(&Filter::Scopes {
                scopes: scopes.clone(),
                authors: None,
                since: None,
                before: cursor,
                limit: Some(17),
            })
            .unwrap();
        for b in &page.statements {
            let st = Statement::decode_canonical(&b.0).unwrap();
            let id = Statement::hash_encoded(&b.0);
            let ord = (st.body.time, id);
            if let Some(p) = prev_order {
                assert!(ord < p, "page order violated");
            }
            prev_order = Some(ord);
            assert!(collected.insert(id));
        }
        if !page.truncated {
            break;
        }
        cursor = page.next_cursor;
        assert!(cursor.is_some());
    }
    assert_eq!(collected, expected);

    // Filter by rare author a2 across all 10 scopes -> finds exactly the 1 statement.
    let page = store
        .read(&Filter::Scopes {
            scopes,
            authors: Some(vec![HexBytes32(a2)]),
            since: None,
            before: None,
            limit: Some(10),
        })
        .unwrap();
    assert_eq!(page.statements.len(), 1);
    assert!(!page.truncated);
}

#[test]
fn caught_up_watch_and_multi_scope_subscriber_disconnect() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let author = [0x44; 32];
    let pair = sr25519::Pair::from_seed(&[44; 32]);
    chain.register_account(author, pair.public().0, 64 * 1024 * 1024);

    let cfg = Config {
        initially_caught_up: false,
        ..Default::default()
    };
    let store = Store::open(dir.path(), cfg, chain.clone()).unwrap();
    // No receivers exist yet: `set_caught_up` must still store the updated value via `send_replace`.
    assert!(!*store.caught_up_receiver().borrow());
    store.set_caught_up(true);
    assert!(*store.caught_up_receiver().borrow());
    store.set_caught_up(false);
    assert!(!*store.caught_up_receiver().borrow());

    let s1 = Scope::Private {
        topic: blake2_256(&[b"sub1"]),
    };
    let s2 = Scope::Private {
        topic: blake2_256(&[b"sub2"]),
    };
    let s_other = Scope::Private {
        topic: blake2_256(&[b"sub-unrelated"]),
    };
    let filter = Filter::Scopes {
        scopes: vec![s1, s2],
        authors: None,
        since: None,
        before: None,
        limit: Some(10),
    };
    let (_, mut sub_slow) = store.subscribe(&filter).unwrap();
    let (_, mut sub_quiet) = store
        .subscribe(&Filter::Scopes {
            scopes: vec![s2],
            authors: None,
            since: None,
            before: None,
            limit: Some(10),
        })
        .unwrap();
    assert_eq!(store.live_hub.active_count(), 2);

    let now = 1_800_000_000_000u64;
    // Unrelated scope traffic never touches or lags subscribers on s1/s2.
    for i in 0..=(SUBSCRIBER_QUEUE_CAP as u64) {
        let raw = make_stmt(
            &chain.genesis,
            &pair,
            author,
            s_other,
            None,
            now - 20_000 + i,
            i.to_le_bytes().to_vec(),
        );
        assert_eq!(
            store.submit_bytes_at(raw, StatementSource::Sync, now),
            SubmitResult::New
        );
    }
    assert!(matches!(
        sub_quiet.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));

    // Overflow sub_slow's matching queue -> sub_slow is unregistered and closes after buffered items,
    // while sub_quiet stays live.
    for i in 0..=(SUBSCRIBER_QUEUE_CAP as u64) {
        let raw = make_stmt(
            &chain.genesis,
            &pair,
            author,
            s1,
            None,
            now - 10_000 + i,
            i.to_le_bytes().to_vec(),
        );
        assert_eq!(
            store.submit_bytes_at(raw, StatementSource::Sync, now),
            SubmitResult::New
        );
    }
    assert_eq!(store.live_hub.active_count(), 1);
    for _ in 0..SUBSCRIBER_QUEUE_CAP {
        assert!(sub_slow.try_recv().is_ok());
    }
    assert!(matches!(
        sub_slow.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    ));

    let raw_s2 = make_stmt(
        &chain.genesis,
        &pair,
        author,
        s2,
        None,
        now,
        b"after-overflow".to_vec(),
    );
    assert_eq!(
        store.submit_bytes_at(raw_s2.clone(), StatementSource::Sync, now),
        SubmitResult::New
    );
    let item = sub_quiet
        .try_recv()
        .expect("unaffected subscriber receives s2");
    assert_eq!(item.as_ref(), raw_s2.as_slice());

    drop(sub_slow);
    drop(sub_quiet);
    assert_eq!(store.live_hub.active_count(), 0);
}

#[test]
fn rpc_subscription_tracker_enforces_per_connection_and_global_limits() {
    use crate::rpc::SubTracker;
    use jsonrpsee::ConnectionId;
    use parking_lot::Mutex;

    let tracker = Arc::new(Mutex::new(SubTracker::default()));
    // Limits: max_subs=3, max_subs_per_conn=2, max_keys=10, max_keys_per_conn=6.
    let g1 = SubTracker::try_acquire(&tracker, ConnectionId(1), 4, 3, 2, 10, 6).unwrap();
    // Connection 1 cannot exceed per-connection key budget (4 + 3 > 6).
    assert!(SubTracker::try_acquire(&tracker, ConnectionId(1), 3, 3, 2, 10, 6).is_err());
    let g2 = SubTracker::try_acquire(&tracker, ConnectionId(1), 2, 3, 2, 10, 6).unwrap();
    // Connection 1 hits per-connection sub cap (2) while global caps still allow connection 2.
    assert!(SubTracker::try_acquire(&tracker, ConnectionId(1), 1, 3, 2, 10, 6).is_err());
    let g3 = SubTracker::try_acquire(&tracker, ConnectionId(2), 4, 3, 2, 10, 6).unwrap();
    // Global caps (3 subs, 10 keys) now block connection 3.
    assert!(SubTracker::try_acquire(&tracker, ConnectionId(3), 1, 3, 2, 10, 6).is_err());
    drop(g1);
    let g4 = SubTracker::try_acquire(&tracker, ConnectionId(1), 2, 3, 2, 10, 6).unwrap();
    drop((g2, g3, g4));
    assert!(tracker.lock().is_empty());
}

#[test]
fn replayed_superseded_records_do_not_drain_author_token_bucket() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let author = [0x55; 32];
    let pair = sr25519::Pair::from_seed(&[55; 32]);
    let budget = 256 * 1024;
    chain.register_account(author, pair.public().0, budget);

    let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
    let now = 1_800_000_000_000u64;
    let scope = Scope::Private {
        topic: blake2_256(&[b"replay-test"]),
    };
    let slot = blake2_256(&[b"slot"]);

    let old_rec = make_stmt(
        &chain.genesis,
        &pair,
        author,
        scope,
        Some(slot),
        now - 5_000,
        vec![0xAA; 30 * 1024],
    );
    let new_rec = make_stmt(
        &chain.genesis,
        &pair,
        author,
        scope,
        Some(slot),
        now,
        vec![0xBB; 30 * 1024],
    );
    assert_eq!(
        store.submit_bytes_at(new_rec, StatementSource::Local, now),
        SubmitResult::New
    );

    // Replay the 30 KiB superseded record 50 times (1.5 MiB >> 256 KiB budget).
    for _ in 0..50 {
        assert_eq!(
            store.submit_bytes_at(old_rec.clone(), StatementSource::Network, now),
            SubmitResult::Refused(RefusalReason::Superseded)
        );
    }

    // Author's own fresh posts must still succeed without being rate-limited.
    for i in 0..20u64 {
        let post = make_stmt(
            &chain.genesis,
            &pair,
            author,
            scope,
            None,
            now + i,
            vec![i as u8; 1024],
        );
        assert_eq!(
            store.submit_bytes_at(post, StatementSource::Local, now + i),
            SubmitResult::New
        );
    }
}

#[test]
fn expiry_archive_cursor_and_chain_sweep() {
    let chain = Arc::new(MockChain::new());
    let space = [0xCC; 32];
    let author = [0x66; 32];
    let pair = sr25519::Pair::from_seed(&[66; 32]);
    let pair2 = sr25519::Pair::from_seed(&[67; 32]);
    chain.add_space(space, &[0], &[]);
    chain.register_account(author, pair.public().0, 1024 * 1024);
    chain.allow_post(author, space, 0);

    let now = 1_800_000_000_000u64;

    // 1. Archive node retains expired statements past 30 days while aging them out of quota.
    {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            archive: true,
            ..Default::default()
        };
        let store = Store::open(dir.path(), cfg, chain.clone()).unwrap();
        let raw = make_stmt(
            &chain.genesis,
            &pair,
            author,
            Scope::Public {
                space,
                channel_id: 0,
            },
            None,
            now,
            b"\x01archived".to_vec(),
        );
        let id = Statement::hash_encoded(&raw);
        assert_eq!(
            store.submit_bytes_at(raw, StatementSource::Local, now),
            SubmitResult::New
        );
        store.maintain_at(now + RETENTION_MS + 10_000).unwrap();
        assert!(store.has_statement_id(&id));
    }

    // 2. PostRule revocation and key rotation sweep remove affected statements.
    {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
        let pub_stmt = make_stmt(
            &chain.genesis,
            &pair,
            author,
            Scope::Public {
                space,
                channel_id: 0,
            },
            None,
            now,
            b"\x01pub".to_vec(),
        );
        let priv_stmt = make_stmt(
            &chain.genesis,
            &pair,
            author,
            Scope::Private {
                topic: blake2_256(&[b"priv"]),
            },
            None,
            now,
            b"\x01priv".to_vec(),
        );
        let pub_id = Statement::hash_encoded(&pub_stmt);
        let priv_id = Statement::hash_encoded(&priv_stmt);
        assert_eq!(
            store.submit_bytes_at(pub_stmt, StatementSource::Local, now),
            SubmitResult::New
        );
        assert_eq!(
            store.submit_bytes_at(priv_stmt, StatementSource::Local, now),
            SubmitResult::New
        );

        // Revoking PostRule drops only the public statement.
        chain.revoke_post(author, space, 0);
        store.maintain_at(now + 1000).unwrap();
        assert!(!store.has_statement_id(&pub_id));
        assert!(store.has_statement_id(&priv_id));

        // Rotating key drops the remaining private statement signed by the old key.
        chain.register_account(author, pair2.public().0, 1024 * 1024);
        store.maintain_at(now + 2000).unwrap();
        assert!(!store.has_statement_id(&priv_id));
    }
}

#[test]
fn full_store_trims_unfunded_then_largest_authors_and_recovers() {
    let now = 1_800_000_000_000u64;
    let scope = Scope::Private {
        topic: blake2_256(&[b"cap"]),
    };
    for archive in [false, true] {
        let chain = Arc::new(MockChain::new());
        let accounts = [[0x71; 32], [0x72; 32], [0x73; 32]];
        let pairs = [71, 72, 73].map(|seed| sr25519::Pair::from_seed(&[seed; 32]));
        let [small, large, unfunded] = [0, 1, 2];
        for (account, pair) in accounts.iter().zip(&pairs) {
            chain.register_account(*account, pair.public().0, 1024 * 1024);
        }
        let stmt = |who: usize, time| {
            let data = vec![0; 200];
            make_stmt(
                &chain.genesis,
                &pairs[who],
                accounts[who],
                scope,
                None,
                time,
                data,
            )
        };
        let size = Statement::effective_size(stmt(small, now).len()) as u64;

        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            archive,
            max_store_bytes: 8 * size,
            ..Default::default()
        };
        let store = Store::open(dir.path(), cfg, chain.clone()).unwrap();
        let submit = |raw: &Vec<u8>, at| {
            let res = store.submit_bytes_at(raw.clone(), StatementSource::Local, at);
            assert_eq!(res, SubmitResult::New);
        };
        let has = |raw: &Vec<u8>| store.has_statement_id(&Statement::hash_encoded(raw));
        let cap = || {
            let status = store.status(Some(accounts[large])).unwrap();
            status.account.unwrap().budget_bytes
        };

        // A store at its limit keeps everything: statements past the active window do not count,
        // and an account that lost its budget keeps what it stored.
        let old = stmt(large, now - RETENTION_MS);
        submit(&old, now - RETENTION_MS);
        let lost = stmt(unfunded, now + 20);
        let smalls = [1, 2].map(|i| stmt(small, now + i));
        let larges: Vec<_> = (3..11).map(|i| stmt(large, now + i)).collect();
        for raw in smalls.iter().chain(&larges[..5]).chain([&lost]) {
            submit(raw, now);
        }
        chain.budgets.lock().insert(accounts[unfunded], 0);
        store.maintain_at(now + 1).unwrap();
        assert_eq!(cap(), 8 * size);
        assert_eq!(has(&old), archive);
        assert!(has(&lost) && smalls.iter().chain(&larges[..5]).all(has));

        // Over the limit, the account without a budget goes first and nobody else is trimmed.
        submit(&larges[5], now);
        store.maintain_at(now + 1).unwrap();
        assert_eq!(cap(), 8 * size);
        assert!(!has(&lost) && smalls.iter().chain(&larges[..6]).all(has));

        // Still over the limit, only the largest account loses its oldest statements.
        submit(&larges[6], now);
        store.maintain_at(now + 1).unwrap();
        assert!(cap() > 5 * size && cap() <= 6 * size);
        assert!(!has(&larges[0]) && smalls.iter().chain(&larges[1..7]).all(has));
        assert_eq!(has(&old), archive);

        // A trimmed statement stays out when a peer offers it again, while new posts still land.
        assert_eq!(
            store.submit_bytes_at(larges[0].clone(), StatementSource::Sync, now),
            SubmitResult::Refused(RefusalReason::BudgetExceeded)
        );
        submit(&larges[7], now);
        assert!(!has(&larges[1]) && smalls.iter().chain(&larges[2..]).all(has));

        // The cap holds while the store is nearly full and rises once there is room.
        let lowered = cap();
        store.maintain_at(now + 1).unwrap();
        assert_eq!(cap(), lowered);
        store.maintain_at(now + RETENTION_MS + 9).unwrap();
        assert!(cap() > lowered);
    }
}

#[test]
fn token_bucket_refills_over_retention_and_skips_catch_up_history() {
    let mut ingress = crate::IngressState::default();
    let (key, budget) = ((b'A', [0x81; 32]), 64 * 1024 * 1024);
    assert_eq!(ingress.bucket_tokens(key, 0, 0, 0), None);
    let full = ingress.bucket_tokens(key, budget, 0, 0).unwrap();
    assert_eq!(
        ingress.bucket_tokens(key, budget, 0, full as usize),
        Some(0)
    );
    assert_eq!(ingress.bucket_tokens(key, budget, 0, 256), None);
    assert_eq!(
        ingress.bucket_tokens(key, budget, RETENTION_MS / 2, 0),
        Some(budget / 2)
    );

    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let pair = sr25519::Pair::from_seed(&[82; 32]);
    let author = pair.public().0;
    chain.register_account(author, author, 1024 * 1024);
    let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
    let scope = Scope::Private { topic: [0x82; 32] };
    let tokens = || {
        let status = store.status(Some(author)).unwrap();
        status.account.unwrap().token_bucket_bytes
    };
    let full = tokens();
    let now = crate::now_ms();
    for (caught_up, time) in [(false, now), (true, now + 1)] {
        store.set_caught_up(caught_up);
        let data = vec![0; 16 * 1024 - 256];
        let raw = make_stmt(&chain.genesis, &pair, author, scope, None, time, data);
        assert_eq!(
            store.submit_bytes_at(raw, StatementSource::Sync, now),
            SubmitResult::New
        );
        assert_eq!(tokens() < full, caught_up);
    }

    // Maintenance keeps a used bucket and drops it once it is full again.
    store.maintain_at(now + 1).unwrap();
    assert!(tokens() < full);
    store.maintain_at(now + RETENTION_MS).unwrap();
    assert!(store.ingress.lock().full_at.is_empty());
}

#[test]
fn negentropy_per_round_sync_transfers_same_millisecond_statements() {
    let dir1 = tempfile::tempdir().unwrap();
    let dir2 = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let author = [0x09; 32];
    let pair = sr25519::Pair::from_seed(&[9; 32]);
    chain.register_account(author, pair.public().0, 64 * 1024 * 1024);

    let store1 = Store::open(dir1.path(), Config::default(), chain.clone()).unwrap();
    let store2 = Store::open(dir2.path(), Config::default(), chain.clone()).unwrap();
    let scope = Scope::Private {
        topic: blake2_256(&[b"same-ms"]),
    };
    let now = 1_800_000_000_000u64;

    let mut expected = HashSet::new();
    // More ids than fit in one reply frame.
    for i in 0..3_000u32 {
        let raw = make_stmt(
            &chain.genesis,
            &pair,
            author,
            scope,
            None,
            now,
            i.to_le_bytes().to_vec(),
        );
        expected.insert(Statement::hash_encoded(&raw));
        assert_eq!(
            store1.submit_bytes_at(raw, StatementSource::Sync, now),
            SubmitResult::New
        );
    }

    let (min, max) = full_time_range(now, now);
    let (mut sess, mut msg) = RangeSession::start(&store2, min, max).unwrap();
    let mut learned = Vec::new();
    loop {
        let req = SyncRequest::Reconcile { min, max, msg }.encode();
        let raw_resp = handle_request(&store1, &req).unwrap();
        let SyncResponse::Reconcile { msg: reply } =
            SyncResponse::decode_all(&mut raw_resp.as_slice()).unwrap()
        else {
            panic!("expected reconcile reply");
        };
        let (next, round_need) = sess.step(&reply).unwrap();
        learned.extend(round_need);
        match next {
            Some(m) => msg = m,
            None => break,
        }
    }
    assert_eq!(learned.len(), expected.len());
    for hashes in learned.chunks(MAX_FETCH_HASHES) {
        let req = SyncRequest::Fetch {
            hashes: hashes.to_vec(),
        }
        .encode();
        let raw_resp = handle_request(&store1, &req).unwrap();
        let SyncResponse::Fetch { items } =
            SyncResponse::decode_all(&mut raw_resp.as_slice()).unwrap()
        else {
            panic!("expected fetch reply");
        };
        for raw in items.into_iter().flatten() {
            assert_eq!(
                store2.submit_bytes_at(raw, StatementSource::Sync, now),
                SubmitResult::New
            );
        }
    }
    for id in expected {
        assert!(store2.has_statement_id(&id));
    }
}

#[test]
fn dense_range_enforces_entry_cap_and_subdivides_same_millisecond() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let author = [0x45; 32];
    let pair = sr25519::Pair::from_seed(&[45; 32]);
    chain.register_account(author, pair.public().0, 1024 * 1024);

    let store1 = Store::open(&dir.path().join("s1"), Config::default(), chain.clone()).unwrap();
    let store2 = Store::open(&dir.path().join("s2"), Config::default(), chain.clone()).unwrap();
    let now = 1_800_000_000_000u64;
    let scope = Scope::Private {
        topic: blake2_256(&[b"dense-sync"]),
    };

    // Insert 40 statements sharing the exact same millisecond `now`.
    let mut expected = HashSet::new();
    for i in 0..40u32 {
        let raw = make_stmt(
            &chain.genesis,
            &pair,
            author,
            scope,
            None,
            now,
            i.to_le_bytes().to_vec(),
        );
        expected.insert(Statement::hash_encoded(&raw));
        assert_eq!(
            store1.submit_bytes_at(raw, StatementSource::Sync, now),
            SubmitResult::New
        );
    }

    let (full_min, full_max) = full_time_range(now, now);
    let cap = 8usize;

    // 1. Bounded DB iteration stops at `cap` without materializing the full range.
    let mut visited = 0usize;
    let complete = store1
        .visit_time_range(full_min, full_max, cap, |_, _| {
            visited += 1;
            Ok(())
        })
        .unwrap();
    assert!(!complete);
    assert_eq!(visited, cap);

    // 2. Initiator and responder both reject oversized snapshots explicitly.
    assert_eq!(
        RangeSession::start_with_limit(&store1, full_min, full_max, cap).err(),
        Some(BuildStorageError::RangeTooLarge)
    );
    let (_, probe_msg) = RangeSession::start_with_limit(&store2, full_min, full_max, cap).unwrap();
    let probe_req = SyncRequest::Reconcile {
        min: full_min,
        max: full_max,
        msg: probe_msg,
    }
    .encode();
    let probe_resp = handle_request_with_limit(&store1, &probe_req, cap).unwrap();
    assert_eq!(
        SyncResponse::decode_all(&mut probe_resp.as_slice()).unwrap(),
        SyncResponse::RangeTooLarge
    );

    // 3. Same-millisecond hash subdivision converges all 40 statements under the 8-item cap.
    let mut stack = vec![(full_min, full_max)];
    let mut splits = 0usize;
    while let Some((lo, hi)) = stack.pop() {
        let Ok((mut sess, mut msg)) = RangeSession::start_with_limit(&store2, lo, hi, cap) else {
            panic!("empty/partial local store exceeded cap");
        };
        let mut need_split = false;
        let mut learned = Vec::new();
        loop {
            let req = SyncRequest::Reconcile {
                min: lo,
                max: hi,
                msg,
            }
            .encode();
            let raw_resp = handle_request_with_limit(&store1, &req, cap).unwrap();
            match SyncResponse::decode_all(&mut raw_resp.as_slice()).unwrap() {
                SyncResponse::RangeTooLarge => {
                    need_split = true;
                    break;
                }
                SyncResponse::Reconcile { msg: reply } => {
                    let (next, round_need) = sess.step(&reply).unwrap();
                    learned.extend(round_need);
                    match next {
                        Some(m) => msg = m,
                        None => break,
                    }
                }
                SyncResponse::Fetch { .. } => panic!("unexpected fetch reply"),
            }
        }
        if need_split {
            splits += 1;
            assert!(splits <= MAX_RANGE_SPLITS);
            let (left, right) = split_sync_range(lo, hi).expect("same-ms hash range splits");
            stack.push(right);
            stack.push(left);
            continue;
        }
        if !learned.is_empty() {
            let raw_fetch = handle_request_with_limit(
                &store1,
                &SyncRequest::Fetch { hashes: learned }.encode(),
                cap,
            )
            .unwrap();
            let SyncResponse::Fetch { items } =
                SyncResponse::decode_all(&mut raw_fetch.as_slice()).unwrap()
            else {
                panic!("expected fetch reply");
            };
            for raw in items.into_iter().flatten() {
                assert_eq!(
                    store2.submit_bytes_at(raw, StatementSource::Sync, now),
                    SubmitResult::New
                );
            }
        }
    }
    assert!(splits > 0);
    for id in &expected {
        assert!(store2.has_statement_id(id));
    }

    // 4. Split boundary invariants: adjacent hashes split to singletons; singletons do not split.
    let a = [0x00; 32];
    let mut b = [0x00; 32];
    b[31] = 1;
    let ((l0, l1), (r0, r1)) = split_sync_range((now, a), (now, b)).unwrap();
    assert_eq!((l0, l1), ((now, a), (now, a)));
    assert_eq!((r0, r1), ((now, b), (now, b)));
    assert!(split_sync_range((now, a), (now, a)).is_none());
}

#[test]
fn filter_authors_public_only_live_follow_and_status() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let (a1, a2) = ([0x31; 32], [0x32; 32]);
    let p1 = sr25519::Pair::from_seed(&[31; 32]);
    let p2 = sr25519::Pair::from_seed(&[32; 32]);
    chain.register_account(a1, p1.public().0, 1024 * 1024);
    chain.register_account(a2, p2.public().0, 1024 * 1024);
    let space1 = blake2_256(&[b"space1"]);
    let space2 = blake2_256(&[b"space2"]);
    chain.add_space(space1, &[0, 1], &[]);
    chain.add_space(space2, &[0], &[]);
    chain.allow_post(a1, space1, 0);
    chain.allow_post(a1, space2, 0);
    chain.allow_post(a2, space1, 0);

    let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
    let now = 1_800_000_000_000u64;

    // Public posts from a1 across two spaces + a private statement that must NEVER leak.
    let pub1 = make_stmt(
        &chain.genesis,
        &p1,
        a1,
        Scope::Public {
            space: space1,
            channel_id: 0,
        },
        None,
        now,
        b"\x01pub-space1".to_vec(),
    );
    let priv1 = make_stmt(
        &chain.genesis,
        &p1,
        a1,
        Scope::Private {
            topic: blake2_256(&[b"dm"]),
        },
        None,
        now + 1,
        b"\x01secret-dm".to_vec(),
    );
    let pub2 = make_stmt(
        &chain.genesis,
        &p1,
        a1,
        Scope::Public {
            space: space2,
            channel_id: 0,
        },
        None,
        now + 2,
        b"\x01pub-space2".to_vec(),
    );
    let pub_other = make_stmt(
        &chain.genesis,
        &p2,
        a2,
        Scope::Public {
            space: space1,
            channel_id: 0,
        },
        None,
        now + 3,
        b"\x01other".to_vec(),
    );
    for s in [&pub1, &priv1, &pub2, &pub_other] {
        assert_eq!(
            store.submit_bytes_at(s.clone(), StatementSource::Local, now + 5),
            SubmitResult::New
        );
    }

    // Filter::Authors returns only a1's public statements newest-first, never private.
    let flt = Filter::Authors {
        authors: vec![HexBytes32(a1)],
        since: None,
        before: None,
        limit: Some(10),
    };
    let page = store.read(&flt).unwrap();
    assert_eq!(page.statements.len(), 2);
    assert_eq!(page.statements[0].0, pub2);
    assert_eq!(page.statements[1].0, pub1);
    assert!(!page.truncated);

    // Accelerated Filter::Scopes + small authors matches only space1 for a1.
    let scoped = store
        .read(&Filter::Scopes {
            scopes: vec![Scope::Public {
                space: space1,
                channel_id: 0,
            }],
            authors: Some(vec![HexBytes32(a1)]),
            since: None,
            before: None,
            limit: Some(10),
        })
        .unwrap();
    assert_eq!(scoped.statements.len(), 1);
    assert_eq!(scoped.statements[0].0, pub1);

    // Live subscription via Filter::Authors delivers public posts only (ignores private).
    let (init_page, mut sub) = store.subscribe(&flt).unwrap();
    assert_eq!(init_page.statements.len(), 2);
    let priv_live = make_stmt(
        &chain.genesis,
        &p1,
        a1,
        Scope::Private {
            topic: blake2_256(&[b"dm"]),
        },
        None,
        now + 10,
        b"\x01secret-live".to_vec(),
    );
    let pub_live = make_stmt(
        &chain.genesis,
        &p1,
        a1,
        Scope::Public {
            space: space2,
            channel_id: 0,
        },
        None,
        now + 11,
        b"\x01pub-live".to_vec(),
    );
    assert_eq!(
        store.submit_bytes_at(priv_live, StatementSource::Local, now + 11),
        SubmitResult::New
    );
    assert_eq!(
        store.submit_bytes_at(pub_live.clone(), StatementSource::Local, now + 11),
        SubmitResult::New
    );
    let matched: Vec<Vec<u8>> = std::iter::from_fn(|| sub.try_recv().ok())
        .map(|raw| raw.to_vec())
        .collect();
    assert_eq!(matched, vec![pub_live]);

    // Status reports archive flag, global bytes, and per-account quota/token bucket.
    let st = store.status(Some(a1)).unwrap();
    assert!(!st.archive);
    assert!(st.global_bytes > 0);
    let acc = st.account.unwrap();
    assert_eq!(acc.budget_bytes, 1024 * 1024);
    assert!(acc.used_bytes > 0);
    assert_eq!(acc.remaining_bytes, acc.budget_bytes - acc.used_bytes);
    assert!(acc.token_bucket_bytes > 0);

    // Direct ed25519 wallet signing (`author == signer`) works with zero proxy setup.
    let ed_pair = ed25519::Pair::from_seed(&[91; 32]);
    let ed_author = ed_pair.public().0;
    chain.budgets.lock().insert(ed_author, 512 * 1024);
    chain.allow_post(ed_author, space1, 0);
    let ed_body = StatementBody {
        author: ed_author,
        scope: Scope::Public {
            space: space1,
            channel_id: 0,
        },
        channel: None,
        time: now + 12,
        data: b"\x01ed25519-direct".to_vec(),
    };
    let ed_msg = Statement::signing_message(&chain.genesis, &ed_body);
    let ed_stmt = Statement {
        body: ed_body,
        signer: ed_author,
        signature: StatementSignature::Ed25519(ed_pair.sign(&ed_msg).0),
    };
    assert_eq!(
        store.submit_bytes_at(ed_stmt.encode(), StatementSource::Local, now + 12),
        SubmitResult::New
    );

    // Chain runtime errors surface as InternalError rather than Unauthorized.
    *chain.fail_chain.lock() = true;
    let err_stmt = make_stmt(
        &chain.genesis,
        &p1,
        a1,
        Scope::Public {
            space: space1,
            channel_id: 0,
        },
        None,
        now + 13,
        b"\x01chain-err".to_vec(),
    );
    assert_eq!(
        store.submit_bytes_at(err_stmt, StatementSource::Local, now + 13),
        SubmitResult::InternalError
    );
    *chain.fail_chain.lock() = false;
}

#[test]
fn read_scan_cap_sets_truncated_on_empty_page() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Arc::new(MockChain::new());
    let pair = sr25519::Pair::from_seed(&[77; 32]);
    let author = pair.public().0;
    let other_author = [0x88; 32];
    let space = [0x55; 32];
    chain.register_account(author, pair.public().0, 128 * 1024 * 1024);
    chain.add_space(space, &[0], &[]);
    chain.allow_post(author, space, 0);

    let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
    let now = 1_800_000_000_000u64;
    // Insert > MAX_SCAN_ENTRIES statements by `author` so scanning for `other_author` hits
    // the scan cap with zero matching statements and still returns `truncated: true`.
    let total = crate::MAX_SCAN_ENTRIES as u64 + 5;
    for i in 0..total {
        let raw = make_stmt(
            &chain.genesis,
            &pair,
            author,
            Scope::Public {
                space,
                channel_id: 0,
            },
            None,
            now + i,
            i.to_le_bytes().to_vec(),
        );
        assert_eq!(
            store.submit_bytes_at(raw, StatementSource::Sync, now + i),
            SubmitResult::New
        );
    }

    // Use a large authors filter (> MAX_ACCEL_AUTHORS) so the scan goes through COL_BY_SCOPE.
    let mut filter_authors: Vec<HexBytes32> =
        (0..20u8).map(|k| HexBytes32([0x90 + k; 32])).collect();
    filter_authors[0] = HexBytes32(other_author);
    let page = store
        .read(&Filter::Scopes {
            scopes: vec![Scope::Public {
                space,
                channel_id: 0,
            }],
            authors: Some(filter_authors),
            since: None,
            before: None,
            limit: Some(10),
        })
        .unwrap();
    assert!(page.statements.is_empty());
    assert!(page.truncated);
    assert!(page.next_cursor.is_some());
}

#[test]
fn admission_pins_single_finalized_snapshot() {
    use std::sync::atomic::{AtomicU64, Ordering};

    struct SteppingChain {
        genesis: [u8; 32],
        finalized: AtomicU64,
        author: AccountId,
        delegate: AccountId,
        space: SpaceId,
    }

    struct SteppingSnapshot<'a> {
        chain: &'a SteppingChain,
        at: u64,
    }

    impl Chain for SteppingChain {
        fn genesis(&self) -> [u8; 32] {
            self.genesis
        }

        fn snapshot(&self) -> Box<dyn ChainSnapshot + '_> {
            let at = self.finalized.load(Ordering::SeqCst);
            Box::new(SteppingSnapshot { chain: self, at })
        }
    }

    impl ChainSnapshot for SteppingSnapshot<'_> {
        fn is_moderator(&self, space: &SpaceId, author: &AccountId) -> Result<bool, ChainError> {
            // Author becomes moderator only at block >= 1.
            Ok(self.at >= 1 && *space == self.chain.space && *author == self.chain.author)
        }

        fn messaging_can_sign(
            &self,
            author: &AccountId,
            signer: &AccountId,
        ) -> Result<bool, ChainError> {
            // Advance finality while admission is in flight: block 1 revokes the delegate
            // and grants posting + moderator rights to the author simultaneously.
            if self.at == 0 {
                self.chain.finalized.store(1, Ordering::SeqCst);
            }
            if *author != self.chain.author {
                return Ok(false);
            }
            if *signer == self.chain.author {
                return Ok(true);
            }
            // Delegate is valid only at block 0.
            Ok(self.at == 0 && *signer == self.chain.delegate)
        }

        fn messaging_budget(&self, author: &AccountId) -> Result<u64, ChainError> {
            Ok(if *author == self.chain.author {
                1024 * 1024
            } else {
                0
            })
        }

        fn messaging_can_post(
            &self,
            author: &AccountId,
            space: &SpaceId,
            channel_id: u16,
        ) -> Result<bool, ChainError> {
            // Author gains posting rights only at block >= 1.
            Ok(self.at >= 1
                && *author == self.chain.author
                && *space == self.chain.space
                && channel_id == 0)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let author_pair = sr25519::Pair::from_seed(&[0x71; 32]);
    let delegate_pair = sr25519::Pair::from_seed(&[0x72; 32]);
    let author = author_pair.public().0;
    let delegate = delegate_pair.public().0;
    let space = [0x88; 32];
    let chain = Arc::new(SteppingChain {
        genesis: [0x11; 32],
        finalized: AtomicU64::new(0),
        author,
        delegate,
        space,
    });
    let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
    let t = 1_700_000_000_000u64;

    // Public post signed by delegate: block 0 allows delegate but not posting; block 1 allows
    // posting but revokes delegate. Finality advances mid-admission; snapshot stays on block 0.
    let post = make_stmt(
        &chain.genesis,
        &delegate_pair,
        author,
        Scope::Public {
            space,
            channel_id: 0,
        },
        None,
        t,
        b"split-block post".to_vec(),
    );
    assert_eq!(
        store.submit_bytes_at(post, StatementSource::Local, t),
        SubmitResult::Refused(RefusalReason::Unauthorized)
    );
    assert_eq!(chain.finalized.load(Ordering::SeqCst), 1);

    // Same check for moderation: reset to block 0 so delegate passes can_sign while block 1
    // promotes author to moderator and revokes delegate.
    chain.finalized.store(0, Ordering::SeqCst);
    let mod_action = ModAction::Ban {
        account: [0x99; 32],
        active: true,
    };
    let mod_stmt = make_stmt(
        &chain.genesis,
        &delegate_pair,
        author,
        Scope::Moderation { space },
        Some(mod_action.expected_channel()),
        t,
        mod_action.encode(),
    );
    assert_eq!(
        store.submit_bytes_at(mod_stmt, StatementSource::Local, t),
        SubmitResult::Refused(RefusalReason::Unauthorized)
    );
    assert_eq!(chain.finalized.load(Ordering::SeqCst), 1);

    // Fresh admission at block 1 with the author's own key succeeds.
    let direct_post = make_stmt(
        &chain.genesis,
        &author_pair,
        author,
        Scope::Public {
            space,
            channel_id: 0,
        },
        None,
        t,
        b"valid block-1 post".to_vec(),
    );
    assert_eq!(
        store.submit_bytes_at(direct_post, StatementSource::Local, t),
        SubmitResult::New
    );
}

#[test]
fn quota_aging_debits_each_statement_once_across_batches() {
    let chain = Arc::new(MockChain::new());
    let pair = sr25519::Pair::from_seed(&[0x61; 32]);
    let author = pair.public().0;
    chain.register_account(author, author, 1024 * 1024);
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), Config::default(), chain.clone()).unwrap();
    let now = 1_800_000_000_000u64;
    let used = || {
        store
            .status(Some(author))
            .unwrap()
            .account
            .unwrap()
            .used_bytes
    };

    let mut size = 0;
    for (i, time) in [now; 600].into_iter().chain([now + 1, now + 9]).enumerate() {
        let topic = Scope::Private { topic: [0x62; 32] };
        let raw = make_stmt(
            &chain.genesis,
            &pair,
            author,
            topic,
            None,
            time,
            vec![i as u8; 4 + i / 256],
        );
        size = Statement::effective_size(raw.len()) as u64;
        assert_eq!(
            store.submit_bytes_at(raw, StatementSource::Local, time),
            SubmitResult::New
        );
    }

    // The first batch takes every statement of its last timestamp, so stopping here loses nothing.
    assert!(store.advance_quota_cursor(now + 5).unwrap());
    assert_eq!(used(), 2 * size);
    assert!(!store.advance_quota_cursor(now + 5).unwrap());
    assert_eq!(used(), size);
}

#[test]
fn archive_preserves_dissolved_and_extended_retention_ages_quota_before_expiry() {
    let space = [0xD1; 32];
    let author_pair = sr25519::Pair::from_seed(&[0x51; 32]);
    let proxy_pair = sr25519::Pair::from_seed(&[0x52; 32]);
    let mod_pair = sr25519::Pair::from_seed(&[0x53; 32]);
    let author = author_pair.public().0;
    let moderator = mod_pair.public().0;
    let now = 1_800_000_000_000u64;

    // 1. Archive node preserves admitted posts across subnet dissolution, proxy rotation, and
    // unstaking (even within 30 days), while honoring explicit `Remove` and keeping its tombstone.
    {
        let chain = Arc::new(MockChain::new());
        chain.add_space(space, &[0], &[moderator]);
        chain.register_account(author, proxy_pair.public().0, 1024 * 1024);
        chain.register_account(moderator, moderator, 1024 * 1024);
        chain.allow_post(author, space, 0);

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            Config {
                archive: true,
                ..Default::default()
            },
            chain.clone(),
        )
        .unwrap();

        let kept = make_stmt(
            &chain.genesis,
            &proxy_pair,
            author,
            Scope::Public {
                space,
                channel_id: 0,
            },
            None,
            now,
            b"kept history".to_vec(),
        );
        let removed = make_stmt(
            &chain.genesis,
            &proxy_pair,
            author,
            Scope::Public {
                space,
                channel_id: 0,
            },
            None,
            now + 1,
            b"explicitly removed".to_vec(),
        );
        let kept_id = Statement::hash_encoded(&kept);
        let removed_id = Statement::hash_encoded(&removed);
        assert_eq!(
            store.submit_bytes_at(kept, StatementSource::Local, now),
            SubmitResult::New
        );
        assert_eq!(
            store.submit_bytes_at(removed.clone(), StatementSource::Local, now + 1),
            SubmitResult::New
        );

        let rm_action = ModAction::Remove { target: removed_id };
        let rm_stmt = make_stmt(
            &chain.genesis,
            &mod_pair,
            moderator,
            Scope::Moderation { space },
            Some(rm_action.expected_channel()),
            now + 2,
            rm_action.encode(),
        );
        let rm_id = Statement::hash_encoded(&rm_stmt);
        assert_eq!(
            store.submit_bytes_at(rm_stmt, StatementSource::Local, now + 2),
            SubmitResult::New
        );
        assert!(!store.has_statement_id(&removed_id));

        // Dissolve space, revoke proxy, unstake author, and remove moderator.
        chain.spaces.lock().remove(&space);
        chain.moderators.lock().remove(&space);
        chain.proxies.lock().remove(&author);
        chain.budgets.lock().insert(author, 0);

        // Maintenance inside the 30d window preserves both `kept` and the `Remove` tombstone.
        store.maintain_at(now + 10_000).unwrap();
        assert!(store.has_statement_id(&kept_id));
        assert!(store.has_statement_id(&rm_id));
        let page = store
            .read(&Filter::Scopes {
                scopes: vec![Scope::Public {
                    space,
                    channel_id: 0,
                }],
                authors: None,
                since: None,
                before: None,
                limit: Some(10),
            })
            .unwrap();
        assert_eq!(page.statements.len(), 1);

        // Past 30 days, active quota ages to 0 while history stays on disk.
        store.maintain_at(now + RETENTION_MS + 10_000).unwrap();
        assert!(store.has_statement_id(&kept_id));
        assert!(store.has_statement_id(&rm_id));
        let st = store.status(Some(author)).unwrap();
        assert_eq!(st.account.unwrap().used_bytes, 0);
        assert!(st.global_bytes > 0);
    }

    // 2. Extended local retention (60d) ages quota at 30d, keeps posts readable until 60d, then
    // deletes cleanly with zero global or quota bytes left.
    {
        let chain = Arc::new(MockChain::new());
        chain.add_space(space, &[0], &[]);
        chain.register_account(author, author, 1024 * 1024);
        chain.allow_post(author, space, 0);

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            Config {
                active_window_ms: RETENTION_MS,
                retention_ms: RETENTION_MS * 2,
                ..Default::default()
            },
            chain.clone(),
        )
        .unwrap();

        let post = make_stmt(
            &chain.genesis,
            &author_pair,
            author,
            Scope::Public {
                space,
                channel_id: 0,
            },
            None,
            now,
            b"sixty day post".to_vec(),
        );
        let post_id = Statement::hash_encoded(&post);
        assert_eq!(
            store.submit_bytes_at(post, StatementSource::Local, now),
            SubmitResult::New
        );
        assert!(
            store
                .status(Some(author))
                .unwrap()
                .account
                .unwrap()
                .used_bytes
                > 0
        );

        // At day 30 + 10s: active quota is 0, post remains on disk even if space dissolves later.
        store.maintain_at(now + RETENTION_MS + 10_000).unwrap();
        assert!(store.has_statement_id(&post_id));
        let st30 = store.status(Some(author)).unwrap();
        assert_eq!(st30.account.unwrap().used_bytes, 0);
        assert!(st30.global_bytes > 0);

        chain.spaces.lock().remove(&space);
        store.maintain_at(now + RETENTION_MS + 20_000).unwrap();
        assert!(store.has_statement_id(&post_id));

        // At day 60 + 10s: post expires and deletes cleanly with exact zero totals.
        store.maintain_at(now + RETENTION_MS * 2 + 10_000).unwrap();
        assert!(!store.has_statement_id(&post_id));
        let st60 = store.status(Some(author)).unwrap();
        assert_eq!(st60.account.unwrap().used_bytes, 0);
        assert_eq!(st60.global_bytes, 0);
    }
}
