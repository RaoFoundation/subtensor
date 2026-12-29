//! The bridge validator, in the node's offchain worker.
//!
//! A node runs it when the keystore holds a bridge key ([`BRIDGE_KEY_TYPE`], secp256k1)
//! whose Ethereum address is a bridge validator. For each such key, after each block, it:
//!
//! 1. signs the checkpoint of every message of the hub that waits for its signature, once
//!    the block that queued the message is final (GRANDPA). The node writes the number and
//!    the hash of the last final block into the offchain database ([`FINALIZED_KEY`]). The
//!    worker signs only on a block that descends from that final block: one whose chain
//!    has that hash at that number. A worker on a fork at the same height signs nothing;
//! 2. reads the orders that each started bridge's portal emitted, up to the block that
//!    the chain's confirmations allow, and attests each that the hub waits for;
//! 3. asks each bridge's Mailbox, at that block, whether the messages that have their
//!    signatures were delivered, and attests each delivery. One run asks about at most
//!    32 messages of a bridge (`MAX_DELIVERY_CHECKS`), and keeps where it stopped
//!    ([`delivery_cursor_key`]) so that the next run asks about the messages after them.
//!
//! Every attestation is an unsigned transaction of the hub ([`crate::Call::attest`]).
//! The RPC endpoint of each chain is the node's own setting, in the offchain database
//! under [`rpc_key`]: `rails/rpc/<chain id>`, a URL. A chain without one is not watched.
//! Where the node keeps what it read of each portal is its own business too
//! ([`cursor_key`]): one cursor for each bridge and each bridge key, so that two keys of
//! one node never skip each other's orders. A key without a cursor (a new validator, or a
//! node whose offchain database was lost) starts [`BACKFILL`] blocks behind the safe block
//! and reads forward from there, so that an order sent while it was away still settles.
//! An operator can move a cursor further back, to reach an order older than that, with
//! the node's `offchain_localStorageSet` RPC: kind `PERSISTENT`, key
//! `rails/cursor/<bridge>/<key address>`, value the SCALE `u64` of the first block to read.
//! The cursor moves by what the hub's best block holds: past an order that the hub settled
//! or that has the key's vote there. Until that block is final, `rails/reads/<bridge>/<key
//! address>` keeps where the run on it started ([`reads_key`]). If the hub discards the
//! block, the key reads from there again, and votes again where the new blocks lack its
//! vote.
//! The delivery cursor, `rails/delivered/<bridge>/<key address>`, holds the SCALE `u64` of
//! the nonce that the next run asks about first. It only orders the checks: a run that
//! reaches the last waiting message goes on from the first, so no message is passed over
//! and the cursor needs no reset.

use alloc::{format, string::String, vec, vec::Vec};
use frame_system::{offchain::SubmitTransaction, pallet_prelude::BlockNumberFor};
use serde_json::{Value, json};
use sp_core::{Get, H160, H256};
use sp_runtime::offchain::{
    Duration, Timestamp, http,
    storage::StorageValueRef,
    storage_lock::{StorageLock, Time},
};
use sp_runtime::traits::UniqueSaturatedInto;
use subtensor_runtime_common::rails::{BridgeId, OriginChain};

use crate::{
    Attestation, AuthorityEpoch, BridgeMailbox, Call, ChainConfirmations, Config, Confirmations,
    Deliveries, MAX_ORDER_BODY, NextOrder, OrderVoters, Outbox, Pallet, Signatures, transport::*,
};

/// Where the node writes the number of the last block that GRANDPA finalized.
pub const FINALIZED_KEY: &[u8] = b"rails/finalized";

/// The event of a portal that carries an order's body: `OrderEncoded(uint64 indexed nonce,
/// bytes body)`.
pub const ORDER_EVENT: &str = "OrderEncoded(uint64,bytes)";

/// The most blocks of a chain that one run reads: the public endpoints of Base answer
/// `eth_getLogs` for 200 blocks at most.
const MAX_RANGE: u64 = 200;

/// The most bytes of one RPC response that the worker reads. A longer one is refused,
/// so that an endpoint that streams without end cannot fill the memory. Each order of
/// `eth_getLogs` holds at most `MAX_ORDER_BODY` bytes, but a portal that reuses its slots
/// within [`MAX_RANGE`] blocks can emit more orders there than it has slots: a range whose
/// answer is refused is read again in halves (see `attest_orders`).
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

/// The most messages of one bridge whose delivery one run asks the Mailbox about. The
/// next run asks about the messages after them, so that every message is asked about in
/// turn, and a backlog of messages cannot take the time of the other bridges.
const MAX_DELIVERY_CHECKS: usize = 32;

/// The most runs of a key at a portal, on blocks of the hub that are not final yet, that
/// [`reads_key`] keeps apart. Past it the two oldest become one: if the hub then discards
/// the later of them, the key reads from where the earlier started.
const MAX_READS: usize = 32;

/// How long one call to an RPC endpoint may take: sending, the headers and the body.
const CALL_TIMEOUT: Duration = Duration::from_millis(10_000);

/// How long the RPC calls of one run may take together. It ends before the run's lock
/// ([`LOCK_TIMEOUT`]) expires, so that the next run does not start while this one still
/// waits on an endpoint. Each local key, and within a key each bridge, gets a share of
/// what is left of it (see [`share`]), so that a slow endpoint or a long backlog takes
/// only its own share.
const RUN_BUDGET: Duration = Duration::from_millis(100_000);

/// How long a run holds the worker's lock.
const LOCK_TIMEOUT: Duration = Duration::from_millis(120_000);

/// Where the node keeps the RPC endpoint of the chain with EIP-155 id `chain_id`.
pub fn rpc_key(chain_id: u64) -> Vec<u8> {
    format!("rails/rpc/{chain_id}").into_bytes()
}

/// How far behind the safe block a key without a cursor starts: a day of Base (2 s
/// blocks), and longer on a chain with slower blocks. It catches up [`MAX_RANGE`] blocks
/// a run.
///
/// A day is enough, and a deeper scan buys nothing, for these reasons:
/// - The hub takes the orders of a bridge in the order of their nonces ([`NextOrder`]).
///   An order older than a day that the hub has not taken holds every order after it:
///   the bridge has been stopped for a day, an incident that the operator handles.
/// - The cursor is each node's own. Only a node that lost its offchain database starts
///   here; every other validator keeps its cursor at the earliest order that it has not
///   voted on (see `resume` in `attest_orders`), so the threshold still attests it.
/// - Lateness costs the payer nothing: the hub settles an order past its deadline as a
///   refund (see `router`), and what the payer locked stays in the portal until then.
/// - For the rest, the operator moves the cursor back (see the module's documentation)
///   or passes the order over with [`crate::Call::skip_order`].
const BACKFILL: u64 = 43_200;

