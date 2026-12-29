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
//!    signatures were delivered, and attests each delivery.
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

use alloc::{format, string::String, vec, vec::Vec};
use frame_system::{offchain::SubmitTransaction, pallet_prelude::BlockNumberFor};
use serde_json::{Value, json};
use sp_core::{Get, H160, H256};
use sp_runtime::offchain::{
    Duration, Timestamp, http,
    storage::StorageValueRef,
    storage_lock::{StorageLock, Time},
};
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

/// The most bytes of one RPC response that the worker reads. A response of
/// `eth_getLogs` for [`MAX_RANGE`] blocks holds at most the orders that the portal's
/// slots let it emit, each of at most `MAX_ORDER_BODY` bytes: far below this. A longer
/// one is refused, so that an endpoint that streams without end cannot fill the memory.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

/// How long one call to an RPC endpoint may take: sending, the headers and the body.
const CALL_TIMEOUT: Duration = Duration::from_millis(10_000);

/// How long the RPC calls of one run may take together. It ends before the run's lock
/// ([`LOCK_TIMEOUT`]) expires, so that the next run does not start while this one still
/// waits on an endpoint.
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

/// A local key and what it is: its public key and its Ethereum address.
struct LocalKey {
    public: sp_core::ecdsa::Public,
    address: H160,
}

/// Runs the bridge validator for the keys that this node holds. Errors are logged and
/// the next block tries again.
pub fn run<T: Config>(_block: BlockNumberFor<T>) {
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
    let current = Pallet::<T>::authority_set(AuthorityEpoch::<T>::get());
    for key in keys.iter() {
        sign_messages::<T>(key);
        if current.validators.contains(&key.address) {
            watch_portals::<T>(key, until);
        } else {
            forget_cursors::<T>(key);
        }
    }
}

/// Forgets where a key that is not in the set read each portal. Its votes were dropped
/// when it left: if it returns, it reads again from [`BACKFILL`] blocks back and votes on
/// the orders that still wait.
fn forget_cursors<T: Config>(key: &LocalKey) {
    for bridge in pallet_tusd::Bridges::<T>::iter_keys() {
        StorageValueRef::persistent(&cursor_key(bridge, &key.address)).clear();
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

/// Reads each started bridge's portal and Mailbox, and attests what the hub waits for.
fn watch_portals<T: Config>(key: &LocalKey, until: Timestamp) {
    if !Pallet::<T>::authority_set(AuthorityEpoch::<T>::get())
        .validators
        .contains(&key.address)
    {
        return;
    }
    for (bridge, terms) in pallet_tusd::Bridges::<T>::iter() {
        // A disabled bridge takes no order, but what the hub queued for it before still
        // leaves the queue when it is delivered: a queue that never drains would block
        // every change of the validators, which is queued to every bridge.
        if !terms.enabled && crate::Pending::<T>::get(bridge) == 0 {
            continue;
        }
        let OriginChain::Evm(chain_id) = terms.route.origin else {
            continue;
        };
        let Some(url) = StorageValueRef::persistent(&rpc_key(chain_id))
            .get::<Vec<u8>>()
            .ok()
            .flatten()
            .and_then(|url| String::from_utf8(url).ok())
        else {
            continue;
        };
        let rpc = Rpc { url, until };
        let confirmations = ChainConfirmations::<T>::get(terms.route.origin);
        let Some(safe) = rpc.safe_block(confirmations) else {
            log::debug!(target: "rails", "chain {chain_id}: no safe block");
            continue;
        };
        let portal = H160::from_slice(
            terms
                .route
                .portal
                .as_bytes()
                .get(12..)
                .unwrap_or(&[0u8; 20]),
        );
        if terms.enabled {
            attest_orders::<T>(key, bridge, &rpc, portal, safe);
        }
        attest_deliveries::<T>(key, bridge, &rpc, safe);
    }
}

fn attest_orders<T: Config>(key: &LocalKey, bridge: BridgeId, rpc: &Rpc, portal: H160, safe: u64) {
    let next = NextOrder::<T>::get(bridge);
    let limit = Pallet::<T>::attestable_below(bridge);
    let cursor = cursor_key(bridge, &key.address);
    let cursor_ref = StorageValueRef::persistent(&cursor);
    let from = cursor_ref
        .get::<u64>()
        .ok()
        .flatten()
        .unwrap_or_else(|| safe.saturating_sub(BACKFILL));
    if from > safe {
        return;
    }
    let to = safe.min(from.saturating_add(MAX_RANGE.saturating_sub(1)));
    let topic = H256(sp_io::hashing::keccak_256(ORDER_EVENT.as_bytes()));
    let Some(logs) = rpc.logs(portal, topic, from, to) else {
        log::warn!(target: "rails", "bridge {bridge}: could not read the portal's orders in blocks {from}..={to}");
        return;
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
    cursor_ref.set(&resume);
}

fn attest_deliveries<T: Config>(key: &LocalKey, bridge: BridgeId, rpc: &Rpc, safe: u64) {
    let Some(mailbox) = BridgeMailbox::<T>::get(bridge) else {
        return;
    };
    for (nonce, record) in Outbox::<T>::iter_prefix(bridge) {
        let set = Pallet::<T>::signing_set(bridge, record.epoch);
        if (Signatures::<T>::get(bridge, nonce).len() as u32) < set.threshold {
            continue;
        }
        if Deliveries::<T>::get(bridge, nonce).contains(&key.address) {
            continue;
        }
        if rpc.delivered(mailbox, record.id, safe) == Some(true) {
            submit::<T>(key, Attestation::Delivered { bridge, nonce });
        }
    }
}

/// A JSON-RPC endpoint of an EVM chain, and when the run's time for RPC calls ends.
struct Rpc {
    url: String,
    until: Timestamp,
}

impl Rpc {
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
}