/// Where the node keeps the next block of a portal that the bridge key `validator` reads.
pub fn cursor_key(bridge: BridgeId, validator: &H160) -> Vec<u8> {
    format!("rails/cursor/{bridge}/{validator:?}").into_bytes()
}

/// Where the node keeps the runs that moved the cursor of [`cursor_key`] on blocks of the
/// hub that are not final yet: a list of [`Read`]s, the oldest first.
pub fn reads_key(bridge: BridgeId, validator: &H160) -> Vec<u8> {
    format!("rails/reads/{bridge}/{validator:?}").into_bytes()
}

/// A run at a portal: the number and the hash of the hub's block that it ran on, and the
/// block of the portal's chain that it read from.
type Read<T> = (u32, <T as frame_system::Config>::Hash, u64);

/// Where the node keeps the first nonce of the bridge's messages whose delivery the bridge
/// key `validator` asks about next.
pub fn delivery_cursor_key(bridge: BridgeId, validator: &H160) -> Vec<u8> {
    format!("rails/delivered/{bridge}/{validator:?}").into_bytes()
}

/// A local key and what it is: its public key and its Ethereum address.
struct LocalKey {
    public: sp_core::ecdsa::Public,
    address: H160,
}

/// Runs the bridge validator for the keys that this node holds. Errors are logged and
/// the next block tries again.
pub fn run<T: Config>(block: BlockNumberFor<T>) {
    let keys: Vec<LocalKey> = sp_io::crypto::ecdsa_public_keys(BRIDGE_KEY_TYPE)
        .into_iter()
        .filter_map(|public| {
            let address = address_of_compressed(&public.0)?;
            Some(LocalKey { public, address })
        })
        .collect();
    if keys.is_empty() {
        return;
    }
    log::debug!(target: "rails", "bridge keys: {:?}", keys.iter().map(|key| key.address).collect::<Vec<_>>());
    let mut lock = StorageLock::<Time>::with_deadline(b"rails/lock", LOCK_TIMEOUT);
    let Ok(_guard) = lock.try_lock() else {
        return;
    };
    let until = sp_io::offchain::timestamp().add(RUN_BUDGET);
    let block: u64 = block.unique_saturated_into();
    let current = Pallet::<T>::authority_set(AuthorityEpoch::<T>::get());
    let mut watching = keys
        .iter()
        .filter(|key| current.validators.contains(&key.address))
        .count();
    for key in keys.iter() {
        sign_messages::<T>(key);
        if current.validators.contains(&key.address) {
            watch_portals::<T>(key, block, share(until, watching));
            watching = watching.saturating_sub(1);
        } else {
            forget_cursors::<T>(key);
        }
    }
}

/// When a share of what is left of the time until `until` ends, if `parts` share it.
fn share(until: Timestamp, parts: usize) -> Timestamp {
    let now = sp_io::offchain::timestamp();
    let left = until.diff(&now).millis();
    let parts = u64::try_from(parts.max(1)).unwrap_or(u64::MAX);
    now.add(Duration::from_millis(
        left.checked_div(parts).unwrap_or(left),
    ))
}

/// Forgets where a key that is not in the set read each portal. Its votes were dropped
/// when it left: if it returns, it reads again from [`BACKFILL`] blocks back and votes on
/// the orders that still wait.
fn forget_cursors<T: Config>(key: &LocalKey) {
    for bridge in pallet_tusd::Bridges::<T>::iter_keys() {
        StorageValueRef::persistent(&cursor_key(bridge, &key.address)).clear();
        StorageValueRef::persistent(&reads_key(bridge, &key.address)).clear();
        StorageValueRef::persistent(&delivery_cursor_key(bridge, &key.address)).clear();
    }
}

fn submit<T: Config>(key: &LocalKey, attestation: Attestation) {
    // The worker signs with the bridge key of the keystore, secp256k1. A policy that asks
    // for post-quantum signatures needs a signer that holds the ML-DSA-65 key, outside
    // the worker: it submits `attest_with_proof`.
    if crate::AttestationPolicyOf::<T>::get() != crate::AttestationPolicy::SecpOnly {
        log::warn!(
            target: "rails",
            "the attestation policy asks for post-quantum signatures: the worker submits none"
        );
        return;
    }
    let digest = attestation_digest(
        T::HubDomain::get(),
        Pallet::<T>::genesis_hash(),
        &attestation,
    );
    let Some(signature) = sign(key, &digest) else {
        log::warn!(target: "rails", "the bridge key {:?} could not sign", key.address);
        return;
    };
    let call = Call::<T>::attest {
        attestation,
        signature,
    };
    let extrinsic = T::create_bare(call.into());
    if SubmitTransaction::<T, Call<T>>::submit_transaction(extrinsic).is_err() {
        log::warn!(target: "rails", "an attestation was not submitted");
    }
}

fn sign(key: &LocalKey, digest: &[u8; 32]) -> Option<[u8; 65]> {
    let signature = sp_io::crypto::ecdsa_sign_prehashed(BRIDGE_KEY_TYPE, &key.public, digest)?;
    let mut bytes = signature.0;
    let v = bytes.get_mut(64)?;
    *v = v.checked_add(27)?;
    Some(bytes)
}

/// The number of the last final block of Bittensor, as the node wrote it with its hash,
/// if the block that the worker runs on descends from it. The chain of that block must
/// have the final block's hash at its number. Otherwise the worker runs on a fork, or the
/// final block is older than the hashes that the chain keeps, and it signs nothing.
fn finalized<T: Config>() -> Option<u32> {
    let (number, hash) = StorageValueRef::persistent(FINALIZED_KEY)
        .get::<(u32, T::Hash)>()
        .ok()
        .flatten()?;
    let at: BlockNumberFor<T> = number.into();
    (frame_system::Pallet::<T>::block_hash(at) == hash).then_some(number)
}

/// Signs the checkpoints of the hub's messages that wait for this key.
fn sign_messages<T: Config>(key: &LocalKey) {
    let Some(final_block) = finalized::<T>() else {
        log::info!(target: "rails", "no final block known yet on this chain");
        return;
    };
    for (bridge, nonce, record) in Outbox::<T>::iter() {
        if record.queued_at > final_block {
            log::debug!(target: "rails", "message {nonce} of bridge {bridge} is not final yet");
            continue;
        }
        let set = Pallet::<T>::signing_set(bridge, record.epoch);
        let Some(position) = set
            .validators
            .iter()
            .position(|validator| *validator == key.address)
        else {
            continue;
        };
        let signatures = Signatures::<T>::get(bridge, nonce);
        if signatures.len() as u32 >= set.threshold
            || signatures
                .iter()
                .any(|(signer, _)| usize::from(*signer) == position)
        {
            continue;
        }
        let digest = checkpoint_digest(
            T::HubDomain::get(),
            Pallet::<T>::hook_id(),
            record.root,
            record.leaf,
            record.id,
        );
        let Some(signature) = sign(key, &digest) else {
            log::warn!(target: "rails", "the bridge key {:?} could not sign", key.address);
            continue;
        };
        log::info!(target: "rails", "signing message {nonce} of bridge {bridge}");
        submit::<T>(
            key,
            Attestation::Signature {
                bridge,
                nonce,
                signature,
            },
        );
    }
}

/// A bridge that the worker watches: its chain's endpoint and its portal.
struct Watched {
    bridge: BridgeId,
    enabled: bool,
    url: String,
    confirmations: Confirmations,
    portal: H160,
}

/// Reads each started bridge's portal and Mailbox, and attests what the hub waits for,
/// before `until`.
///
/// It reads the orders of every bridge first, and then the deliveries: each pass gives
/// each bridge a share of the time that is left, and starts at another bridge on each
/// block, so that a slow endpoint or a long backlog of one bridge takes no time of the
/// others. The deliveries get the time that the orders leave.
fn watch_portals<T: Config>(key: &LocalKey, block: u64, until: Timestamp) {
    if !Pallet::<T>::authority_set(AuthorityEpoch::<T>::get())
        .validators
        .contains(&key.address)
    {
        return;
    }
    let mut watched: Vec<Watched> = pallet_tusd::Bridges::<T>::iter()
        .filter_map(|(bridge, terms)| {
            // A disabled bridge takes no order, but what the hub queued for it before
            // still leaves the queue when it is delivered: a queue that never drains
            // would block every change of the validators, which is queued to every bridge.
            if !terms.enabled && crate::Pending::<T>::get(bridge) == 0 {
                return None;
            }
            let OriginChain::Evm(chain_id) = terms.route.origin else {
                return None;
            };
            let url = StorageValueRef::persistent(&rpc_key(chain_id))
                .get::<Vec<u8>>()
                .ok()
                .flatten()
                .and_then(|url| String::from_utf8(url).ok())?;
            let portal = H160::from_slice(
                terms
                    .route
                    .portal
                    .as_bytes()
                    .get(12..)
                    .unwrap_or(&[0u8; 20]),
            );
            Some(Watched {
                bridge,
                enabled: terms.enabled,
                url,
                confirmations: ChainConfirmations::<T>::get(terms.route.origin),
                portal,
            })
        })
        .collect();
    if watched.is_empty() {
        return;
    }
    let first = usize::try_from(block.checked_rem(watched.len() as u64).unwrap_or(0)).unwrap_or(0);
    watched.rotate_left(first);

    let count = watched.len();
    let mut read = Vec::with_capacity(count);
    for (done, bridge) in watched.iter().enumerate() {
        let rpc = Rpc {
            url: bridge.url.clone(),
            until: share(until, count.saturating_sub(done)),
        };
        let Some(safe) = rpc.safe_block(bridge.confirmations) else {
            if rpc.spent() {
                log::warn!(target: "rails", "bridge {}: the run's time for it ran out before its safe block was read", bridge.bridge);
            } else {
                log::debug!(target: "rails", "bridge {}: no safe block", bridge.bridge);
            }
            continue;
        };
        if bridge.enabled {
            attest_orders::<T>(key, bridge.bridge, &rpc, bridge.portal, safe);
        }
        read.push((bridge, safe));
    }

    let count = read.len();
    for (done, (bridge, safe)) in read.into_iter().enumerate() {
        let rpc = Rpc {
            url: bridge.url.clone(),
            until: share(until, count.saturating_sub(done)),
        };
        attest_deliveries::<T>(key, bridge.bridge, &rpc, safe);
    }
}

/// Splits `reads` by whether the block that the worker runs on descends from theirs.
/// Returns those whose block is on this chain and not final yet, and the first block of the
/// portal's chain that a run on a discarded block read from, if there was one.
///
/// If a later run's block is on this chain, so is an earlier one's, also where the chain
/// keeps its hash no more.
fn reads_on_this_chain<T: Config>(mut reads: Vec<Read<T>>) -> (Vec<Read<T>>, Option<u64>) {
    let kept = reads
        .iter()
        .rposition(|(number, hash, _)| {
            let at: BlockNumberFor<T> = (*number).into();
            frame_system::Pallet::<T>::block_hash(at) == *hash
        })
        .map_or(0, |last| last.saturating_add(1));
    let discarded = reads.split_off(kept).into_iter().map(|(.., from)| from);
    let again = discarded.min();
    if let Some(final_block) = finalized::<T>() {
        reads.retain(|(number, ..)| *number > final_block);
    }
    (reads, again)
}

fn attest_orders<T: Config>(key: &LocalKey, bridge: BridgeId, rpc: &Rpc, portal: H160, safe: u64) {
    let next = NextOrder::<T>::get(bridge);
    let limit = Pallet::<T>::attestable_below(bridge);
    let cursor = cursor_key(bridge, &key.address);
    let cursor_ref = StorageValueRef::persistent(&cursor);
    let reads = reads_key(bridge, &key.address);
    let reads_ref = StorageValueRef::persistent(&reads);
    let (mut reads, again) =
        reads_on_this_chain::<T>(reads_ref.get().ok().flatten().unwrap_or_default());
    let from = cursor_ref
        .get::<u64>()
        .ok()
        .flatten()
        .unwrap_or_else(|| safe.saturating_sub(BACKFILL));
    // The hub discarded blocks that the cursor moved by, and the votes in them. The
    // transaction pool sends such a vote again only while it holds it and the new block
    // takes it.
    let from = again.map_or(from, |again| from.min(again));
    if from > safe {
        return;
    }
    let mut to = safe.min(from.saturating_add(MAX_RANGE.saturating_sub(1)));
    let topic = H256(sp_io::hashing::keccak_256(ORDER_EVENT.as_bytes()));
    // A range whose answer is refused (too long, too slow, or an error of the endpoint)
    // is read again in halves, down to one block, while the bridge's time lasts.
    let logs = loop {
        match rpc.logs(portal, topic, from, to) {
            Some(logs) => break logs,
            None if to > from && !rpc.spent() => {
                to = from.saturating_add(to.saturating_sub(from) / 2);
            }
            None => {
                log::warn!(target: "rails", "bridge {bridge}: could not read the portal's orders in blocks {from}..={to}");
                return;
            }
        }
    };
    // Read again from the earliest order that the hub still waits for from this
    // validator, so that an attestation that did not make it into a block is sent again.
    let mut resume = to.saturating_add(1);
    for (block, nonce, body) in logs {
        if nonce < next {
            continue;
        }
        // An order past the window is attested once the hub takes the orders before it:
        // read it again then. Every later order is past the window too.
        if nonce >= limit {
            resume = resume.min(block);
            continue;
        }
        if OrderVoters::<T>::get(bridge, nonce).contains(&key.address) {
            continue;
        }
        resume = resume.min(block);
        let Ok(body) = body.try_into() else {
            continue;
        };
        submit::<T>(
            key,
            Attestation::Order {
                bridge,
                nonce,
                body,
            },
        );
    }
    // The host puts the hash of the block that the worker runs on in the state it sees.
    let at = frame_system::Pallet::<T>::block_hash(frame_system::Pallet::<T>::block_number());
    reads.push((Pallet::<T>::now(), at, from));
    if reads.len() > MAX_READS {
        let (.., oldest) = reads.remove(0);
        if let Some((.., from)) = reads.first_mut() {
            *from = oldest.min(*from);
        }
    }
    // Before the cursor: a node that stops between the two reads the range again.
    reads_ref.set(&reads);
    cursor_ref.set(&resume);
}

fn attest_deliveries<T: Config>(key: &LocalKey, bridge: BridgeId, rpc: &Rpc, safe: u64) {
    let Some(mailbox) = BridgeMailbox::<T>::get(bridge) else {
        return;
    };
    // The signed messages that this key has not seen delivered, in the order of their
    // nonces, from the one after the last that it asked about. The outbox is bounded
    // (`MaxOutbox`).
    let mut waiting: Vec<(u64, H256)> = Outbox::<T>::iter_prefix(bridge)
        .filter(|(nonce, record)| {
            let set = Pallet::<T>::signing_set(bridge, record.epoch);
            (Signatures::<T>::get(bridge, nonce).len() as u32) >= set.threshold
                && !Deliveries::<T>::get(bridge, nonce).contains(&key.address)
        })
        .map(|(nonce, record)| (nonce, record.id))
        .collect();
    if waiting.is_empty() {
        return;
    }
    waiting.sort_unstable_by_key(|(nonce, _)| *nonce);
    let cursor = delivery_cursor_key(bridge, &key.address);
    let cursor_ref = StorageValueRef::persistent(&cursor);
    let from = cursor_ref.get::<u64>().ok().flatten().unwrap_or(0);
    let start = waiting.partition_point(|(nonce, _)| *nonce < from);
    waiting.rotate_left(start);
    let mut next = from;
    for (nonce, id) in waiting.into_iter().take(MAX_DELIVERY_CHECKS) {
        match rpc.delivered(mailbox, id, safe) {
            Some(true) => submit::<T>(key, Attestation::Delivered { bridge, nonce }),
            // Out of time: ask about this one first on the next run.
            None if rpc.spent() => {
                log::warn!(target: "rails", "bridge {bridge}: the run's time for it ran out at the delivery of message {nonce}");
                break;
            }
            _ => {}
        }
        next = nonce.saturating_add(1);
    }
    cursor_ref.set(&next);
}

/// A JSON-RPC endpoint of an EVM chain, and when the run's time for RPC calls ends.
struct Rpc {
    url: String,
    until: Timestamp,
}

impl Rpc {
    /// Whether the time for this endpoint's calls is over.
    fn spent(&self) -> bool {
        sp_io::offchain::timestamp() >= self.until
    }

    fn call(&self, method: &str, params: Value) -> Option<Value> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let body = serde_json::to_vec(&body).ok()?;
        let now = sp_io::offchain::timestamp();
        if now >= self.until {
            return None;
        }
        let deadline = now.add(CALL_TIMEOUT).min(self.until);
        let pending = http::Request::post(&self.url, vec![body])
            .add_header("Content-Type", "application/json")
            .deadline(deadline)
            .send()
            .ok()?;
        let response = pending.try_wait(deadline).ok()?.ok()?;
        if response.code != 200 {
            return None;
        }
        // The host waits for the body without end unless it has a deadline: an endpoint
        // that stalls after its headers would hold the worker, and its lock, for good.
        let mut body = response.body();
        body.deadline(deadline);
        let mut bytes = Vec::new();
        for byte in body.by_ref() {
            if bytes.len() >= MAX_RESPONSE {
                return None;
            }
            bytes.push(byte);
        }
        // The body ended on an error, the deadline or IO, not at its end.
        if body.error().is_some() {
            return None;
        }
        let mut value: Value = serde_json::from_slice(&bytes).ok()?;
        value.get_mut("result").map(Value::take)
    }

    /// The highest block that `confirmations` lets a validator take as done.
    fn safe_block(&self, confirmations: Confirmations) -> Option<u64> {
        match confirmations {
            Confirmations::Blocks(blocks) => {
                let head = parse_quantity(&self.call("eth_blockNumber", json!([]))?)?;
                Some(head.saturating_sub(u64::from(blocks)))
            }
            Confirmations::Finalized => {
                let block = self.call("eth_getBlockByNumber", json!(["finalized", false]))?;
                parse_quantity(block.get("number")?)
            }
        }
    }

    /// The orders that `portal` emitted from block `from` to `to`: their blocks, nonces
    /// and bodies.
    fn logs(
        &self,
        portal: H160,
        topic: H256,
        from: u64,
        to: u64,
    ) -> Option<Vec<(u64, u64, Vec<u8>)>> {
        let logs = self.call(
            "eth_getLogs",
            json!([{
                "address": format!("0x{}", hex(portal.as_bytes())),
                "topics": [format!("0x{}", hex(topic.as_bytes()))],
                "fromBlock": format!("0x{from:x}"),
                "toBlock": format!("0x{to:x}"),
            }]),
        )?;
        let mut orders = Vec::new();
        for log in logs.as_array()? {
            if log.get("removed").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let nonce_topic = log.get("topics")?.as_array()?.get(1)?.as_str()?;
            let nonce_word = unhex(nonce_topic)?;
            let nonce = u64::from_be_bytes(nonce_word.get(24..32)?.try_into().ok()?);
            let data = unhex(log.get("data")?.as_str()?)?;
            // abi.encode(bytes): the offset, the length, the bytes.
            let length =
                usize::try_from(u64::from_be_bytes(data.get(56..64)?.try_into().ok()?)).ok()?;
            if length > MAX_ORDER_BODY as usize {
                continue;
            }
            let body = data.get(64..64usize.checked_add(length)?)?.to_vec();
            let block = parse_quantity(log.get("blockNumber")?)?;
            orders.push((block, nonce, body));
        }
        Some(orders)
    }

    /// Whether `mailbox` had delivered message `id` at block `at`.
    fn delivered(&self, mailbox: H160, id: H256, at: u64) -> Option<bool> {
        // delivered(bytes32)
        let selector = &sp_io::hashing::keccak_256(b"delivered(bytes32)")[..4];
        let data = format!("0x{}{}", hex(selector), hex(id.as_bytes()));
        let result = self.call(
            "eth_call",
            json!([
                {"to": format!("0x{}", hex(mailbox.as_bytes())), "data": data},
                format!("0x{at:x}")
            ]),
        )?;
        let word = unhex(result.as_str()?)?;
        Some(word.last().copied() == Some(1))
    }
}

fn parse_quantity(value: &Value) -> Option<u64> {
    let text = value.as_str()?.strip_prefix("0x")?;
    u64::from_str_radix(text, 16).ok()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.strip_prefix("0x")?;
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at.checked_add(2)?)?, 16).ok())
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use sp_core::OpaquePeerId;
    use sp_core::offchain::{
        HttpError, HttpRequestId, HttpRequestStatus, OffchainWorkerExt, OpaqueNetworkState,
        Timestamp,
        testing::{PendingRequest, TestOffchainExt},
    };

    const URL: &str = "http://rpc.test";

    fn rpc() -> Rpc {
        Rpc {
            url: URL.into(),
            until: Timestamp::from_unix_millis(u64::MAX),
        }
    }

    fn with_offchain<R>(
        offchain: impl sp_core::offchain::Externalities + 'static,
        f: impl FnOnce() -> R,
    ) -> R {
        let mut ext = sp_io::TestExternalities::default();
        ext.register_extension(OffchainWorkerExt::new(offchain));
        ext.execute_with(f)
    }

    /// An endpoint that answers one `eth_blockNumber` call with `response`.
    fn answering(response: Vec<u8>) -> TestOffchainExt {
        let (offchain, state) = TestOffchainExt::new();
        let body = serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "eth_blockNumber", "params": []}),
        )
        .unwrap();
        state.write().expect_request(PendingRequest {
            method: "POST".into(),
            uri: URL.into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body,
            response: Some(response),
            sent: true,
            ..Default::default()
        });
        offchain
    }

    /// An endpoint that answers with its headers and then sends no more: the host waits
    /// for the body until the deadline the worker gives it, and for good without one.
    struct StalledBody;

    impl sp_core::offchain::Externalities for StalledBody {
        fn is_validator(&self) -> bool {
            true
        }
        fn network_state(&self) -> Result<OpaqueNetworkState, ()> {
            Err(())
        }
        fn timestamp(&mut self) -> Timestamp {
            Timestamp::from_unix_millis(1_000)
        }
        fn sleep_until(&mut self, _deadline: Timestamp) {}
        fn random_seed(&mut self) -> [u8; 32] {
            [0; 32]
        }
        fn http_request_start(&mut self, _: &str, _: &str, _: &[u8]) -> Result<HttpRequestId, ()> {
            Ok(HttpRequestId(0))
        }
        fn http_request_add_header(
            &mut self,
            _: HttpRequestId,
            _: &str,
            _: &str,
        ) -> Result<(), ()> {
            Ok(())
        }
        fn http_request_write_body(
            &mut self,
            _: HttpRequestId,
            _: &[u8],
            _: Option<Timestamp>,
        ) -> Result<(), HttpError> {
            Ok(())
        }
        fn http_response_wait(
            &mut self,
            ids: &[HttpRequestId],
            _: Option<Timestamp>,
        ) -> Vec<HttpRequestStatus> {
            ids.iter()
                .map(|_| HttpRequestStatus::Finished(200))
                .collect()
        }
        fn http_response_headers(&mut self, _: HttpRequestId) -> Vec<(Vec<u8>, Vec<u8>)> {
            Vec::new()
        }
        fn http_response_read_body(
            &mut self,
            _: HttpRequestId,
            _: &mut [u8],
            deadline: Option<Timestamp>,
        ) -> Result<usize, HttpError> {
            match deadline {
                Some(_) => Err(HttpError::DeadlineReached),
                None => panic!("the worker reads a body with no deadline: it would wait for good"),
            }
        }
        fn set_authorized_nodes(&mut self, _: Vec<OpaquePeerId>, _: bool) {}
    }

    #[test]
    fn a_body_that_stalls_fails_at_the_deadline() {
        with_offchain(StalledBody, || {
            assert!(rpc().call("eth_blockNumber", json!([])).is_none());
        });
    }

    #[test]
    fn a_body_past_the_size_bound_fails() {
        let mut response = br#"{"jsonrpc":"2.0","id":1,"result":""#.to_vec();
        response.resize(response.len() + MAX_RESPONSE + 1, b'0');
        response.extend_from_slice(br#""}"#);
        with_offchain(answering(response), || {
            assert!(rpc().call("eth_blockNumber", json!([])).is_none());
        });
    }

    #[test]
    fn a_body_within_the_bound_is_read() {
        let offchain = answering(br#"{"jsonrpc":"2.0","id":1,"result":"0x10"}"#.to_vec());
        with_offchain(offchain, || {
            assert_eq!(
                rpc().call("eth_blockNumber", json!([])),
                Some(json!("0x10"))
            );
        });
    }

    #[test]
    fn a_run_past_its_budget_calls_no_endpoint() {
        // No request is expected: one sent would find no answer and fail the test.
        let (offchain, state) = TestOffchainExt::new();
        state.write().timestamp = Timestamp::from_unix_millis(5_000);
        with_offchain(offchain, || {
            let spent = Rpc {
                url: URL.into(),
                until: Timestamp::from_unix_millis(5_000),
            };
            assert!(spent.call("eth_blockNumber", json!([])).is_none());
        });
        assert!(state.read().requests.is_empty());
    }

    /// The worker's whole run against a fake EVM chain.
    #[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
    mod whole_run {
        use super::super::*;
        use crate::mock::{BASE, ETHEREUM, RuntimeCall, Test, UncheckedExtrinsic, new_test_ext};
        use crate::{OutboundRecord, mock::portal};
        use codec::Decode;
        use sp_core::OpaquePeerId;
        use sp_core::offchain::{
            HttpError, HttpRequestId, HttpRequestStatus, OffchainDbExt, OffchainWorkerExt,
            OpaqueNetworkState, Timestamp, TransactionPoolExt,
            testing::{TestOffchainExt, TestTransactionPoolExt},
        };
        use sp_keystore::{Keystore, KeystoreExt, testing::MemoryKeystore};
        use std::{
            collections::BTreeMap,
            sync::{Arc, Mutex},
        };

        const URL: &str = "http://chain.test";
        /// The head of the fake chain.
        const HEAD: u64 = 0x1000;
        /// The block of the fake chain whose logs hold the order.
        const ORDER_BLOCK: u64 = 10;

        /// What the fake chain holds and how much it answered.
        #[derive(Default)]
        struct Chain {
            /// The milliseconds since the Unix epoch.
            clock: u64,
            /// How long each request takes, in milliseconds.
            latency: u64,
            /// The portal whose `eth_getLogs` answers `order`, and the order: nonce, body.
            order: Option<(H160, u64, Vec<u8>)>,
            /// The bodies of the requests in flight, and their answers.
            sent: BTreeMap<u16, Vec<u8>>,
            answers: BTreeMap<u16, (Vec<u8>, usize)>,
            next: u16,
            /// The ranges of `eth_getLogs` it answered, and the most blocks one may span
            /// before its answer is too big.
            ranges: Vec<(u64, u64)>,
            widest: u64,
            /// The ids of the messages that the Mailbox delivered, and the ids it was
            /// asked about.
            delivered: Vec<H256>,
            asked: Vec<H256>,
        }

        impl Chain {
            fn answer(&mut self, request: &[u8]) -> Vec<u8> {
                let request: Value = serde_json::from_slice(request).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                let result = match method.as_str() {
                    "eth_blockNumber" => json!(format!("0x{HEAD:x}")),
                    "eth_getBlockByNumber" => json!({"number": format!("0x{HEAD:x}")}),
                    "eth_getLogs" => {
                        let filter = &request["params"][0];
                        let from = parse_quantity(&filter["fromBlock"]).unwrap();
                        let to = parse_quantity(&filter["toBlock"]).unwrap();
                        self.ranges.push((from, to));
                        if self.widest != 0 && to - from + 1 > self.widest {
                            let mut huge = vec![b'0'; MAX_RESPONSE + 1];
                            huge.splice(
                                0..0,
                                br#"{"jsonrpc":"2.0","id":1,"result":""#.iter().copied(),
                            );
                            return huge;
                        }
                        let address = filter["address"].as_str().unwrap().to_string();
                        match &self.order {
                            Some((at, nonce, body))
                                if address == format!("0x{}", hex(at.as_bytes()))
                                    && (from..=to).contains(&ORDER_BLOCK) =>
                            {
                                let mut data = vec![0u8; 64];
                                data[31] = 0x20;
                                data[56..64].copy_from_slice(&(body.len() as u64).to_be_bytes());
                                data.extend_from_slice(body);
                                data.resize(64 + body.len().div_ceil(32) * 32, 0);
                                let mut nonce_word = [0u8; 32];
                                nonce_word[24..].copy_from_slice(&nonce.to_be_bytes());
                                json!([{
                                    "blockNumber": format!("0x{ORDER_BLOCK:x}"),
                                    "topics": [
                                        format!("0x{}", hex(&sp_io::hashing::keccak_256(ORDER_EVENT.as_bytes()))),
                                        format!("0x{}", hex(&nonce_word)),
                                    ],
                                    "data": format!("0x{}", hex(&data)),
                                }])
                            }
                            _ => json!([]),
                        }
                    }
                    "eth_call" => {
                        let data = request["params"][0]["data"].as_str().unwrap();
                        let id = H256::from_slice(&unhex(data).unwrap()[4..36]);
                        self.asked.push(id);
                        let mut word = [0u8; 32];
                        word[31] = u8::from(self.delivered.contains(&id));
                        json!(format!("0x{}", hex(&word)))
                    }
                    other => panic!("unexpected method {other}"),
                };
                serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "result": result})).unwrap()
            }
        }

        #[derive(Clone)]
        struct FakeChain(Arc<Mutex<Chain>>);

        impl sp_core::offchain::Externalities for FakeChain {
            fn is_validator(&self) -> bool {
                true
            }
            fn network_state(&self) -> Result<OpaqueNetworkState, ()> {
                Err(())
            }
            fn timestamp(&mut self) -> Timestamp {
                Timestamp::from_unix_millis(self.0.lock().unwrap().clock)
            }
            fn sleep_until(&mut self, deadline: Timestamp) {
                let mut chain = self.0.lock().unwrap();
                chain.clock = chain.clock.max(deadline.unix_millis());
            }
            fn random_seed(&mut self) -> [u8; 32] {
                [0; 32]
            }
            fn http_request_start(
                &mut self,
                _: &str,
                uri: &str,
                _: &[u8],
            ) -> Result<HttpRequestId, ()> {
                assert_eq!(uri, URL);
                let mut chain = self.0.lock().unwrap();
                chain.clock += chain.latency;
                let id = chain.next;
                chain.next += 1;
                chain.sent.insert(id, Vec::new());
                Ok(HttpRequestId(id))
            }
            fn http_request_add_header(
                &mut self,
                _: HttpRequestId,
                _: &str,
                _: &str,
            ) -> Result<(), ()> {
                Ok(())
            }
            fn http_request_write_body(
                &mut self,
                id: HttpRequestId,
                chunk: &[u8],
                _: Option<Timestamp>,
            ) -> Result<(), HttpError> {
                let mut chain = self.0.lock().unwrap();
                if chunk.is_empty() {
                    let request = chain.sent.remove(&id.0).unwrap();
                    let answer = chain.answer(&request);
                    chain.answers.insert(id.0, (answer, 0));
                } else {
                    chain.sent.get_mut(&id.0).unwrap().extend_from_slice(chunk);
                }
                Ok(())
            }
            fn http_response_wait(
                &mut self,
                ids: &[HttpRequestId],
                _: Option<Timestamp>,
            ) -> Vec<HttpRequestStatus> {
                ids.iter()
                    .map(|_| HttpRequestStatus::Finished(200))
                    .collect()
            }
            fn http_response_headers(&mut self, _: HttpRequestId) -> Vec<(Vec<u8>, Vec<u8>)> {
                Vec::new()
            }
            fn http_response_read_body(
                &mut self,
                id: HttpRequestId,
                buffer: &mut [u8],
                _: Option<Timestamp>,
            ) -> Result<usize, HttpError> {
                let mut chain = self.0.lock().unwrap();
                let (answer, read) = chain.answers.get_mut(&id.0).unwrap();
                let rest = &answer[*read..];
                let n = rest.len().min(buffer.len());
                buffer[..n].copy_from_slice(&rest[..n]);
                *read += n;
                Ok(n)
            }
            fn set_authorized_nodes(&mut self, _: Vec<OpaquePeerId>, _: bool) {}
        }

        /// A node that holds the key of bridge validator 0, watches both EVM chains through
        /// `chain`, and what it submitted, by the function it returns.
        fn node(chain: &FakeChain) -> (sp_io::TestExternalities, impl Fn() -> Vec<Vec<u8>>) {
            let mut ext = new_test_ext();
            let keystore = MemoryKeystore::new();
            keystore
                .ecdsa_generate_new(BRIDGE_KEY_TYPE, Some(&format!("0x{}", hex(&[1u8; 32]))))
                .unwrap();
            let (pool, pool_state) = TestTransactionPoolExt::new();
            let (db, _) = TestOffchainExt::new();
            ext.register_extension(KeystoreExt::new(keystore));
            ext.register_extension(TransactionPoolExt::new(pool));
            ext.register_extension(OffchainDbExt::new(db));
            ext.register_extension(OffchainWorkerExt::new(chain.clone()));
            ext.execute_with(|| {
                for chain_id in [BASE, ETHEREUM] {
                    StorageValueRef::persistent(&rpc_key(u64::from(chain_id)))
                        .set(&URL.as_bytes().to_vec());
                }
            });
            (ext, move || pool_state.read().transactions.clone())
        }

        /// The orders that the node attested, by bridge and nonce.
        fn attested_orders(transactions: &[Vec<u8>]) -> Vec<(BridgeId, u64)> {
            transactions
                .iter()
                .filter_map(|bytes| {
                    let extrinsic = UncheckedExtrinsic::decode(&mut &bytes[..]).unwrap();
                    match extrinsic.function {
                        RuntimeCall::Rails(Call::attest {
                            attestation: Attestation::Order { bridge, nonce, .. },
                            ..
                        }) => Some((bridge, nonce)),
                        _ => None,
                    }
                })
                .collect()
        }

        /// The bridge to Base and the one to Ethereum, in the order the hub keeps them.
        fn in_order() -> (BridgeId, BridgeId) {
            let first = pallet_tusd::Bridges::<Test>::iter_keys()
                .find(|bridge| [BASE, ETHEREUM].contains(bridge))
                .unwrap();
            (first, if first == BASE { ETHEREUM } else { BASE })
        }

        /// Fills the outbox of `bridge` with `count` signed messages that wait for
        /// their delivery.
        fn backlog(bridge: BridgeId, count: u64) {
            crate::BridgeMailbox::<Test>::insert(bridge, H160::repeat_byte(0x99));
            let epoch = AuthorityEpoch::<Test>::get();
            for nonce in 0..count {
                Outbox::<Test>::insert(
                    bridge,
                    nonce,
                    OutboundRecord {
                        message: crate::Message::Credit {
                            asset: crate::SpokeAsset::Tao,
                            to: H160::zero(),
                            amount: 1,
                            order: None,
                            refund: false,
                            rate: 0,
                            order_limit: 0,
                            coin: 0,
                        },
                        epoch,
                        leaf: nonce as u32,
                        root: H256::zero(),
                        id: H256::from_low_u64_be(nonce),
                        queued_at: 1,
                    },
                );
                Signatures::<Test>::insert(
                    bridge,
                    nonce,
                    sp_runtime::BoundedVec::truncate_from(vec![(0u8, [0u8; 65])]),
                );
            }
        }

        fn portal_address(bridge: BridgeId) -> H160 {
            H160::from_slice(&portal(bridge).as_bytes()[12..])
        }

        fn chain() -> FakeChain {
            FakeChain(Arc::new(Mutex::new(Chain {
                clock: 1_000_000,
                latency: 100,
                ..Default::default()
            })))
        }

        #[test]
        fn a_backlogged_bridge_leaves_time_for_the_next() {
            // On every block, whichever bridge the run starts at.
            for block in [2u64, 3] {
                let chain = chain();
                let (mut ext, pool) = node(&chain);
                ext.execute_with(|| {
                    let (first, second) = in_order();
                    backlog(first, 1_000);
                    let nonce = NextOrder::<Test>::get(second);
                    chain.0.lock().unwrap().order =
                        Some((portal_address(second), nonce, b"an order".to_vec()));
                    run::<Test>(block);
                    assert_eq!(attested_orders(&pool()), vec![(second, nonce)]);
                    let asked = chain.0.lock().unwrap().asked.len();
                    assert_eq!(asked, MAX_DELIVERY_CHECKS);
                });
            }
        }

        #[test]
        fn every_waiting_message_is_asked_about_in_turn() {
            let chain = chain();
            let (mut ext, pool) = node(&chain);
            ext.execute_with(|| {
                let (first, _) = in_order();
                backlog(first, 100);
                // Only the last message was delivered.
                chain.0.lock().unwrap().delivered = vec![H256::from_low_u64_be(99)];
                let delivered = || {
                    pool()
                        .iter()
                        .filter(|bytes| {
                            matches!(
                                UncheckedExtrinsic::decode(&mut &bytes[..]).unwrap().function,
                                RuntimeCall::Rails(Call::attest {
                                    attestation: Attestation::Delivered { bridge, nonce: 99 },
                                    ..
                                }) if bridge == first
                            )
                        })
                        .count()
                };
                for block in 0..3u64 {
                    // A new run, after the lock of the last one expired.
                    chain.0.lock().unwrap().clock += LOCK_TIMEOUT.millis();
                    run::<Test>(block * 2);
                    assert_eq!(delivered(), 0);
                }
                chain.0.lock().unwrap().clock += LOCK_TIMEOUT.millis();
                run::<Test>(6);
                assert_eq!(delivered(), 1);
                // Each message was asked about once, in the order of their nonces, and the
                // fourth run went on from the first again.
                let asked = chain.0.lock().unwrap().asked.clone();
                let expected: Vec<H256> =
                    (0..100).chain(0..28).map(H256::from_low_u64_be).collect();
                assert_eq!(asked, expected);
            });
        }

        #[test]
        fn a_range_whose_answer_is_too_big_is_read_in_halves() {
            let chain = chain();
            let (mut ext, pool) = node(&chain);
            ext.execute_with(|| {
                let (_, second) = in_order();
                let nonce = NextOrder::<Test>::get(second);
                {
                    let mut chain = chain.0.lock().unwrap();
                    chain.order = Some((portal_address(second), nonce, b"an order".to_vec()));
                    chain.widest = 50;
                }
                run::<Test>(0);
                assert_eq!(attested_orders(&pool()), vec![(second, nonce)]);
                let ranges = chain.0.lock().unwrap().ranges.clone();
                // Each bridge: 200 blocks, then 100, then 50.
                assert!(ranges.contains(&(0, 199)));
                assert!(ranges.contains(&(0, 99)));
                assert!(ranges.contains(&(0, 49)));
                assert_eq!(ranges.len(), 6);
                // The cursor stands at the order that the hub still waits for.
                let cursor =
                    StorageValueRef::persistent(&cursor_key(second, &crate::mock::validator(0)))
                        .get::<u64>()
                        .unwrap();
                assert_eq!(cursor, Some(ORDER_BLOCK));
            });
        }

        /// The hub's best block is now `number` with the hash that `fork` names, and the
        /// worker runs on it.
        fn run_on(chain: &FakeChain, number: u64, fork: u8) {
            // The lock of the last run expired.
            chain.0.lock().unwrap().clock += LOCK_TIMEOUT.millis();
            // The chain knows no block above its head.
            for above in number..number + 100 {
                frame_system::BlockHash::<Test>::remove(above);
            }
            frame_system::BlockHash::<Test>::insert(number, H256::repeat_byte(fork));
            frame_system::Pallet::<Test>::set_block_number(number);
            run::<Test>(number);
        }

        /// GRANDPA finalized the hub's block `number`, with the hash that `fork` names.
        fn finalize(number: u32, fork: u8) {
            StorageValueRef::persistent(FINALIZED_KEY).set(&(number, H256::repeat_byte(fork)));
        }

        /// A fake chain whose portal on the second bridge emitted the hub's next order, that
        /// bridge and the order's nonce.
        fn with_order(chain: &FakeChain) -> (BridgeId, u64) {
            let (_, bridge) = in_order();
            let nonce = NextOrder::<Test>::get(bridge);
            chain.0.lock().unwrap().order =
                Some((portal_address(bridge), nonce, b"an order".to_vec()));
            (bridge, nonce)
        }

        fn vote(bridge: BridgeId, nonce: u64) {
            OrderVoters::<Test>::insert(
                bridge,
                nonce,
                sp_runtime::BoundedVec::truncate_from(vec![crate::mock::validator(0)]),
            );
        }

        /// The transaction pool sends a vote of a discarded block again only while it holds
        /// it: not after a restart of the node, nor if the new block refused it.
        #[test]
        fn a_vote_in_a_discarded_block_is_sent_again() {
            let chain = chain();
            let (mut ext, pool) = node(&chain);
            ext.execute_with(|| {
                let (bridge, nonce) = with_order(&chain);
                run_on(&chain, 20, 1);
                assert_eq!(attested_orders(&pool()), vec![(bridge, nonce)]);
                // Block 21 holds the vote, and the worker reads on.
                vote(bridge, nonce);
                run_on(&chain, 21, 2);
                run_on(&chain, 22, 3);
                assert_eq!(attested_orders(&pool()).len(), 1);

                // Blocks 21 and 22 give way to others, which do not hold it.
                OrderVoters::<Test>::remove(bridge, nonce);
                run_on(&chain, 21, 4);
                assert_eq!(attested_orders(&pool()), vec![(bridge, nonce); 2]);
            });
        }

        /// While no block is discarded, no range is read twice and no vote is sent again,
        /// however far finality lags. What the worker keeps of its runs is bounded, and a
        /// final block leaves nothing to keep. A vote in a block that was discarded after
        /// a long lag is sent again all the same.
        #[test]
        fn a_lag_of_finality_reads_nothing_twice() {
            let chain = chain();
            let (mut ext, pool) = node(&chain);
            ext.execute_with(|| {
                let (bridge, nonce) = with_order(&chain);
                let kept = || {
                    StorageValueRef::persistent(&reads_key(bridge, &crate::mock::validator(0)))
                        .get::<Vec<Read<Test>>>()
                        .unwrap()
                        .unwrap()
                };
                run_on(&chain, 20, 1);
                assert_eq!(attested_orders(&pool()).len(), 1);
                finalize(20, 1);
                vote(bridge, nonce);
                // Longer than the portal's chain has ranges to read.
                chain.0.lock().unwrap().ranges.clear();
                for number in 21..80u64 {
                    run_on(&chain, number, number as u8);
                    assert!(kept().len() <= MAX_READS);
                }
                assert_eq!(attested_orders(&pool()).len(), 1);
                let ranges = chain.0.lock().unwrap().ranges.clone();
                let unique: std::collections::BTreeSet<_> = ranges.iter().copied().collect();
                // The two portals start at different blocks: no range repeats but where
                // both read the same.
                assert!(ranges.len() <= 2 * unique.len());
                // It read all that the confirmations allow.
                assert!(ranges.last().unwrap().1 > HEAD - MAX_RANGE);

                // All of it is discarded.
                OrderVoters::<Test>::remove(bridge, nonce);
                run_on(&chain, 21, 200);
                assert_eq!(attested_orders(&pool()), vec![(bridge, nonce); 2]);

                // Block 21 holds the vote for good. The worker keeps what followed it.
                vote(bridge, nonce);
                run_on(&chain, 22, 201);
                finalize(21, 200);
                run_on(&chain, 23, 202);
                assert_eq!(
                    kept()
                        .iter()
                        .map(|(number, ..)| *number)
                        .collect::<Vec<_>>(),
                    vec![22, 23]
                );
                assert_eq!(attested_orders(&pool()).len(), 2);
            });
        }

        /// An operator moves the cursor back while the hub's blocks are not final. If they
        /// are discarded, the worker reads from there again.
        #[test]
        fn a_cursor_that_the_operator_moved_back_holds_when_blocks_are_discarded() {
            let chain = chain();
            let (mut ext, pool) = node(&chain);
            ext.execute_with(|| {
                let (bridge, nonce) = with_order(&chain);
                let cursor = cursor_key(bridge, &crate::mock::validator(0));
                let cursor = StorageValueRef::persistent(&cursor);
                cursor.set(&1_000u64);
                run_on(&chain, 20, 1);
                assert!(attested_orders(&pool()).is_empty());

                cursor.set(&0u64);
                vote(bridge, nonce);
                run_on(&chain, 21, 2);
                assert_eq!(cursor.get::<u64>().unwrap(), Some(MAX_RANGE));

                OrderVoters::<Test>::remove(bridge, nonce);
                run_on(&chain, 20, 3);
                assert_eq!(attested_orders(&pool()), vec![(bridge, nonce)]);
            });
        }

        /// The hub settled the order without this key's vote, in a block that is discarded:
        /// the order waits for votes again.
        #[test]
        fn an_order_settled_in_a_discarded_block_is_read_again() {
            let chain = chain();
            let (mut ext, pool) = node(&chain);
            ext.execute_with(|| {
                let (bridge, nonce) = with_order(&chain);
                NextOrder::<Test>::insert(bridge, nonce + 1);
                run_on(&chain, 20, 1);
                assert!(attested_orders(&pool()).is_empty());

                NextOrder::<Test>::insert(bridge, nonce);
                run_on(&chain, 20, 2);
                assert_eq!(attested_orders(&pool()), vec![(bridge, nonce)]);
            });
        }
    }
}
